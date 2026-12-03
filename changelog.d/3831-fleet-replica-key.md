### Added

- **fleet:** `[database.fleet] replica_key` sets the replica key of each
  fleet database (issue #3831), for example
  `replica_key = "{base}/tenants/{tenant}"`. Default:
  `"{base}/fleet/tenant/{tenant}"`. An app keeps the key of a replica that
  it shipped before it moved to the fleet, so a new volume restores it.
  Every key of the database, the lake listing, purge and
  `autumn fleet restore` / `delete` / `lake` use the templated root.
  `FleetReplication::with_replica_key` and `FleetLake::with_replica_key`
  set it in code, and `FleetReplication::replica_root_of` gives the root of
  one database. Boot refuses a template that breaks a rule, or two fleets
  whose replica keys can meet. Boot logs a warning for a template without
  `{base}`.

### Breaking Changes

- **Breaking:** `DatabaseFleetConfig` has a new field `replica_key`. Add
  `replica_key: None` to a struct literal
  ([migration guide](docs/migrations/next.md#fleet-databasefleetconfig-has-replica_key)).
