### Performance

- **counter_cache / derivation:** on Postgres, a counter-cache or derivation
  repair (`run_backfill`, `recompute`, `counter_cache_recompute`) computes each
  parent's ground truth once instead of twice when the parent needs a repair.
  A derivation adopted on a populated table reads about a third fewer buffers
  and half the child rows. Re-sweeps of a healthy table are unchanged. A
  tenant-scoped counter cache, and SQLite, keep the previous statement.
