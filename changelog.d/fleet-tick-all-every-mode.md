### Fixed

- **fleet:** `FleetReplication::tick_all` ships the open databases of a
  fleet in `ShipMode::Generations` and `ShipMode::Log` too (#4080). It
  shipped only `Continuous` databases, so a test that stepped replication
  with it shipped nothing in the other modes. The replication loop is
  unchanged: it leaves these databases to their own ship timer.
