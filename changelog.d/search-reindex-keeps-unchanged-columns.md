### Performance

- **autumn-search:** on Postgres, a reindex keeps the stored `fields`,
  `content`, `search_vector` and embedding columns when the incoming value is
  equal, instead of writing them again. A reindex after a repository update
  that changed no indexed text, or a backfill run over a current index, no
  longer writes a new TOAST copy of the document and can be a HOT update, so
  the GIN index is not rewritten. On a 100,000-document index: WAL −55% per
  unchanged reindex, −45% for a backfill re-run. `updated_at` still advances
  on every write, and search results are unchanged.
