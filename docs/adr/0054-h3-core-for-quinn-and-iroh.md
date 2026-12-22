# ADR 0054: One HTTP/3 Core for the TLS Listener and the iroh Endpoint

- Status: Accepted
- Date: 2026-11-29
- Deciders: Autumn maintainers
- Tags: server, http3, iroh, security

## Context

Issue [#3818](https://github.com/autumn-foundation/autumn/issues/3818),
slice 3: serve the app to iroh peers.

ADR 0052 put the h3 adapter in `http3.rs`, typed on `h3_quinn`. iroh 1.5 uses
its own QUIC (`noq`), not quinn. `iroh-h3` 0.4 (MIT) implements the
`h3::quic` traits on iroh, but it depends on `iroh` with default features,
which would turn on `portmapper` and `metrics` for every app (Cargo unifies
features).

## Options

1. A second h3 adapter for iroh. Rejected: two copies of the byte limits,
   the head deadline, the idle close and the drain.
2. Depend on `iroh-h3`. Rejected: the default features of `iroh`.
3. One transport-generic core, and a vendored `iroh-h3` shim.

## Decision

Option 3.

- `h3_server` (crate-private, built with `http3` or `iroh`) holds the core:
  the frame-aware byte limits (`limited.rs`, now generic over the QUIC
  connection), the request loop, the head deadline, the idle close, GOAWAY
  and the drain. A transport gives it a connection and a `Stamp`, which adds
  the connect info to each request.
- `http3.rs` keeps the quinn endpoint: admission, Retry, the handshake, the
  TLS stamp (`ConnectInfo<TlsConnectInfo>`), Alt-Svc.
- `iroh/quic.rs` is `iroh-h3` 0.4.0 without panics, datagrams or unframed
  sends.
- `iroh/serve.rs` serves the app on ALPN `h3`. Its stamp adds `IrohPeer`, a
  `ConnectInfo<SocketAddr>` in `fd00::/8` made from the endpoint id, and
  removes forwarded headers.
- `serve_app` needs `allowed_peers`, or the explicit opt-in
  `serve_app_to_any_peer`.

- `[server.http] max_connections` limits the iroh app connections too.

## Consequences

- iroh accepts 0-RTT on the server (`max_early_data_size = u32::MAX`), with
  no switch (checked up to 1.7.0). The endpoint keeps no TLS tickets
  (`max_tls_tickets(0)`), so Autumn's own clients never send early data. Only
  another client can.
- A replayed early request never runs. `IrohNode` gives a connection to its
  handler only after the client's TLS Finished message. A replay of captured
  packets has no session key, so it cannot send one. An earlier version of
  this ADR said that a replay could run once more in a race; that was wrong
  (issue #4074). When iroh has a switch to refuse 0-RTT, use it as a second
  layer.

- The `iroh` feature adds `h3` 0.0.8, not quinn.
- A change to the core changes both transports. The `http3` and `iroh` CI
  lanes both run it.
- The `iroh://` client for `wire_client!` can use the same shim.
