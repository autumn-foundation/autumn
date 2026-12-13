### Changed

- **sync:** `PgSyncBackend::ensure_schema` creates a partial index on
  tombstones, `autumn_sync_rows_tombstone_version_idx`, so
  `gc_tombstones` no longer reads the whole `autumn_sync_rows` table while
  it holds the push lock (sweep buffers −88% at 1M and 3M rows). A table
  made by an earlier release gets it from `CREATE INDEX CONCURRENTLY` on a
  background thread, which blocks no writes. See
  `docs/perf/sync-tombstone-gc/`.
