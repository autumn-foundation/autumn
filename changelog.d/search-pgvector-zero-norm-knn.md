### Fixed

- **search:** in pgvector mode, a filtered k-NN query (`similar_to`,
  `similar_for`, any tenant or visibility filter) no longer comes back short
  or empty when the index holds documents whose embed text was empty. Their
  all-zero vectors scored NaN, which Postgres sorts first and holds equal to
  itself, so the guard meant to drop them (#2313) kept them and they took the
  `LIMIT` slots. Each k-NN statement also reads a row's vector once instead of
  two or three times: −57% buffers on a 768-dimension index.
- **search:** turning pgvector mode on (setting `search.embedding_dimensions`)
  over an index that already held `double precision[]` embeddings failed every
  boot: the adoption `UPDATE` cast the array through its text form, which
  pgvector rejects. It now casts the array directly.
