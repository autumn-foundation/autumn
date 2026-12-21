### Documentation

- **sqlite:** the "no Postgres client" recipe in the SQLite guide now lists
  every other default feature. It listed 12 of 38, so an app built from it
  lost `repository-api`, and the `#[repository(.., api = "/api/…")]` that
  `autumn generate scaffold` writes failed to compile. The agent skill's
  default feature list is corrected too, and a new docs gate
  (`cargo xtask check docs-default-features`) keeps every stated default set
  equal to `Cargo.toml`.
