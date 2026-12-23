### Added

- **iroh:** `autumn_iroh_refused_peers_total` counts each connection that the
  endpoint closes because the peer may not connect. The `alpn` label names the
  protocol. It counts a peer that is not on `[iroh] allowed_peers` and a peer
  that the cluster does not know (issue #4067).

### Fixed

- **iroh:** a peer that is not on `[iroh] allowed_peers` now logs a warning
  with its endpoint id. Before, it logged at debug level only. The first
  refusal of each protocol logs, and then each 100th (issue #4067).
