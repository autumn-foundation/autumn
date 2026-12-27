### Breaking Changes

- **Breaking:** the generated `list()` ignores `?sort=` and `?filter[..]` on a
  `#[serde(skip)]` or `#[serde(skip_serializing)]` column, also in a
  `ListQuery` that the app builds
  ([migration guide](docs/migrations/next.md#models-list-ignores-sort-and-filter-on-a-serdeskip-column)).

### Security

- **model:** a column that the author hides from JSON with `#[serde(skip)]` or
  `#[serde(skip_serializing)]` is not a `?sort=` or `?filter[..]` key of the
  generated `list()`, as a `#[private]` column already is not. A visitor who
  could write that column in a row of their own could read it from other rows
  through the order of the list.
