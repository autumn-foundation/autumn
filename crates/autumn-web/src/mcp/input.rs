//! Multi round-trip input for `tools/call` (MCP `2026-07-28`).
//!
//! A tool handler can need input before it can finish: a third-party
//! account to connect, a confirmation, a missing value. The handler returns
//! [`InputRequired`]. The MCP server sends it to the client as an
//! `InputRequiredResult`. The client gets the input from the user and
//! retries the call. The retry reaches the handler with the answers in the
//! [`McpInput`] extractor.
//!
//! The server seals the `requestState` of each `InputRequiredResult` with
//! AES-256-GCM, under a key derived from the app's signing secret. The
//! client can neither read nor change it. The seal binds the state to the credentials of
//! the caller, the tool, the arguments of the call and an expiry. A retry
//! with a changed, foreign, stale or misplaced state is refused before the
//! handler runs, and so are answers with no state. The handler only sees
//! state that it wrote itself.
//!
//! A direct HTTP call to the same route gets `428 Precondition Required`
//! with the input requests in the body. A client that cannot answer the
//! requests gets a tool error that holds each message and each URL.
//!
//! See <https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/mrtr>.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::sync::Arc;

use axum::extract::FromRequestParts;
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hmac::{Hmac, Mac};

use crate::security::config::ResolvedSigningKeys;

/// The HTTP status of an [`InputRequired`] response to a direct call.
pub const INPUT_REQUIRED_STATUS: StatusCode = StatusCode::PRECONDITION_REQUIRED;

/// How long a sealed `requestState` stays valid, in seconds. A URL
/// elicitation can send the user through a full OAuth flow, so the window
/// is minutes, not seconds.
pub const STATE_TTL_SECS: i64 = 900;

/// The largest `requestState` that the server reads, in bytes.
const MAX_STATE_BYTES: usize = 64 * 1024;

/// The version of the sealed payload.
const STATE_VERSION: u64 = 1;

/// The domain of the state key and the AAD of each seal, so no other
/// secret value of the app can pass as a request state.
const STATE_DOMAIN: &str = "autumn-mcp-request-state.v1.";

/// A handler's answer when it needs input before it can finish.
///
/// Build it with [`InputRequired::new`], add one or more requests, and
/// return it from the handler, as an `Err` or as the whole response.
///
/// ```rust,no_run
/// use autumn_web::mcp::{InputRequired, McpInput};
/// use autumn_web::prelude::*;
///
/// #[post("/api/issues")]
/// #[api_doc(mcp, summary = "List the issues of a repository")]
/// async fn list_issues(input: McpInput) -> Result<Json<Vec<String>>, InputRequired> {
///     if !input.accepted("connect") {
///         return Err(InputRequired::new().elicit_url(
///             "connect",
///             "Connect your GitHub account.",
///             "https://app.example.com/connect/github",
///         ));
///     }
///     Ok(Json(vec![]))
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct InputRequired {
    requests: Map<String, Value>,
    state: Option<Value>,
}

impl InputRequired {
    /// An answer with no requests and no state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the user to open `url` out of band, for example to connect a
    /// third-party account. The URL must not hold a credential or personal
    /// data, and it must not be pre-authenticated: the page behind it must
    /// check that the user who opens it is the user who made the call.
    #[must_use]
    pub fn elicit_url(
        mut self,
        key: impl Into<String>,
        message: impl Into<String>,
        url: impl Into<String>,
    ) -> Self {
        self.requests.insert(
            key.into(),
            json!({
                "method": "elicitation/create",
                "params": { "mode": "url", "message": message.into(), "url": url.into() },
            }),
        );
        self
    }

    /// Ask the user for structured data. `requested_schema` is a flat JSON
    /// Schema object. Never ask for a password, a key or a token this way:
    /// use [`elicit_url`](Self::elicit_url) for secrets.
    #[must_use]
    pub fn elicit_form(
        mut self,
        key: impl Into<String>,
        message: impl Into<String>,
        requested_schema: Value,
    ) -> Self {
        let mut params = Map::new();
        params.insert("mode".to_owned(), json!("form"));
        params.insert("message".to_owned(), Value::String(message.into()));
        params.insert("requestedSchema".to_owned(), requested_schema);
        self.requests.insert(
            key.into(),
            json!({ "method": "elicitation/create", "params": Value::Object(params) }),
        );
        self
    }

    /// State that the retry gives back to the handler through
    /// [`McpInput::state`]. The server seals it. The client cannot read or
    /// change it.
    #[must_use]
    pub fn state(mut self, state: Value) -> Self {
        self.state = Some(state);
        self
    }

    /// The input requests, by key.
    #[must_use]
    pub const fn requests(&self) -> &Map<String, Value> {
        &self.requests
    }

    /// The elicitation modes that the requests use.
    fn modes(&self) -> impl Iterator<Item = &str> {
        self.requests
            .values()
            .filter(|request| {
                request.get("method").and_then(Value::as_str) == Some("elicitation/create")
            })
            .map(|request| {
                request
                    .pointer("/params/mode")
                    .and_then(Value::as_str)
                    .unwrap_or("form")
            })
    }

    /// Whether a client that declared `modes` can answer each request.
    pub(super) fn answerable(&self, modes: ElicitationModes) -> bool {
        self.modes().all(|mode| match mode {
            "url" => modes.url,
            _ => modes.form,
        })
    }

    /// The `InputRequiredResult` of the call, with the handler state sealed
    /// to `binding`. `None` when the state cannot be sealed.
    pub(super) fn result(
        &self,
        keys: &ResolvedSigningKeys,
        binding: &Binding<'_>,
        now_secs: i64,
    ) -> Option<Value> {
        let mut result = Map::new();
        result.insert("resultType".to_owned(), json!("input_required"));
        if !self.requests.is_empty() {
            result.insert(
                "inputRequests".to_owned(),
                Value::Object(self.requests.clone()),
            );
        }
        result.insert(
            "requestState".to_owned(),
            Value::String(seal(keys, binding, now_secs, self.state.as_ref())?),
        );
        Some(Value::Object(result))
    }

    /// The text of a tool error for a client that cannot answer the
    /// requests: each message and each URL, and no handler state.
    pub(super) fn fallback_text(&self) -> String {
        let mut text = String::from("This tool needs input that this client cannot collect.");
        for request in self.requests.values() {
            let params = request.get("params");
            let message = params
                .and_then(|p| p.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("");
            match params.and_then(|p| p.get("url")).and_then(Value::as_str) {
                Some(url) => {
                    let _ = write!(text, "\n- {message} Open: {url}");
                }
                None => {
                    let _ = write!(text, "\n- {message}");
                }
            }
        }
        text
    }
}

/// The response extension that marks an [`InputRequired`] answer for the
/// MCP server.
#[derive(Debug, Clone)]
pub(super) struct InputRequiredMarker(pub(super) Arc<InputRequired>);

impl IntoResponse for InputRequired {
    fn into_response(self) -> Response {
        let body = json!({
            "error": "input_required",
            "inputRequests": self.requests,
        });
        let mut response = (INPUT_REQUIRED_STATUS, axum::Json(body)).into_response();
        response
            .extensions_mut()
            .insert(InputRequiredMarker(Arc::new(self)));
        response
    }
}

/// The input of a retried `tools/call`.
///
/// The extractor never fails. Outside a retry, and on a direct HTTP call,
/// it holds no answers and no state. The server refuses answers that come
/// with no sealed state, so answers here always follow an [`InputRequired`]
/// of the same call.
#[derive(Debug, Clone, Default)]
pub struct McpInput {
    responses: Map<String, Value>,
    state: Option<Value>,
    modes: ElicitationModes,
}

/// The elicitation modes a client declared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ElicitationModes {
    /// URL elicitation.
    pub(super) url: bool,
    /// Form elicitation.
    pub(super) form: bool,
}

impl McpInput {
    pub(super) const fn new(
        responses: Map<String, Value>,
        state: Option<Value>,
        modes: ElicitationModes,
    ) -> Self {
        Self {
            responses,
            state,
            modes,
        }
    }

    /// The client's answer to the request `key`.
    #[must_use]
    pub fn response(&self, key: &str) -> Option<&Value> {
        self.responses.get(key)
    }

    /// The `action` of an elicitation answer: `accept`, `decline` or
    /// `cancel`.
    #[must_use]
    pub fn action(&self, key: &str) -> Option<&str> {
        self.response(key)?.get("action")?.as_str()
    }

    /// Whether the user accepted the elicitation `key`. For a URL
    /// elicitation, this is consent to open the URL, not proof that the
    /// interaction behind it is complete. Check that on the server.
    #[must_use]
    pub fn accepted(&self, key: &str) -> bool {
        self.action(key) == Some("accept")
    }

    /// The state that the handler gave to [`InputRequired::state`], after
    /// the server verified its seal. `None` on a first round, and on a retry
    /// when the handler gave no state.
    #[must_use]
    pub const fn state(&self) -> Option<&Value> {
        self.state.as_ref()
    }

    /// Whether this call is a retry that carries answers or state.
    #[must_use]
    pub fn is_retry(&self) -> bool {
        !self.responses.is_empty() || self.state.is_some()
    }

    /// Whether the client declared URL elicitation.
    #[must_use]
    pub const fn supports_url_elicitation(&self) -> bool {
        self.modes.url
    }

    /// Whether the client declared form elicitation.
    #[must_use]
    pub const fn supports_form_elicitation(&self) -> bool {
        self.modes.form
    }
}

impl<S: Send + Sync> FromRequestParts<S> for McpInput {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(parts.extensions.get::<Self>().cloned().unwrap_or_default())
    }
}

/// The elicitation modes that a modern request declares in
/// `_meta.clientCapabilities`. An empty `elicitation` object means form
/// only.
pub(super) fn declared_modes(params: &Value) -> (bool, bool) {
    let Some(elicitation) = params
        .get("_meta")
        .and_then(|m| m.get(super::modern::META_CLIENT_CAPABILITIES))
        .and_then(|c| c.get("elicitation"))
        .and_then(Value::as_object)
    else {
        return (false, false);
    };
    if elicitation.is_empty() {
        return (false, true);
    }
    (
        elicitation.contains_key("url"),
        elicitation.contains_key("form"),
    )
}

/// What a sealed state is bound to.
pub(super) struct Binding<'a> {
    /// The digest of the caller's credentials.
    pub owner: &'a [u8; 32],
    /// The tool name.
    pub tool: &'a str,
    /// The `arguments` object of the call.
    pub arguments: &'a Value,
}

/// Why a `requestState` is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StateError {
    /// Answers came with no state.
    Missing,
    /// Not a sealed state of this server, or too large.
    Malformed,
    /// The state does not decrypt under any signing key.
    Signature,
    /// Another caller, tool or argument set.
    Binding,
    /// The state is past its expiry.
    Expired,
}

impl StateError {
    pub(super) const fn message(self) -> &'static str {
        match self {
            Self::Missing => {
                "missing requestState: `inputResponses` needs the state of its request"
            }
            Self::Malformed => "invalid requestState: not a sealed state",
            Self::Signature => "invalid requestState: the seal does not open",
            Self::Binding => "invalid requestState: it belongs to another call",
            Self::Expired => "invalid requestState: it has expired",
        }
    }
}

/// The length of an AES-GCM nonce.
const NONCE_LEN: usize = 12;

/// The AES-256-GCM cipher of one signing key. The cipher key is
/// `HMAC-SHA256(signing key, STATE_DOMAIN)`, so it is not the signing key
/// itself and no other signed value of the app can open a state.
fn state_cipher(signing_key: &[u8]) -> Option<Aes256Gcm> {
    let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(signing_key).ok()?;
    mac.update(STATE_DOMAIN.as_bytes());
    let key = mac.finalize().into_bytes();
    Aes256Gcm::new_from_slice(&key).ok()
}

/// Seal `state` for one retry of the call that `binding` names.
///
/// The token is `base64url(nonce || AES-256-GCM(payload))`. The cipher
/// gives both integrity and confidentiality: the client can neither read
/// nor change the handler state. `None` when the OS random source fails,
/// or when the token is larger than `open` accepts.
pub(super) fn seal(
    keys: &ResolvedSigningKeys,
    binding: &Binding<'_>,
    now_secs: i64,
    state: Option<&Value>,
) -> Option<String> {
    let payload = json!({
        "v": STATE_VERSION,
        "o": hex::encode(binding.owner),
        "t": binding.tool,
        "a": hex::encode(arguments_digest(binding.arguments)),
        "e": now_secs.saturating_add(STATE_TTL_SECS),
        "s": state,
    });
    let cipher = state_cipher(&keys.current)?;
    let mut nonce = [0u8; NONCE_LEN];
    getrandom::fill(&mut nonce).ok()?;
    let plaintext = payload.to_string();
    let ciphertext = cipher
        .encrypt(
            <&Nonce<_>>::from(&nonce),
            Payload {
                msg: plaintext.as_bytes(),
                aad: STATE_DOMAIN.as_bytes(),
            },
        )
        .ok()?;
    let mut token = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    token.extend_from_slice(&nonce);
    token.extend_from_slice(&ciphertext);
    let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(token);
    // `open` refuses a larger token, so a larger one could never be used.
    (token.len() <= MAX_STATE_BYTES).then_some(token)
}

/// Decrypt a token with the current key, then with each previous key.
fn decrypt(keys: &ResolvedSigningKeys, token: &[u8]) -> Option<Vec<u8>> {
    let (nonce, ciphertext) = token.split_at_checked(NONCE_LEN)?;
    let nonce = <&Nonce<_>>::try_from(nonce).ok()?;
    std::iter::once(&keys.current)
        .chain(&keys.previous)
        .filter_map(|key| state_cipher(key))
        .find_map(|cipher| {
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: ciphertext,
                        aad: STATE_DOMAIN.as_bytes(),
                    },
                )
                .ok()
        })
}

/// Open a sealed state. Returns the handler state on success.
pub(super) fn open(
    keys: &ResolvedSigningKeys,
    binding: &Binding<'_>,
    now_secs: i64,
    token: &str,
) -> Result<Option<Value>, StateError> {
    if token.len() > MAX_STATE_BYTES {
        return Err(StateError::Malformed);
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(token)
        .map_err(|_| StateError::Malformed)?;
    if bytes.len() <= NONCE_LEN {
        return Err(StateError::Malformed);
    }
    let plaintext = decrypt(keys, &bytes).ok_or(StateError::Signature)?;
    let payload: Value = serde_json::from_slice(&plaintext).map_err(|_| StateError::Malformed)?;
    if payload.get("v").and_then(Value::as_u64) != Some(STATE_VERSION) {
        return Err(StateError::Malformed);
    }
    let field = |name: &str| payload.get(name).and_then(Value::as_str);
    let bound = field("o") == Some(hex::encode(binding.owner).as_str())
        && field("t") == Some(binding.tool)
        && field("a") == Some(hex::encode(arguments_digest(binding.arguments)).as_str());
    if !bound {
        return Err(StateError::Binding);
    }
    let expiry = payload
        .get("e")
        .and_then(Value::as_i64)
        .ok_or(StateError::Malformed)?;
    if now_secs > expiry {
        return Err(StateError::Expired);
    }
    Ok(payload.get("s").filter(|s| !s.is_null()).cloned())
}

/// The SHA-256 of the canonical form of `arguments`. Object keys are
/// sorted, so a client that sends the same arguments in another key order
/// gets the same digest.
fn arguments_digest(arguments: &Value) -> [u8; 32] {
    let mut canonical = String::new();
    write_canonical(arguments, &mut canonical);
    Sha256::digest(canonical.as_bytes()).into()
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(key.clone()).to_string());
                out.push(':');
                write_canonical(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(secret: &str) -> ResolvedSigningKeys {
        ResolvedSigningKeys::new(secret.as_bytes().to_vec(), Vec::new())
    }

    const OWNER: [u8; 32] = [7; 32];

    fn binding(arguments: &Value) -> Binding<'_> {
        Binding {
            owner: &OWNER,
            tool: "list_issues",
            arguments,
        }
    }

    #[test]
    fn a_sealed_state_opens_for_the_same_call() {
        let args = json!({"repo": "acme/app", "n": 1});
        let token = seal(&keys("k"), &binding(&args), 100, Some(&json!({"x": 1}))).unwrap();
        let reordered = json!({"n": 1, "repo": "acme/app"});
        let state = open(&keys("k"), &binding(&reordered), 100, &token);
        assert_eq!(state, Ok(Some(json!({"x": 1}))));
    }

    #[test]
    fn no_handler_state_opens_as_none() {
        let args = json!({});
        let token = seal(&keys("k"), &binding(&args), 0, None).unwrap();
        assert_eq!(open(&keys("k"), &binding(&args), 0, &token), Ok(None));
    }

    #[test]
    fn another_key_does_not_verify() {
        let args = json!({});
        let token = seal(&keys("k"), &binding(&args), 0, None).unwrap();
        assert_eq!(
            open(&keys("other"), &binding(&args), 0, &token),
            Err(StateError::Signature)
        );
    }

    #[test]
    fn a_previous_key_still_verifies() {
        let args = json!({});
        let token = seal(&keys("old"), &binding(&args), 0, None).unwrap();
        let rotated = ResolvedSigningKeys::new(b"new".to_vec(), vec![b"old".to_vec()]);
        assert_eq!(open(&rotated, &binding(&args), 0, &token), Ok(None));
    }

    #[test]
    fn the_state_expires_after_the_ttl() {
        let args = json!({});
        let token = seal(&keys("k"), &binding(&args), 0, None).unwrap();
        assert_eq!(
            open(&keys("k"), &binding(&args), STATE_TTL_SECS, &token),
            Ok(None)
        );
        assert_eq!(
            open(&keys("k"), &binding(&args), STATE_TTL_SECS + 1, &token),
            Err(StateError::Expired)
        );
    }

    #[test]
    fn another_owner_tool_or_arguments_is_refused() {
        let args = json!({"repo": "a"});
        let token = seal(&keys("k"), &binding(&args), 0, None).unwrap();
        let other_owner = Binding {
            owner: &[8; 32],
            tool: "list_issues",
            arguments: &args,
        };
        let other_tool = Binding {
            owner: &OWNER,
            tool: "delete_repo",
            arguments: &args,
        };
        let other_args = json!({"repo": "b"});
        for b in [other_owner, other_tool, binding(&other_args)] {
            assert_eq!(open(&keys("k"), &b, 0, &token), Err(StateError::Binding));
        }
    }

    #[test]
    fn a_state_too_large_to_open_is_not_sealed() {
        let args = json!({});
        let big = json!("x".repeat(MAX_STATE_BYTES));
        assert_eq!(seal(&keys("k"), &binding(&args), 0, Some(&big)), None);
        let fits = json!("x".repeat(MAX_STATE_BYTES / 2));
        let token = seal(&keys("k"), &binding(&args), 0, Some(&fits)).unwrap();
        assert_eq!(open(&keys("k"), &binding(&args), 0, &token), Ok(Some(fits)));
    }

    #[test]
    fn garbage_is_malformed_or_unsigned() {
        let args = json!({});
        assert_eq!(
            open(&keys("k"), &binding(&args), 0, "not base64!"),
            Err(StateError::Malformed)
        );
        assert_eq!(
            open(&keys("k"), &binding(&args), 0, "c2hvcnQ"),
            Err(StateError::Malformed)
        );
        let forged = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 64]);
        assert_eq!(
            open(&keys("k"), &binding(&args), 0, &forged),
            Err(StateError::Signature)
        );
        let huge = "a".repeat(MAX_STATE_BYTES + 1);
        assert_eq!(
            open(&keys("k"), &binding(&args), 0, &huge),
            Err(StateError::Malformed)
        );
    }

    #[test]
    fn canonical_form_sorts_nested_keys() {
        let a = json!({"b": [ {"y": 1, "x": 2} ], "a": "s"});
        let b = json!({"a": "s", "b": [ {"x": 2, "y": 1} ]});
        assert_eq!(arguments_digest(&a), arguments_digest(&b));
        assert_ne!(arguments_digest(&a), arguments_digest(&json!({"a": "t"})));
    }

    #[test]
    fn modes_and_fallback_text() {
        let input = InputRequired::new()
            .elicit_url("connect", "Connect GitHub.", "https://x.example/c")
            .elicit_form("name", "Your name?", json!({"type": "object"}))
            .state(json!({"secret": "do-not-show"}));
        let mut modes: Vec<&str> = input.modes().collect();
        modes.sort_unstable();
        assert_eq!(modes, ["form", "url"]);
        let text = input.fallback_text();
        assert!(text.contains("Connect GitHub. Open: https://x.example/c"));
        assert!(text.contains("Your name?"));
        assert!(!text.contains("do-not-show"));
    }

    #[test]
    fn declared_modes_follow_the_capabilities() {
        let caps = |c: Value| json!({"_meta": {super::super::modern::META_CLIENT_CAPABILITIES: c}});
        assert_eq!(declared_modes(&json!({})), (false, false));
        assert_eq!(declared_modes(&caps(json!({}))), (false, false));
        assert_eq!(
            declared_modes(&caps(json!({"elicitation": {}}))),
            (false, true)
        );
        assert_eq!(
            declared_modes(&caps(json!({"elicitation": {"url": {}}}))),
            (true, false)
        );
        assert_eq!(
            declared_modes(&caps(json!({"elicitation": {"url": {}, "form": {}}}))),
            (true, true)
        );
    }
}
