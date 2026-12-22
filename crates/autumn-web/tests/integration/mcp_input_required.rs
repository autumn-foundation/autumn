//! Integration tests for multi round-trip input on `tools/call` (MCP
//! `2026-07-28`): a handler returns [`InputRequired`], the client answers,
//! and the retry reaches the handler with the answers and the sealed state.

#![cfg(feature = "mcp")]

use autumn_web::mcp::{InputRequired, McpInput};
use autumn_web::prelude::*;
use autumn_web::test::{TestApp, TestClient, TestResponse};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const MODERN: &str = "2026-07-28";
const CONNECT_URL: &str = "https://app.example.com/connect/github";

#[derive(Serialize, Deserialize)]
struct Issues {
    count: u32,
    state_seen: Option<String>,
}

#[derive(Deserialize)]
struct Repo {
    repo: String,
}

#[post("/api/issues")]
#[api_doc(mcp, summary = "List the issues of a repository")]
async fn list_issues(
    input: McpInput,
    Json(args): Json<Repo>,
) -> Result<Json<Issues>, InputRequired> {
    if input.accepted("connect") {
        let seen = input
            .state()
            .and_then(|s| s.get("repo"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        return Ok(Json(Issues {
            count: 3,
            state_seen: seen,
        }));
    }
    Err(InputRequired::new()
        .elicit_url("connect", "Connect your GitHub account.", CONNECT_URL)
        .state(json!({ "repo": args.repo })))
}

fn app() -> TestClient {
    TestApp::new()
        .routes(routes![list_issues])
        .mount_mcp("/mcp")
        .build()
}

fn meta(capabilities: &Value) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientInfo": { "name": "test-client", "version": "1.0.0" },
        "io.modelcontextprotocol/clientCapabilities": capabilities,
    })
}

fn url_capable() -> Value {
    json!({ "elicitation": { "url": {} } })
}

async fn call(
    client: &TestClient,
    auth: &str,
    capabilities: &Value,
    extra: Value,
    arguments: Value,
) -> TestResponse {
    let mut params = json!({
        "name": "list_issues",
        "arguments": arguments,
        "_meta": meta(capabilities),
    });
    if let (Some(params), Some(extra)) = (params.as_object_mut(), extra.as_object()) {
        for (k, v) in extra {
            params.insert(k.clone(), v.clone());
        }
    }
    client
        .post("/mcp")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", auth)
        .header("mcp-protocol-version", MODERN)
        .header("mcp-method", "tools/call")
        .header("mcp-name", "list_issues")
        .json(&json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":params}))
        .send()
        .await
}

async fn first_round(client: &TestClient) -> Value {
    let resp = call(
        client,
        "Bearer alice",
        &url_capable(),
        json!({}),
        json!({"body": {"repo": "acme/app"}}),
    )
    .await;
    resp.assert_ok();
    resp.json::<Value>()
}

#[tokio::test]
async fn handler_asks_for_url_elicitation() {
    let client = app();
    let out = first_round(&client).await;
    let result = &out["result"];
    assert_eq!(result["resultType"], "input_required", "{out}");
    let request = &result["inputRequests"]["connect"];
    assert_eq!(request["method"], "elicitation/create", "{out}");
    assert_eq!(request["params"]["mode"], "url", "{out}");
    assert_eq!(request["params"]["url"], CONNECT_URL, "{out}");
    assert_eq!(request["params"]["message"], "Connect your GitHub account.");
    let state = result["requestState"].as_str().expect("requestState");
    assert!(
        !state.contains("acme/app"),
        "the state is sealed, but the handler state must not leak in clear text either: {state}"
    );
    assert!(result.get("content").is_none(), "{out}");
}

#[tokio::test]
async fn retry_reaches_the_handler_with_answers_and_state() {
    let client = app();
    let first = first_round(&client).await;
    let state = first["result"]["requestState"].clone();
    let resp = call(
        &client,
        "Bearer alice",
        &url_capable(),
        json!({
            "inputResponses": { "connect": { "action": "accept" } },
            "requestState": state,
        }),
        json!({"body": {"repo": "acme/app"}}),
    )
    .await;
    resp.assert_ok();
    let out = resp.json::<Value>();
    let result = &out["result"];
    assert_eq!(result["resultType"], "complete", "{out}");
    assert_eq!(result["isError"], false, "{out}");
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    let issues: Value = serde_json::from_str(text).expect("tool JSON");
    assert_eq!(issues["count"], 3);
    assert_eq!(issues["state_seen"], "acme/app");
}

#[tokio::test]
async fn declined_retry_asks_again() {
    let client = app();
    let first = first_round(&client).await;
    let resp = call(
        &client,
        "Bearer alice",
        &url_capable(),
        json!({
            "inputResponses": { "connect": { "action": "decline" } },
            "requestState": first["result"]["requestState"].clone(),
        }),
        json!({"body": {"repo": "acme/app"}}),
    )
    .await;
    let out = resp.json::<Value>();
    assert_eq!(out["result"]["resultType"], "input_required", "{out}");
}

fn assert_state_refused(resp: &TestResponse) {
    let out = resp.json::<Value>();
    assert_eq!(out["error"]["code"], -32602, "{out}");
    assert!(
        out["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("requestState"),
        "{out}"
    );
}

#[tokio::test]
async fn tampered_state_is_refused() {
    let client = app();
    let first = first_round(&client).await;
    let mut state = first["result"]["requestState"]
        .as_str()
        .expect("state")
        .to_owned();
    let last = state.pop().expect("non-empty");
    state.push(if last == '0' { '1' } else { '0' });
    let resp = call(
        &client,
        "Bearer alice",
        &url_capable(),
        json!({
            "inputResponses": { "connect": { "action": "accept" } },
            "requestState": state,
        }),
        json!({"body": {"repo": "acme/app"}}),
    )
    .await;
    assert_state_refused(&resp);
}

#[tokio::test]
async fn state_of_another_caller_is_refused() {
    let client = app();
    let first = first_round(&client).await;
    let resp = call(
        &client,
        "Bearer mallory",
        &url_capable(),
        json!({
            "inputResponses": { "connect": { "action": "accept" } },
            "requestState": first["result"]["requestState"].clone(),
        }),
        json!({"body": {"repo": "acme/app"}}),
    )
    .await;
    assert_state_refused(&resp);
}

#[tokio::test]
async fn state_for_other_arguments_is_refused() {
    let client = app();
    let first = first_round(&client).await;
    let resp = call(
        &client,
        "Bearer alice",
        &url_capable(),
        json!({
            "inputResponses": { "connect": { "action": "accept" } },
            "requestState": first["result"]["requestState"].clone(),
        }),
        json!({"body": {"repo": "acme/secrets"}}),
    )
    .await;
    assert_state_refused(&resp);
}

/// A client cannot skip round one and send its own answers.
#[tokio::test]
async fn answers_without_a_state_are_refused() {
    let client = app();
    let answers = json!({ "connect": { "action": "accept" } });
    for extra in [
        json!({ "inputResponses": answers }),
        json!({ "inputResponses": answers, "requestState": null }),
    ] {
        let resp = call(
            &client,
            "Bearer alice",
            &url_capable(),
            extra,
            json!({"body": {"repo": "acme/app"}}),
        )
        .await;
        assert_state_refused(&resp);
    }
}

/// The legacy protocol has no input round, so its answers have no state.
#[tokio::test]
async fn legacy_answers_without_a_state_are_refused() {
    let client = app();
    let resp = client
        .post("/mcp")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "list_issues",
                "arguments": { "body": { "repo": "acme/app" } },
                "inputResponses": { "connect": { "action": "accept" } },
            },
        }))
        .send()
        .await;
    assert_state_refused(&resp);
}

/// An empty answer map answers nothing, so the call is a first round.
#[tokio::test]
async fn empty_answers_without_a_state_start_round_one() {
    let client = app();
    let resp = call(
        &client,
        "Bearer alice",
        &url_capable(),
        json!({ "inputResponses": {} }),
        json!({"body": {"repo": "acme/app"}}),
    )
    .await;
    let out = resp.json::<Value>();
    assert_eq!(out["result"]["resultType"], "input_required", "{out}");
}

/// A retry with a state and no answers still reaches the handler.
#[tokio::test]
async fn state_without_answers_asks_again() {
    let client = app();
    let first = first_round(&client).await;
    let resp = call(
        &client,
        "Bearer alice",
        &url_capable(),
        json!({ "requestState": first["result"]["requestState"].clone() }),
        json!({"body": {"repo": "acme/app"}}),
    )
    .await;
    let out = resp.json::<Value>();
    assert_eq!(out["result"]["resultType"], "input_required", "{out}");
}

#[tokio::test]
async fn non_object_input_responses_are_invalid() {
    let client = app();
    let resp = call(
        &client,
        "Bearer alice",
        &url_capable(),
        json!({ "inputResponses": "yes" }),
        json!({"body": {"repo": "acme/app"}}),
    )
    .await;
    let out = resp.json::<Value>();
    assert_eq!(out["error"]["code"], -32602, "{out}");
}

#[tokio::test]
async fn client_without_url_elicitation_gets_a_tool_error_with_the_link() {
    let client = app();
    let resp = call(
        &client,
        "Bearer alice",
        &json!({ "elicitation": {} }),
        json!({}),
        json!({"body": {"repo": "acme/app"}}),
    )
    .await;
    let out = resp.json::<Value>();
    let result = &out["result"];
    assert_eq!(result["resultType"], "complete", "{out}");
    assert_eq!(result["isError"], true, "{out}");
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert!(text.contains(CONNECT_URL), "{text}");
    assert!(text.contains("Connect your GitHub account."), "{text}");
    assert!(
        !text.contains("acme/app"),
        "handler state must not leak: {text}"
    );
}

#[tokio::test]
async fn legacy_client_gets_a_tool_error_with_the_link() {
    let client = app();
    let resp = client
        .post("/mcp")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "list_issues", "arguments": { "body": { "repo": "acme/app" } } },
        }))
        .send()
        .await;
    let out = resp.json::<Value>();
    assert_eq!(out["result"]["isError"], true, "{out}");
    let text = out["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(text.contains(CONNECT_URL), "{text}");
}

#[tokio::test]
async fn direct_http_call_gets_428_with_the_requests() {
    let client = app();
    let resp = client
        .post("/api/issues")
        .json(&json!({"repo": "acme/app"}))
        .send()
        .await;
    assert_eq!(resp.status.as_u16(), 428);
    let out = resp.json::<Value>();
    assert_eq!(out["error"], "input_required", "{out}");
    assert_eq!(
        out["inputRequests"]["connect"]["params"]["url"],
        CONNECT_URL
    );
    assert!(out.get("requestState").is_none(), "{out}");
}
