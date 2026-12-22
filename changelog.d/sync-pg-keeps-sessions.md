### Performance

- **offline-sync:** `PgSyncBackend` keeps up to four idle Postgres sessions between calls
  instead of opening a new one (TCP connect plus password authentication)
  for every push and pull. A sync of two edits and two pulls costs 99.4%
  fewer instructions. Each replica that serves `/sync` now holds up to four
  idle backends; a session that died while idle is replaced on the next call.
