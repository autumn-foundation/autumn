### Performance

- **retention:** each batch of a Postgres retention sweep now finds its rows
  by tuple address (`ctid`) with a TID scan. Before, it found them again
  through the primary-key index, at 3 to 4 index pages per row. In a
  benchmark of 100,000 to 1,000,000 rows on Postgres 16, a full pass reads
  19% to 57% fewer buffers. A full pass deletes the same rows. A row that a
  concurrent `UPDATE` rewrites while its batch waits goes in a later batch.
  If the pass ends first, the pass reports `truncated` and the next pass
  deletes the row.
