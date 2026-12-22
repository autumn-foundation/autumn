### Fixed

- **sqlite:** boot and `autumn migrate` create the missing directory of the
  control database file. Before, boot failed with "unable to open database
  file". An error from a SQLite open now names the database (issue #4081).
