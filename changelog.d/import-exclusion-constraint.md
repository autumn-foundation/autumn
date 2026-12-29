### Fixed

- `save_many_skip_invalid`, the write of a generated CSV import, skips a row
  that breaks a Postgres exclusion constraint, such as a booking that overlaps
  another one. The error is reported for that row. Before, one such row stopped
  the call and no error named the row.
