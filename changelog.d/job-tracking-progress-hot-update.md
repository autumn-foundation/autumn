### Performance

- **jobs:** on Postgres, a tracked job's progress write (`mark_running`,
  `set_progress`) leaves `updated_at` and `expires_at` alone when they were
  refreshed less than a minute ago (or 1% of `jobs.tracking.ttl_secs` or of
  `[retention] job_tracking`, if that is less), so the update is HOT and
  touches none of the table's three indexes. The settling write still gives
  the result the full TTL. Measured on a 1M-row table: update buffers −38%,
  update WAL records −57%.
