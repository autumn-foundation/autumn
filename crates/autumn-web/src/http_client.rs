//! Traced outbound HTTP client with retries and test mocks.
//!
//! Exposes [`Client`](crate::http_client::Client) as `autumn_web::http::Client` — a thin `reqwest`-backed
//! outbound HTTP client that propagates the active span's `traceparent` /
//! `tracestate` headers and the current request's `x-request-id`, opens one
//! CLIENT span per attempt, retries transient failures, and is mockable in
//! tests via [`TestApp::http_mock`](crate::test::TestApp::http_mock).
//!
//! # Quick start
//!
//! ```rust,no_run
//! use autumn_web::prelude::*;
//! use autumn_web::http::Client;
//!
//! #[post("/pay")]
//! async fn pay(client: Client) -> AutumnResult<Json<serde_json::Value>> {
//!     let resp = client
//!         .post("https://api.stripe.com/v1/charges")
//!         .header("authorization", "Bearer sk_test_xxx")
//!         .json(&serde_json::json!({"amount": 1000, "currency": "usd"}))
//!         .send()
//!         .await?;
//!     Ok(Json(resp.json()?))
//! }
//! ```
//!
//! # Test mocks
//!
//! ```rust,no_run
//! use autumn_web::test::TestApp;
//! use autumn_web::prelude::*;
//! use serde_json::json;
//!
//! // (handler shown above)
//!
//! #[tokio::test]
//! async fn pay_calls_stripe() {
//!     let mut app = TestApp::new().routes(routes![pay]);
//!     let mock = app.http_mock("stripe")
//!         .post("/v1/charges")
//!         .respond_with(200, json!({"id": "ch_123", "amount": 1000}));
//!
//!     let client = app.build();
//!     client.post("/pay").send().await.assert_status(200);
//!     mock.expect_called(1);
//! }
//! ```

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

mod budget;
mod capsule;
mod client;
mod error;
mod mock;
mod redirect;
mod request;
mod response;
mod retry_policy;
mod send;
mod ssrf;
mod trace;

pub use self::client::Client;
pub(crate) use self::client::install_shared_throttle;
pub use self::error::ClientError;
#[cfg(test)]
pub(crate) use self::mock::MockEntry;
#[cfg_attr(not(feature = "reporting"), allow(unused_imports))]
pub(crate) use self::mock::block_outbound_for_replay;
pub use self::mock::{HttpMockRegistryExt, MockHandle, MockRegistry, MockSetupBuilder};
pub(crate) use self::mock::{SharedReqwestClient, outbound_blocked_for_replay};
pub use self::request::RequestBuilder;
pub use self::response::Response;
pub use self::retry_policy::RetryPolicy;
pub use self::ssrf::{is_blocked_ip, is_public_ip};

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests;
