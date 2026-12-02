### Performance

- **counter cache:** a tenant-scoped counter cache (`counter_cache_tenant`)
  now folds the children of one parent in one tenant into a single `+ n`,
  as an untenanted leg already did. A `save_many` chunk sends one counter
  `UPDATE` per distinct parent instead of one per row, without the
  per-row probe of the child's tenant: counter `UPDATE` buffers −47% to
  −77% at chunks of 10 to 1,000 (`docs/perf/counter-cache-tenant-fold/`).
