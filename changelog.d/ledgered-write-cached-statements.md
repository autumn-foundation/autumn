### Changed

- **perf:** [no-plugin] `#[repository(versioned)]` and
  `#[repository(ledgered = true)]` writes keep their per-write statements
  (the version-history insert, and the ledger's chain-head read, revision
  insert and high-water upsert) prepared on each connection instead of
  preparing and closing them on every write. On Postgres, creating a ledgered
  row and updating it twice costs 129 syscalls instead of 183 and 20% fewer
  instructions (`repository_ledgered_save` bench). SQL text and results are
  unchanged.
