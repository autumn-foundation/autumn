### Fixed

- **replication:** a write in flight when the SQLite replicator starts a
  checkpoint no longer costs a new base snapshot of the whole database. The
  replicator waits for that write and ships it, then checkpoints.
