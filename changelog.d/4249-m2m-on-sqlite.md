### Fixed

- A model with `#[has_many(Tag, through = post_tags)]` now compiles on the
  `sqlite` backend (issue #4249). The generated `set_{plural}` used a multi-row
  `INSERT … ON CONFLICT DO NOTHING`, which Diesel does not have for SQLite. It
  now inserts one link at a time there, in the same transaction. Postgres is
  unchanged.
