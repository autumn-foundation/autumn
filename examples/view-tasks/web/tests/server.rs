//! The server end to end, in process: both representations of the screen, the
//! action route over JSON and over htmx, and the CSRF check in front of it.

use autumn_view::wire::ACTION_PATH_HEADER;
use autumn_web::config::AutumnConfig;
use autumn_web::test::{TestApp, TestClient, TestResponse};
use serde_json::Value;

/// The app with CSRF on, as `main` runs it. `TestApp` turns CSRF off by
/// default.
fn client() -> TestClient {
    let mut config = AutumnConfig {
        profile: Some("test".into()),
        ..AutumnConfig::default()
    };
    config.security.csrf.enabled = true;
    TestApp::new()
        .config(config)
        .state_initializer(view_tasks_web::install)
        .routes(view_tasks_web::routes())
        .build()
}

/// The `autumn-csrf` cookie a response set.
fn csrf_cookie(response: &TestResponse) -> String {
    response
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        .find_map(|(_, value)| value.strip_prefix("autumn-csrf="))
        .and_then(|rest| rest.split(';').next())
        .map(str::to_owned)
        .expect("a GET sets the autumn-csrf cookie")
}

/// GET `/` as a native client, and return the CSRF token from its cookie.
async fn token(client: &TestClient) -> String {
    let response = client
        .get("/")
        .header("accept", "application/json")
        .send()
        .await;
    response.assert_status(200);
    csrf_cookie(&response)
}

fn region_keys(outcome: &Value) -> Vec<&str> {
    outcome["replaced"]
        .as_array()
        .expect("replaced is an array")
        .iter()
        .filter_map(|r| r["key"].as_str())
        .collect()
}

#[tokio::test]
async fn get_root_as_json_is_the_view_tree() {
    let client = client();
    let response = client
        .get("/")
        .header("accept", "application/json")
        .send()
        .await;
    response
        .assert_status(200)
        .assert_header_contains("content-type", "application/json")
        .assert_header("vary", "Accept")
        .assert_header(ACTION_PATH_HEADER, "/_view/action");
    let view: Value = response.json();
    assert_eq!(view["kind"], "stack");
    let json = response.text();
    for needle in [
        r#""kind":"region","key":"summary""#,
        r#""key":"task-list""#,
        r#""name":"task.delete","fields":[["id","1"]]"#,
        "3 of 4 open",
    ] {
        assert!(json.contains(needle), "missing {needle} in {json}");
    }
    // The client's own decoder accepts what the server sends.
    autumn_view::wire::decode_view(&json, &autumn_view::wire::Limits::default())
        .expect("the tree decodes");
}

#[tokio::test]
async fn get_root_as_html_is_a_page_with_the_regions() {
    let client = client();
    let response = client.get("/").header("accept", "text/html").send().await;
    response
        .assert_status(200)
        .assert_header_contains("content-type", "text/html")
        .assert_selector("#view-region-summary")
        .assert_selector("#view-region-task-list")
        .assert_selector("#view-region-clear-done")
        .assert_selector("ul#view-list-tasks li#view-item-tasks_1")
        .assert_selector(r#"script[src="/static/js/htmx.min.js"]"#)
        .assert_selector(r#"script[src="/static/js/autumn-htmx-csrf.js"]"#)
        .assert_selector(r#"link[href="/static/css/autumn-widgets.css"]"#)
        .assert_selector(r#"link[href="/static/css/autumn-view.css"]"#)
        .assert_selector(r#"link[href="/static/css/view-tasks.css"]"#)
        .assert_selector(r#"meta[name="csrf-token"]"#)
        .assert_attr(
            "#view-region-task-list button.autumn-button--destructive",
            "hx-post",
            "/_view/action",
        );
    // The meta tag carries the token the cookie holds, for the htmx helper.
    let cookie = csrf_cookie(&response);
    response.assert_attr(r#"meta[name="csrf-token"]"#, "content", &cookie);
    assert!(!response.text().contains("style="), "no inline style");
}

#[tokio::test]
async fn a_json_action_with_the_csrf_token_returns_an_outcome() {
    let client = client();
    let token = token(&client).await;
    let response = client
        .post("/_view/action")
        .header("accept", "application/json")
        .header("x-csrf-token", &token)
        .json(&serde_json::json!({ "name": "task.toggle", "fields": [["id", "2"]] }))
        .send()
        .await;
    response.assert_status(200);
    assert_eq!(response.header(ACTION_PATH_HEADER), None);
    let outcome: Value = response.json();
    assert_eq!(
        region_keys(&outcome),
        ["summary", "task-list", "clear-done"]
    );
    assert!(
        response.text().contains("2 of 4 open"),
        "{}",
        response.text()
    );
    autumn_view::wire::decode_outcome(&response.text(), &autumn_view::wire::Limits::default())
        .expect("the outcome decodes");

    // The change is stored: the next screen shows it.
    let screen = client
        .get("/")
        .header("accept", "application/json")
        .send()
        .await;
    assert!(screen.text().contains("2 of 4 open"));
}

#[tokio::test]
async fn an_action_without_the_csrf_token_is_refused() {
    let client = client();
    // The client holds the cookie, but sends no header.
    let _ = token(&client).await;
    let response = client
        .post("/_view/action")
        .header("accept", "application/json")
        .json(&serde_json::json!({ "name": "task.clear-done", "fields": [] }))
        .send()
        .await;
    response.assert_status(403);

    // A wrong token is refused too, and nothing changed.
    let response = client
        .post("/_view/action")
        .header("accept", "application/json")
        .header("x-csrf-token", "not-the-token")
        .json(&serde_json::json!({ "name": "task.clear-done", "fields": [] }))
        .send()
        .await;
    response.assert_status(403);
    let screen = client
        .get("/")
        .header("accept", "application/json")
        .send()
        .await;
    assert!(screen.text().contains("3 of 4 open"));
}

#[tokio::test]
async fn an_htmx_form_action_returns_out_of_band_fragments() {
    let client = client();
    let token = token(&client).await;
    let response = client
        .post("/_view/action")
        .header("hx-request", "true")
        .header("x-csrf-token", &token)
        .form("_action=task.delete&f.id=1")
        .send()
        .await;
    response
        .assert_status(200)
        .assert_header_contains("content-type", "text/html")
        .assert_selector(r#"#view-region-summary[hx-swap-oob="outerHTML"]"#)
        .assert_selector(r#"#view-region-task-list[hx-swap-oob="outerHTML"]"#)
        .assert_selector(r#"#view-region-clear-done[hx-swap-oob="outerHTML"]"#)
        .assert_selector_count("[hx-swap-oob]", 3)
        .assert_selector_count("#view-region-task-list li", 3)
        .assert_text("#view-region-summary p", "3 of 3 open");
    assert!(!response.text().contains("Write the ADR"));
    // Nothing was done any more, so "Clear done" came back disabled.
    response.assert_selector("#view-region-clear-done button[disabled]");
}

#[tokio::test]
async fn bad_actions_map_to_their_statuses() {
    let client = client();
    let token = token(&client).await;
    let post = |body: Value| {
        client
            .post("/_view/action")
            .header("accept", "application/json")
            .header("x-csrf-token", &token)
            .json(&body)
    };

    post(serde_json::json!({ "name": "task.rename", "fields": [] }))
        .send()
        .await
        .assert_status(400);
    post(serde_json::json!({ "name": "task.toggle", "fields": [["id", "x"]] }))
        .send()
        .await
        .assert_status(400);
    post(serde_json::json!({ "name": "BAD NAME", "fields": [] }))
        .send()
        .await
        .assert_status(400);
    post(serde_json::json!({ "name": "task.delete", "fields": [["id", "99"]] }))
        .send()
        .await
        .assert_status(404);

    client
        .post("/_view/action")
        .header("x-csrf-token", &token)
        .header("content-type", "text/plain")
        .body("task.toggle")
        .send()
        .await
        .assert_status(415);
    client
        .post("/_view/action")
        .header("x-csrf-token", &token)
        .form("f.id=1")
        .send()
        .await
        .assert_status(400);
}

#[tokio::test]
async fn fixtures_render_and_unknown_ones_are_not_found() {
    let client = client();
    let response = client
        .get("/fixtures/read-only")
        .header("accept", "application/json")
        .send()
        .await;
    response
        .assert_status(200)
        .assert_header(ACTION_PATH_HEADER, "/_view/action");
    assert!(
        !response.text().contains("task.delete"),
        "read-only has no actions"
    );

    client
        .get("/fixtures/empty")
        .header("accept", "text/html")
        .send()
        .await
        .assert_status(200)
        .assert_selector(".autumn-empty-state");

    client
        .get("/fixtures/nope")
        .header("accept", "application/json")
        .send()
        .await
        .assert_status(404);
}

#[tokio::test]
async fn the_view_stylesheet_is_served() {
    let client = client();
    client
        .get(autumn_view::html::VIEW_CSS_PATH)
        .send()
        .await
        .assert_status(200)
        .assert_header_contains("content-type", "text/css")
        .assert_body_contains(".autumn-view-stack");
}

#[tokio::test]
async fn the_page_stylesheet_is_served_and_sets_the_token_font() {
    let client = client();
    client
        .get(view_tasks_web::PAGE_CSS_PATH)
        .send()
        .await
        .assert_status(200)
        .assert_header_contains("content-type", "text/css")
        .assert_body_contains("font-family:var(--font-family)")
        .assert_body_contains(".view-tasks{");
}

#[tokio::test]
async fn a_read_only_viewer_is_refused_over_http_and_the_list_is_unchanged() {
    let client = client();
    let token = token(&client).await;
    let response = client
        .post("/_view/action")
        .header("accept", "application/json")
        .header("x-csrf-token", &token)
        .header(view_tasks_web::VIEWER_HEADER, "read-only")
        .json(&serde_json::json!({ "name": "task.clear-done", "fields": [] }))
        .send()
        .await;
    response.assert_status(403);

    let screen = client
        .get("/")
        .header("accept", "application/json")
        .send()
        .await;
    assert!(
        screen.text().contains("Write the ADR"),
        "the done task is still listed: {}",
        screen.text()
    );

    let read_only = client
        .get("/")
        .header("accept", "application/json")
        .header(view_tasks_web::VIEWER_HEADER, "read-only")
        .send()
        .await;
    read_only.assert_status(200);
    assert!(
        !read_only.text().contains(r#""kind":"button""#),
        "a read-only viewer gets no buttons: {}",
        read_only.text()
    );
}

#[tokio::test]
async fn fixture_buttons_are_disabled_so_they_never_act_on_the_shared_list() {
    let client = client();
    for name in ["some", "all-done"] {
        let response = client
            .get(&format!("/fixtures/{name}"))
            .header("accept", "application/json")
            .send()
            .await;
        response.assert_status(200);
        let json = response.text();
        assert!(json.contains(r#""kind":"button""#), "{name}: {json}");
        assert!(
            !json.contains(r#""disabled":false"#),
            "{name} has a live button: {json}"
        );
    }
}

/// The GPUI client's CI smoke run draws `gpui/fixtures/screen.json`. It must be
/// the screen this server really sends for the seed list, or the smoke run
/// would draw a tree no server produces.
#[tokio::test]
async fn the_gpui_smoke_fixture_is_the_seed_screen() {
    let client = client();
    let response = client
        .get("/")
        .header("accept", "application/json")
        .send()
        .await;
    response.assert_status(200);
    let served: Value = response.json();
    let fixture: Value = serde_json::from_str(include_str!("../../gpui/fixtures/screen.json"))
        .expect("the fixture is JSON");
    assert_eq!(
        served, fixture,
        "gpui/fixtures/screen.json is stale: write `GET /` (Accept: application/json) \
         on a fresh server into it"
    );
}

/// The GPUI client's CI smoke run also draws `gpui/fixtures/generated.json`,
/// the generated page a native client gets for the seed list.
#[tokio::test]
async fn the_gpui_generated_fixture_is_the_seed_generated_screen() {
    let client = client();
    let response = client
        .get("/generated")
        .header("accept", "application/json")
        .send()
        .await;
    response.assert_status(200);
    let served: Value = response.json();
    let fixture: Value = serde_json::from_str(include_str!("../../gpui/fixtures/generated.json"))
        .expect("the fixture is JSON");
    assert_eq!(
        served, fixture,
        "gpui/fixtures/generated.json is stale: write `GET /generated` \
         (Accept: application/json) on a fresh server into it"
    );
}

#[tokio::test]
async fn generated_page_serves_html_and_json() {
    let client = client();
    let response = client
        .get("/generated")
        .header("accept", "text/html")
        .send()
        .await;
    response
        .assert_status(200)
        .assert_header_contains("content-type", "text/html")
        .assert_selector("#view-region-generated")
        .assert_selector(
            "#view-region-generated ul#view-list-gen-tasks li#view-item-gen-tasks_task-1",
        )
        .assert_selector(r#"meta[name="csrf-token"]"#)
        .assert_attr(
            "#view-region-generated li#view-item-gen-tasks_task-2 button",
            "hx-post",
            "/generated/action",
        )
        .assert_selector_count("#view-region-generated button", 6);
    // An HTML page's buttons carry their own `hx-post`.
    assert_eq!(response.header(ACTION_PATH_HEADER), None);
    let html = response.text();
    assert!(html.contains("Tasks (generated)"), "{html}");
    assert!(
        html.contains("3 of 4 open"),
        "the app's summary host: {html}"
    );
    assert!(!html.contains("data-constela"), "{html}");
    assert!(!html.contains("data-view"), "{html}");

    let json = client
        .get("/generated")
        .header("accept", "application/json")
        .send()
        .await;
    json.assert_status(200)
        .assert_header_contains("content-type", "application/json")
        .assert_header(ACTION_PATH_HEADER, "/generated/action");
    let text = json.text();
    let view = autumn_view::wire::decode_view(&text, &autumn_view::wire::Limits::default())
        .expect("the lowered tree decodes");
    assert!(view.is_portable(), "no web-only markup: {text}");
    assert!(
        text.contains(r#""name":"task.toggle","fields":[["id","2"]]"#),
        "{text}"
    );
    assert!(!text.contains(r#""name":"toggle""#), "{text}");
}

#[tokio::test]
async fn a_blank_title_does_not_take_the_generated_page_down() {
    for title in ["", " "] {
        let client = TestApp::new()
            .state_initializer(move |state| {
                state.insert_extension(view_tasks_web::Store::new(view_tasks::Tasks::with([
                    ("Write", false),
                    (title, false),
                ])));
            })
            .routes(view_tasks_web::routes())
            .build();
        let response = client
            .get("/generated")
            .header("accept", "application/json")
            .send()
            .await;
        response.assert_status(200);
        let text = response.text();
        let view = autumn_view::wire::decode_view(&text, &autumn_view::wire::Limits::default())
            .expect("the lowered tree decodes");
        assert!(view.is_portable(), "{text}");
        assert!(text.contains("Write"), "the other task stays: {text}");
        assert!(
            text.contains(r#""fields":[["id","2"]]"#),
            "the blank task keeps its button: {text}"
        );
    }
}

#[tokio::test]
async fn generated_action_toggles_and_answers_the_regenerated_region() {
    let client = client();
    let token = token(&client).await;
    let response = client
        .post("/generated/action")
        .header("hx-request", "true")
        .header("x-csrf-token", &token)
        .form("_action=task.toggle&f.id=2")
        .send()
        .await;
    response
        .assert_status(200)
        .assert_header_contains("content-type", "text/html")
        .assert_selector(r#"#view-region-generated[hx-swap-oob="outerHTML"]"#)
        .assert_selector_count("[hx-swap-oob]", 1)
        .assert_attr(
            "#view-region-generated li#view-item-gen-tasks_task-2 button",
            "hx-post",
            "/generated/action",
        );
    let html = response.text();
    assert!(html.contains("2 of 4 open"), "{html}");
    assert!(
        html.contains("Mark “Build the headless renderer” not done"),
        "{html}"
    );

    // Over JSON, the outcome replaces the one region, and the change is
    // stored for both screens.
    let response = client
        .post("/generated/action")
        .header("accept", "application/json")
        .header("x-csrf-token", &token)
        .json(&serde_json::json!({ "name": "task.clear-done", "fields": [] }))
        .send()
        .await;
    response.assert_status(200);
    let outcome: Value = response.json();
    assert_eq!(region_keys(&outcome), ["generated"]);
    // An outcome patches the screen it was posted from, so it names no path.
    assert_eq!(response.header(ACTION_PATH_HEADER), None);
    autumn_view::wire::decode_outcome(&response.text(), &autumn_view::wire::Limits::default())
        .expect("the outcome decodes");
    let root = client
        .get("/")
        .header("accept", "application/json")
        .send()
        .await;
    assert!(root.text().contains("2 of 2 open"), "{}", root.text());
}

#[tokio::test]
async fn generated_action_refuses_an_unoffered_action_with_403() {
    let client = client();
    let token = token(&client).await;
    // `task.delete` is one of the app's actions, and the hand-written page
    // offers it; the generated page does not.
    let response = client
        .post("/generated/action")
        .header("accept", "application/json")
        .header("x-csrf-token", &token)
        .json(&serde_json::json!({ "name": "task.delete", "fields": [["id", "1"]] }))
        .send()
        .await;
    response.assert_status(403);
    // An offered action that does not decode is 422.
    let response = client
        .post("/generated/action")
        .header("accept", "application/json")
        .header("x-csrf-token", &token)
        .json(&serde_json::json!({ "name": "task.toggle", "fields": [["id", "two"]] }))
        .send()
        .await;
    response.assert_status(422);
    // So is one written another way than the app writes it, or with a field
    // the action does not take: no generated page carries either.
    for fields in [
        serde_json::json!([["id", "01"]]),
        serde_json::json!([["id", "+1"]]),
        serde_json::json!([["id", "1"], ["extra", "9"]]),
    ] {
        let response = client
            .post("/generated/action")
            .header("accept", "application/json")
            .header("x-csrf-token", &token)
            .json(&serde_json::json!({ "name": "task.toggle", "fields": fields }))
            .send()
            .await;
        response.assert_status(422);
    }
    // A task that does not exist is still the handler's 404.
    let response = client
        .post("/generated/action")
        .header("accept", "application/json")
        .header("x-csrf-token", &token)
        .json(&serde_json::json!({ "name": "task.toggle", "fields": [["id", "99"]] }))
        .send()
        .await;
    response.assert_status(404);
    let root = client
        .get("/")
        .header("accept", "application/json")
        .send()
        .await;
    assert!(root.text().contains("Write the ADR"), "nothing was deleted");
}

#[tokio::test]
async fn generated_action_refuses_a_read_only_viewer() {
    let client = client();
    let token = token(&client).await;
    let response = client
        .post("/generated/action")
        .header("accept", "application/json")
        .header("x-csrf-token", &token)
        .header(view_tasks_web::VIEWER_HEADER, "read-only")
        .json(&serde_json::json!({ "name": "task.toggle", "fields": [["id", "2"]] }))
        .send()
        .await;
    response.assert_status(403);

    let read_only = client
        .get("/generated")
        .header("accept", "text/html")
        .header(view_tasks_web::VIEWER_HEADER, "read-only")
        .send()
        .await;
    read_only
        .assert_status(200)
        .assert_selector_count("#view-region-generated button", 5)
        .assert_selector_count("#view-region-generated button[disabled]", 5);
    assert!(read_only.text().contains("3 of 4 open"), "unchanged");
}

#[tokio::test]
async fn the_new_task_form_posts_its_input_and_answers_a_cleared_form() {
    let client = client();
    let token = token(&client).await;
    let page = client.get("/").header("accept", "text/html").send().await;
    page.assert_attr("#view-form-new-task", "hx-post", "/_view/action")
        .assert_attr("#view-form-new-task input", "name", "f.title")
        .assert_selector("#view-form-new-task button[type=submit]");

    let post = |body: &'static str| {
        client
            .post("/_view/action")
            .header("hx-request", "true")
            .header("x-csrf-token", &token)
            .form(body)
    };
    let added = post("_action=task.add&f.title=Water+the+plants")
        .send()
        .await;
    added
        .assert_status(200)
        .assert_attr("#view-region-new-task input", "value", "")
        .assert_selector("#view-region-new-task input[autofocus]")
        .assert_text("#view-region-summary p", "4 of 5 open");
    assert!(added.text().contains("Delete “Water the plants”"));

    // A refused title changes no other region and keeps the text.
    let refused = post("_action=task.add&f.title=+").send().await;
    refused
        .assert_status(200)
        .assert_selector_count("[hx-swap-oob]", 1)
        .assert_attr("#view-region-new-task input", "value", " ")
        .assert_attr("#view-region-new-task input", "aria-invalid", "true")
        .assert_text("#view-region-new-task [role=alert]", "Enter what to do.");
}

#[tokio::test]
async fn an_import_stops_and_the_client_carries_it_on() {
    let client = client();
    let token = token(&client).await;

    // Over htmx, the answer holds the element that posts the rest.
    let started = client
        .post("/_view/action")
        .header("hx-request", "true")
        .header("x-csrf-token", &token)
        .form("_action=task.import")
        .send()
        .await;
    started
        .assert_status(200)
        .assert_attr(
            "#view-region-import .autumn-view-pending",
            "hx-trigger",
            "load",
        )
        .assert_attr(
            "#view-region-import .autumn-view-pending",
            "hx-vals",
            r#"{"_action":"task.finish-import"}"#,
        );

    // Over JSON, the outcome names it, and running it finishes the action.
    let post = |action: Value| {
        client
            .post("/_view/action")
            .header("accept", "application/json")
            .header("x-csrf-token", &token)
            .json(&action)
    };
    let started: Value = post(serde_json::json!({ "name": "task.import", "fields": [] }))
        .send()
        .await
        .json();
    assert_eq!(region_keys(&started), ["import"]);
    assert_eq!(started["pending"]["kind"], "load");
    let finished = post(started["pending"]["resume"].clone()).send().await;
    finished.assert_status(200);
    let outcome: Value = finished.json();
    assert_eq!(outcome.get("pending"), None);
    assert!(finished.text().contains("5 of 6 open"));
}

#[tokio::test]
async fn the_jobs_page_retries_a_job_for_both_clients() {
    let client = client();
    let page = client
        .get("/jobs")
        .header("accept", "application/json")
        .send()
        .await;
    page.assert_status(200)
        .assert_header(ACTION_PATH_HEADER, "/jobs/action");
    let token = csrf_cookie(&page);

    let cookie = format!("autumn-csrf={token}");
    let json = client
        .post("/jobs/action")
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .header("cookie", &cookie)
        .header("x-csrf-token", &token)
        .body(r#"{"name":"job.retry","fields":[["id","job-5"]]}"#)
        .send()
        .await;
    json.assert_status(200);
    let outcome: Value = json.json();
    assert_eq!(
        region_keys(&outcome),
        ["notice", "counters", "enqueued", "failed"]
    );

    let post = |body: &'static str| {
        client
            .post("/jobs/action")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("cookie", &cookie)
            .header("x-csrf-token", &token)
            .body(body)
    };
    let html = post("_action=job.cancel&f.id=job-5").send().await;
    html.assert_status(200)
        .assert_body_contains("Canceled job job-5.")
        .assert_body_contains(r#"id="view-region-enqueued""#);
    // The page's own refresh.
    let html = post("_action=job.counters").send().await;
    html.assert_status(200)
        .assert_body_contains(r#"id="view-region-counters""#);
    assert!(!html.text().contains("view-region-notice"));
    // Already canceled, unknown, and not an action of this page.
    for (body, status) in [
        ("_action=job.cancel&f.id=job-5", 400),
        ("_action=job.retry&f.id=nope", 404),
        ("_action=task.delete&f.id=1", 400),
    ] {
        post(body).send().await.assert_status(status);
    }
}

#[tokio::test]
async fn the_jobs_page_follows_its_page_links() {
    let client = client();
    client
        .get("/jobs")
        .send()
        .await
        .assert_status(200)
        .assert_body_contains("/jobs?failed_page=2&amp;per_page=5");
    client
        .get("/jobs?failed_page=2&per_page=5")
        .send()
        .await
        .assert_status(200)
        .assert_body_contains("Page 2 of 2")
        .assert_body_contains("/jobs?failed_page=1&amp;per_page=5\">1</a>")
        .assert_body_contains("job-11");
}

#[tokio::test]
async fn the_generated_form_adds_a_task_and_explains_a_refusal() {
    let client = client();
    let token = token(&client).await;
    let post = async |body: &'static str| {
        client
            .post("/generated/action")
            .header("hx-request", "true")
            .header("x-csrf-token", &token)
            .form(body)
            .send()
            .await
    };
    let added = post("_action=task.add&f.title=+Water+the+plants+").await;
    added.assert_status(200);
    let html = added.text();
    assert!(html.contains("4 of 5 open"), "{html}");
    assert!(html.contains("autofocus"), "{html}");

    // A blank title is not an error reply, which htmx would not show.
    let refused = post("_action=task.add&f.title=+").await;
    refused
        .assert_status(200)
        .assert_selector_count("#view-region-generated [aria-invalid=\"true\"]", 1);
    assert!(refused.text().contains("4 of 5 open"), "{}", refused.text());

    // A field the form does not have.
    post("_action=task.add&f.title=x&f.done=true")
        .await
        .assert_status(422);
}

#[tokio::test]
async fn the_record_form_draws_every_admin_field_but_no_secret() {
    let client = client();
    let page = client.get("/members/1/edit").send().await;
    page.assert_status(200)
        .assert_body_contains("Edit Member")
        .assert_body_contains(
            r#"Name<span class="autumn-field__required" aria-hidden="true">*</span>"#,
        )
        .assert_body_contains("autumn-view-code")
        .assert_body_contains(r#"<a href="/members" class="autumn-button autumn-button--secondary"#)
        .assert_body_contains(r#"type="number""#)
        .assert_body_contains(r#"type="date""#)
        .assert_body_contains(r#"type="datetime-local""#)
        .assert_body_contains(r#"value="2026-02-01T09:30""#)
        .assert_body_contains(r#"type="checkbox""#)
        .assert_body_contains("<textarea")
        .assert_body_contains("This field cannot be changed after creation.")
        .assert_body_contains("Leave blank to keep current")
        .assert_body_contains("Save Changes");
    for secret in ["sk-sample-ada", "stored-hash"] {
        assert!(!page.text().contains(secret), "{secret} is in the page");
    }
    client
        .get("/members/new")
        .send()
        .await
        .assert_status(200)
        .assert_body_contains("New Member")
        .assert_body_contains(">Create<");
    client
        .get("/members/99/edit")
        .send()
        .await
        .assert_status(404);
}

#[tokio::test]
async fn the_record_form_saves_what_a_user_may_write() {
    let client = client();
    let token = token(&client).await;
    let saved = client
        .post("/members/action")
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .header("x-csrf-token", &token)
        .json(&serde_json::json!({ "name": "record.update", "fields": [
            ["_id", "1"],
            ["name", "Ada P."],
            ["role", "editor"],
            ["bio", "One.\nTwo."],
            ["seats", "3"],
            ["joined-on", "2025-03-09"],
            ["password", ""],
            // Neither one is a control of the edit form.
            ["username", "root"],
            ["api-key", "sk-forged"],
        ]}))
        .send()
        .await;
    saved.assert_status(200);
    let outcome: Value = saved.json();
    assert_eq!(outcome["effects"][0]["path"], "/members");
    assert_eq!(outcome["effects"][0]["message"], "Member #1 updated.");
    let page = client.get("/members/1/edit").send().await.text();
    assert!(page.contains(r#"value="Ada P.""#), "{page}");
    assert!(page.contains("One.\nTwo."), "{page}");
    assert!(page.contains(">ada<"), "{page}");
    // The box was not checked, so nothing was sent for it.
    assert!(!page.contains(" checked"), "{page}");
}

#[tokio::test]
async fn the_record_form_comes_back_with_each_reason() {
    let client = client();
    let token = token(&client).await;
    let refused = client
        .post("/members/action")
        .header("hx-request", "true")
        .header("x-csrf-token", &token)
        .form(
            "_action=record.create&f.name=Cy&f.username=&f.role=&f.active=true&f.seats=two\
             &f.joined-on=soon&f.api-key=sk-typed&f.password=hunter2&f.settings=%7Bbroken",
        )
        .send()
        .await;
    refused
        .assert_status(200)
        .assert_body_contains("Fill in this field.")
        .assert_body_contains("Choose an option.")
        .assert_body_contains("Enter a whole number.")
        .assert_body_contains("Enter a date as YYYY-MM-DD.")
        .assert_body_contains("This is not valid JSON")
        .assert_body_contains("{broken")
        .assert_body_contains(r#"value="Cy""#);
    let html = refused.text();
    assert!(html.contains(" checked"), "{html}");
    for secret in ["sk-typed", "hunter2"] {
        assert!(!html.contains(secret), "{secret} came back");
    }
    // The first field to correct has the focus.
    let focused = html.split("autofocus").next().unwrap_or_default();
    assert!(
        focused
            .rsplit('<')
            .next()
            .unwrap_or_default()
            .contains("username"),
        "{html}"
    );
}

#[tokio::test]
async fn only_what_must_be_filled_in_is_required() {
    let client = client();
    let required = |html: &str, name: &str| {
        let (_, after) = html
            .split_once(&format!(r#"name="f.{name}""#))
            .unwrap_or_else(|| panic!("no {name} in {html}"));
        let tag = after.split('>').next().unwrap_or_default();
        tag.contains(" required ")
    };
    let new = client.get("/members/new").send().await.text();
    let edit = client.get("/members/1/edit").send().await.text();
    for name in ["name", "role", "seats", "joined-on"] {
        assert!(required(&new, name) && required(&edit, name), "{name}");
    }
    for name in ["bio", "active", "settings"] {
        assert!(!required(&new, name) && !required(&edit, name), "{name}");
    }
    // A stored password never comes back, so a blank one keeps it.
    assert!(required(&new, "password"));
    assert!(!required(&edit, "password"));
}

#[tokio::test]
async fn a_save_leaves_one_message_for_the_next_page() {
    let client = client();
    let page = client.get("/members").send().await;
    let cookies = |response: &TestResponse| -> Vec<String> {
        response
            .headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
            .filter_map(|(_, value)| value.split(';').next().map(str::to_owned))
            .collect()
    };
    let token = csrf_cookie(&page);
    let saved = client
        .post("/members/action")
        .header("hx-request", "true")
        .header("x-csrf-token", &token)
        .form(
            "_action=record.create&f.name=Cy&f.username=cy&f.role=reader&f.seats=2\
             &f.joined-on=2026-12-31&f.password=hunter2",
        )
        .send()
        .await;
    saved.assert_status(200);
    let session = cookies(&saved).join("; ");
    let list = |accept: &'static str| {
        client
            .get("/members")
            .header("cookie", &session)
            .header("accept", accept)
            .send()
    };
    // A screen for a native client leaves the message where it is.
    list("application/json").await.assert_status(200);
    let next = list("text/html").await.text();
    assert_eq!(next.matches("Member created.").count(), 1, "{next}");
    assert!(next.contains(r#"role="status""#), "{next}");
    assert!(!list("text/html").await.text().contains("Member created."));
}

/// Post `form` to the list of records, as htmx does.
async fn post_list(client: &TestClient, token: &str, form: &str) -> TestResponse {
    client
        .post("/members/list/action")
        .header("hx-request", "true")
        .header("x-csrf-token", token)
        .form(form)
        .send()
        .await
}

fn header<'a>(response: &'a TestResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(own, _)| own.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[tokio::test]
async fn the_record_list_searches_sorts_and_pages() {
    let client = client();
    let page = client.get("/members").send().await;
    page.assert_status(200)
        .assert_body_contains("Members (12)")
        .assert_body_contains("Showing 1–5 of 12")
        .assert_body_contains(r#"<a href="/members?sort=name&amp;dir=asc">Name</a>"#)
        .assert_body_contains(r#"href="/members?page=3""#)
        .assert_body_contains(r#"aria-label="Select member #1""#)
        .assert_body_contains(r#"src="/static/js/autumn-view.js""#);
    assert!(!page.text().contains("sk-sample-ada"));
    let token = csrf_cookie(&page);

    // A search keeps the sort and the filters, and goes to the first page.
    let form = "_action=list.find&f.sort=seats&f.dir=desc&f.filter.role=reader&f.q=A";
    let found = post_list(&client, &token, form).await;
    found.assert_status(200);
    let path = header(&found, "HX-Location").expect("a path");
    assert_eq!(path, "/members?q=A&sort=seats&dir=desc&filter.role=reader");
    let page = client.get(path).send().await.text();
    let order = ["Kaya Demir", "Hugo Brandt", "Dev Rao", "Finn Oduya"];
    let at = order.map(|name| {
        page.find(name)
            .unwrap_or_else(|| panic!("no {name}: {page}"))
    });
    assert!(at.is_sorted(), "{at:?}");
    assert!(!page.contains("Ada Park"), "{page}");
    assert!(page.contains(r#"aria-sort="descending""#), "{page}");
    assert!(page.contains(r#"value="A""#), "{page}");

    let last = client.get("/members?page=3").send().await;
    last.assert_body_contains("Showing 11–12 of 12");
    let none = client.get("/members?q=zzz").send().await;
    none.assert_body_contains("No records found.");
}

#[tokio::test]
async fn a_delete_of_picked_records_asks_first() {
    let client = client();
    let token = token(&client).await;
    let none = post_list(&client, &token, "_action=list.bulk&f.action=delete").await;
    none.assert_status(200)
        .assert_body_contains("Select at least one row first.");
    assert!(!none.text().contains("hx-confirm"), "{}", none.text());

    let picked = "p.ids=1&p.ids=2&f.action=delete&_action=list.bulk";
    let asks = post_list(&client, &token, picked).await;
    asks.assert_status(200)
        .assert_body_contains("2 record(s)?")
        .assert_body_contains("list.apply");
    let list = client.get("/members").send().await;
    list.assert_body_contains("Members (12)");

    let yes = "_action=list.apply&f.action=delete&f.ids=1+2";
    let done = post_list(&client, &token, yes).await;
    done.assert_status(200);
    assert_eq!(header(&done, "HX-Location"), Some("/members"));
    let list = client.get("/members").send().await;
    list.assert_body_contains("Members (10)");
    assert!(!list.text().contains("Ada Park"));
}

#[tokio::test]
async fn a_native_client_picks_asks_and_runs_with_the_same_action() {
    let client = client();
    let token = token(&client).await;
    let post = |body: Value| {
        client
            .post("/members/list/action")
            .header("accept", "application/json")
            .header("content-type", "application/json")
            .header("x-csrf-token", &token)
            .json(&body)
    };
    let bulk = |name: &str, action: &str, ids: &str| serde_json::json!({ "name": name, "fields": [["action", action], ["ids", ids]] });
    let asks = post(bulk("list.bulk", "delete", "3 4")).send().await;
    asks.assert_status(200);
    let asks: Value = asks.json();
    assert_eq!(asks["pending"]["kind"], "confirm");
    let question = "Apply 'Delete selected' to 2 record(s)?";
    assert_eq!(asks["pending"]["question"], question);
    let done = post(asks["pending"]["resume"].clone()).send().await;
    done.assert_status(200);
    let done: Value = done.json();
    let said = "Applied 'delete' to 2 record(s).";
    assert_eq!(done["effects"][0]["message"], said);

    // An action that needs no question runs at once.
    let done = post(bulk("list.bulk", "deactivate", "5")).send().await;
    let done: Value = done.json();
    assert_eq!(done.get("pending"), None);
    assert_eq!(done["effects"][0]["path"], "/members");

    for (name, action, ids) in [
        ("list.bulk", "purge", "1"),
        ("list.apply", "delete", "1 x"),
        ("list.drop", "delete", "1"),
    ] {
        post(bulk(name, action, ids))
            .send()
            .await
            .assert_status(400);
    }
}
