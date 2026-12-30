### Fixed

- **pagination:** on SQLite, `cursor_page` with a `cursor_key_type` returns
  each row once when the stored key is not in the form Autumn binds
  (issue #4246). A `Timestamp` from `DEFAULT CURRENT_TIMESTAMP` repeated the
  last row of each page, and a page of rows from one second repeated for ever.
  An `f32` key that raw SQL wrote had the same fault. The cursor now holds the
  key as the database stores it. Existing tables need no migration, and a
  cursor from an older release still works.
