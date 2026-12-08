### Performance

- **search:** the Postgres search store reads a keyword page and its total
  in one statement (`COUNT(*) OVER ()`) instead of a `COUNT` followed by the
  page query. Statements per search drop from 2 to 1, and shared buffers per
  search by 5–34% on a 160,000-document fixture. The page and its total now come
  from one snapshot. A page past the end still reports the true total.
