### Performance

- **build:** [no-plugin] `#[edge]` routes pass every handler to axum as one
  type, so axum's service stack compiles once per crate and not once per edge
  route. The code that begins, commits and rolls back a transaction also
  compiles once, and not once for each generated repository write or `Db::tx`
  call.
