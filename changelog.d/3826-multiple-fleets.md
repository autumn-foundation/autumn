### Added

- **fleet:** an app can run more than one fleet at once (issue #3826), for
  example the `SQLite` fleet of `[database.fleet]` and a DuckDB fleet of an
  engine plugin. Name every fleet but one with `DatabaseFleet::named`
  (`DatabaseFleetBuilder::name` for `SQLite`) and a `FleetName`. A named
  fleet ships under `<root>/fleets/<name>/fleet/`, keeps its own tombstones
  on the control database and reports `replication:fleet:<name>`. The
  default fleet keeps its keys and indicator names, so an app with one fleet
  sees no change.
- **fleet:** `autumn_web::fleet::join_ownership` serves every fleet of the
  app under one slot ownership: one owner and one epoch for every engine.
  `[database.fleet]` joins it too. At shutdown each fleet's
  `release_ownership` votes, and the last vote releases the ranges only
  when every fleet is ready.
- **fleet:** `insert_fleet`, `fleet_named`, `fleet_names`, `resolve_named`
  and `resolve_key_named` find one of several fleets of one engine by name.
- **fleet:** `InstallReplicationError::FleetRootShared` refuses a second
  fleet on one fleet root. `InstallReplicationError::RootInUse` now names
  the fleet (`name`) and refuses only a second fleet of the same name.
