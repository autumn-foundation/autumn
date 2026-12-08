### Added

- `http::Client` calls `iroh://<endpoint-id>[@<ip:port>]/path` URLs, as
  HTTP/3 through the app's `[iroh]` endpoint (feature `iroh`). An `iroh://`
  entry in `[http.client.base_urls]` makes a named client, and a
  `wire_client!` on it, call a service over iroh. The handshake proves the
  callee holds the key in the URL. A call goes only to a peer the app named
  (`[iroh] allowed_peers`, `[http.client.base_urls]` or the client's base
  URL) unless the client calls `allow_any_iroh_peer()`. One connection per
  peer is reused; retries, the deadline, the throttle and the circuit
  breaker apply.
  `Client::with_iroh(node)` sets the endpoint on a client built without app
  state. A failed iroh call is `ClientError::Iroh`. See
  `docs/guide/iroh.md`, "Call a service over iroh".
