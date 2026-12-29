### Performance

- `save_many_skip_invalid`, the write of a generated CSV import, no longer sends
  every row of a rejected batch again in its own transaction. On Postgres it
  splits the batch into small pieces and sends single rows only around the bad
  ones. 1,000 rows with one bad row take 179 statements instead of 3,004. The
  saved rows, their order and the reported errors are unchanged. A file in which
  half of the rows or more are bad takes up to 8% more statements.
