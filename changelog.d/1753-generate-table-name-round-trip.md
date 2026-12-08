### Fixed

- **cli:** `autumn generate model`, `scaffold` and `auth` refuse a resource name whose table `#[model]`
  would read back differently from its struct name, and names the spelling to
  use instead. `post_2`, `post_`, `blog__post` and `HTTP_log` used to generate
  a `schema.rs` table (`post_2s`) that the bare `#[autumn_web::model]` on
  `Post2` looked up as `post2s`, so the app did not compile (same class as
  #1753).
