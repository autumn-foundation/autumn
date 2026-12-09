### Changed

- **macros:** three `#[repository]` keys are behind new default-on features of
  `autumn-web`: `api = "/path"` (`repository-api`), `retention(..)`
  (`repository-retention`) and `position(..)` (`repository-position`). With
  a feature off, `autumn-macros-repository` compiles without that key's code,
  and the key is a compile error that names the feature. With all three off
  the macro crate builds about 2.3 s faster (14.2 s to 11.8 s). `autumn new --api` lists all
  three.

### Breaking Changes

- **Breaking:** a build with `default-features = false` that uses one of these
  keys must add its feature
  ([migration guide](docs/migrations/next.md#database-repository-keys-need-their-repository--features)).
