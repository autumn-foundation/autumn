### Changed

- `cursor_page` with `cursor_key_type` starts at the cursor in the index. It
  read every row before the cursor, so a page got slower the deeper it was: on
  a feed of 800,000 posts, the page 400,000 rows down read 96,300 buffers and
  now reads 16. The pages are the same. It needs an index on the cursor's
  columns: see "Index the cursor" in `docs/guide/pagination.md`.
