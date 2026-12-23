### Fixed

- **routing:** `#[get(.., timeout_ms = 0)]` is now a compile error, on every
  route macro. Before, it compiled and the route answered each request with a
  `503` without calling the handler. Write `timeout = "off"` to disable the
  deadline on a route (issue #3974).
