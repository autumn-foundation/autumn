### Added

- **cluster:** with `[cluster] transport = "iroh"`, a node accepts a
  connection only from a peer it knows: a seed in `seed_peers`, or a member
  it learned from a verified frame. It closes the connection from an unknown
  endpoint id after the handshake, before it reads a frame. When
  `[iroh] allowed_peers` is set, it replaces this list. `[cluster] accept_any_iroh_peer = true` is the explicit
  opt-in for open join. Put each joining node in the `seed_peers` of a node
  that it dials, or set the opt-in. A refused node waits longer between
  dials, and the node that refuses logs a warning. See
  `docs/guide/clustering.md`.
- **iroh:** the endpoint keeps no TLS session tickets. Its connections to
  other peers never send 0-RTT data, so no early request from an Autumn
  client can be replayed.
- **doctor:** the `iroh` check fails on `serve_app` with no `allowed_peers`
  and no `serve_app_to_any_peer`. It warns when the app or the cluster
  accepts any peer, and when a cluster on iroh has no seeds. It shows every
  warning at once.
