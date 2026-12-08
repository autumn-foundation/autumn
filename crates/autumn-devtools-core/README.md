# autumn-devtools-core

The shared core of Autumn DevTools: the `autumn-devtools/1` protocol types,
the request ring buffer, redaction, the localhost guard, and the join that
matches a server record to the browser's own request by `X-Request-Id`.

`autumn-web` serves the protocol at `/_autumn/devtools` in the `dev` profile.
The browser panel uses the same crate, so the two sides share one set of types.

The crate has no async runtime, no I/O and no clock. Each invariant it holds
has a Verus model in `verification/devtools_*.rs` and a proptest here.

See `docs/guide/devtools.md` and `docs/adr/0055-devtools-protocol.md`.
