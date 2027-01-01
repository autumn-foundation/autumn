### Performance

- **counter caches:** on Postgres, `save_many`, `update_many` and `upsert_many`
  write the counters of all the parents in a batch with one `UPDATE` for each
  counter, not one for each parent. Saving 1,000 comments on 991 posts by 975
  users sends 6 statements and not 1,970. The call reads about a quarter more
  buffers, because it locks the parents in id order first.
