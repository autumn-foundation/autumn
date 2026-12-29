### Performance

- **build:** [no-plugin] the route macros (`#[get]` and its siblings,
  `#[static_get]`, `#[ws]` and the `#[repository(api = ...)]` routes) pass
  every handler to axum as one type. axum's service stack now compiles once per
  crate instead of once per route. A crate with 349 routes builds its tests in
  136 s instead of 174 s. A request makes one more indirect call and no more
  allocations. The error for a function that is no handler now names
  `Handler<_, AppState>`.
