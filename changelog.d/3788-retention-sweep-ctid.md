### Performance

- **retention:** each batch of a Postgres retention sweep now finds its rows
  by tuple address (`ctid`) with a TID scan. Before, it found them again
  through the primary-key index, at 3 to 4 index pages per row. A batch of
  500 rows reads about 1,500 to 2,000 fewer buffers on every swept table. A
  full pass deletes the same rows. A row that a concurrent `UPDATE` rewrites
  while its batch waits goes in a later batch. If the pass ends first, the
  pass reports `truncated` and the next pass deletes the row.
