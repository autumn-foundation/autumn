### Added

- **iroh:** `[iroh] serve_app = true` serves the app to iroh peers, as
  HTTP/3 on ALPN `h3`, through the same service and middleware as TCP
  (issue #3818). It needs `allowed_peers`; `serve_app_to_any_peer = true`
  serves any peer. Handlers take the peer's endpoint id with the new
  `IrohPeer` / `OptionalIrohPeer` extractors. `ConnectInfo` carries a
  per-peer `fd00::/8` address, and forwarded headers are removed. See
  `docs/guide/iroh.md`.
