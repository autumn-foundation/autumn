### Performance

- **search:** a vector query in array mode (Postgres without pgvector) reads
  each stored embedding from the TOAST table once instead of twice. The width
  check and the score each fetched the 768-wide array; both now read one
  in-memory copy. Buffers per query −48% on a 5,000-document index, results
  identical.
