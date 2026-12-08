### Added

- **fleet:** continuous replication for plugin engines. `ShipMode::Log {
  every, base_every }` ships a base generation, then only the engine's
  change log every `every`: a ship costs the bytes written, not the size of
  the database. An engine implements `log_base`, `read_log`, `log_shipped`
  and `replay_log`. A restore (`restore_missing`, `restore_latest`, a
  fail-back, a restore to a point in time) downloads the newest base and the
  log records after it, checks each hash, and replays them before the
  database opens. Each record is fenced like every other replica write. The
  lake gives a base's records to the sink in `LakeMember::log`, and the
  conformance kit adds `fleet-log-replay`. See "Log mode" in
  `docs/guide/sqlite-fleet.md`.
