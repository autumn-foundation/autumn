### Breaking Changes

- **Breaking:** **cache:** `CacheResponseLayer` stores a page in a `scoped`
  group or a nested router under its full path. Code that removes one page by
  hand calls `invalidate("http:/products/1")`, not `invalidate("http:/1")`
  ([migration guide](docs/migrations/next.md#caching-a-page-in-a-scoped-group-is-stored-under-its-full-path)).

### Fixed

- **cache:** two `scoped` groups that share one cache store no longer answer
  with each other's pages. `/products/1` and `/posts/1` had the same key.
  (#4255)
