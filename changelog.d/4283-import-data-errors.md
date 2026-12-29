### Fixed

- `save_many_skip_invalid`, the write of a generated CSV import, skips a row
  with a value that Postgres cannot store: one too long for its column, one
  with a NUL character, or a number out of range. The error is reported for
  that row. Before, one such row stopped the import and no error named the
  line (#4283). An error that no row caused, such as a timeout, still ends the
  call.
