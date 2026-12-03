### Added

- `autumn_web::iroh::Gateway` (feature `iroh`): a local HTTP/1.1 port that
  sends each request to one iroh peer, as HTTP/3 through an `IrohNode`. The
  peer sees the gateway node's endpoint id as the caller. Connection
  headers and `Host` are removed. A body over the limit gets `413`, a failed
  dial `502`, and a request over the time limit `504`.
- `autumn iroh id` prints the CLI's endpoint id, for the app's
  `[iroh] allowed_peers`. The CLI keeps its own key, created `0600`.
- `autumn iroh forward <peer>` opens a local port to an app that serves iroh
  peers (`[iroh] serve_app`). Use it for `/actuator`, MCP, `curl` or a
  browser. It listens on loopback unless `--allow-non-loopback` is given.
- `autumn monitor` and `autumn export` accept `iroh://` URLs.
- `--iroh-relay` (`disabled`, `n0` or relay URLs), `--iroh-n0-dns` and
  `--iroh-key` set the CLI's endpoint. With no relay, the CLI talks to no
  third party. These commands need the CLI's `iroh` feature:
  `cargo install autumn-cli --features iroh`. See `docs/guide/iroh.md`,
  "Reach a node from the CLI".

### Fixed

- An app with `[security.trusted_hosts]` no longer refuses requests over iroh
  (`[iroh] serve_app`) with `400 Invalid Host header`. A request whose host is
  the node's own endpoint id passes: the handshake proved the caller dialed
  that key. Any other host still goes through the check.
