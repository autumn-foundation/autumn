//! The shared core of Autumn devtools.
//!
//! Autumn devtools shows the server side of each browser request (its route,
//! handler, SQL, N+1 warning, error and auth posture) in a Chrome devtools
//! panel. `autumn-web` serves a dev-only JSON and SSE protocol at
//! [`protocol::BASE_PATH`]; the panel reads it and joins each server record to
//! the browser's own request by `X-Request-Id`.
//!
//! This crate holds everything both sides must agree on, so they share one
//! definition:
//!
//! | Module | Holds | Invariant |
//! | --- | --- | --- |
//! | [`protocol`] | The `autumn-devtools/1` wire types and version rules | Additive within a major |
//! | [`ring`] | The bounded, sequenced record buffer and SSE resume | I1, I6 |
//! | [`redact`] | Scrubbing of filtered keys before a value leaves the server | I3 |
//! | [`guard`] | Which requests may read the protocol | I5 |
//! | [`join`] | Merging browser, swap and server facts into one row | I4, I7 |
//!
//! The crate does no I/O, reads no clock and spawns nothing, so it builds for
//! `wasm32-unknown-unknown` with `serde` alone. Each invariant has a Verus
//! model under `verification/devtools_*.rs` and a proptest in this crate.

// Production code in this crate has no `unwrap()`. Keep it at zero.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod guard;
pub mod join;
pub mod protocol;
pub mod redact;
pub mod ring;

pub use protocol::{BootId, RequestId, Seq};
