### Fixed

- **cluster:** `autumn_cluster_frames_dropped_total` now counts each frame that
  the transport could not deliver. This includes a frame lost to a failed dial
  or a failed write, on TCP and on iroh. Before, it counted only a full peer
  queue, so a peer that nobody could dial moved no counter for about a minute
  (issue #4069). The counter now grows while a peer is down.
