### Performance

- **version history:** a new framework migration drops the two
  `_autumn_version_history` indexes that no framework query reads:
  `idx_autumn_version_history_time` and `idx_autumn_version_history_actor`
  (issue #3803). Each versioned write now updates two indexes, not four.
  In the measured workload, buffers fall 29–32% and WAL per append falls
  16–28%. History reads do not change. If your app queries the table by
  `actor`, add your own index with its own name
  ([guide](../docs/guide/version-history.md#indexes)).
