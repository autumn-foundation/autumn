### Changed

- **macros:** `#[repository(.., api = "/path")]` is behind a new default-on
  feature, `repository-api`. Without it, `autumn-macros-repository` compiles
  without its route emitter (about 0.7 s of its 13 s build), and the `api`
  key is a compile error that names the feature. `autumn new --api` lists it.

### Breaking Changes

- **Breaking:** a build with `default-features = false` that uses the `api`
  key must add `repository-api`
  ([migration guide](docs/migrations/next.md#database-the-api-key-of-repository-needs-repository-api)).
