### Fixed

- **repository:** an update that sets no column returns the current row. This
  is true for `update`, `update_many` and the generated `PUT` handler, as on a
  repository with `hooks`. Before, a body such as `{}`, or one whose only field
  name was misspelled, got a `500` (#4301).
- **repository:** `update` of a row that does not exist is a `404` on a
  repository without `hooks` too. Before, it was a `500`.
- **server timing:** a query that diesel cannot build no longer panics in the
  request query timer. The caller gets the diesel error.
