### Added

- **cli:** `autumn drain replay --log shop-1.log --kill-after 30` finds the
  requests of an access log that a restart would have cut off. It compares how
  long each request ran with the time a restart leaves it
  (`server.prestop_grace_secs`, `server.shutdown_timeout_secs` and the
  platform's own kill limit). It prints how often a restart cuts one, the
  routes, the worst moment, and the limits that cut none. It exits `2` when a
  request would be cut.
