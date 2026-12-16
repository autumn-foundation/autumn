### Changed

- **perf:** [no-plugin] Counter caches (`#[belongs_to(..., counter_cache)]`,
  `#[derivation]`) keep their per-write statements prepared on each
  connection instead of preparing and closing them on every write: the
  `+n` onto a parent, the `-n` through a child row, the row-locked read of a
  child's current parent on `update`, and the self-referential table lock.
  Statements whose text carries the child id (a derivation's by-child
  delta, a tenant-scoped leg's live-child probe) still run uncached. On Postgres, posting, editing and
  deleting one counter-cached comment costs 76 syscalls instead of 90, 14%
  fewer instructions and 14% fewer allocations (`repository_counter_cache`
  bench). SQL text and results are unchanged.
