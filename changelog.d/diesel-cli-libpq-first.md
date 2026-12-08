### Fixed

- **cli:** when the Diesel CLI is missing, `autumn migrate`, `autumn seed` and
  `autumn doctor` now say to install the PostgreSQL client library (libpq)
  first, per OS, before `cargo install diesel_cli --features postgres`. That
  command alone failed on a machine without libpq headers (for example, with
  Postgres in Docker) after a minute or two of compiling, with
  `unable to find library -lpq`.

### Documentation

- **generators:** the "Five commands to a working CRUD app" prerequisite names
  the libpq package to install before the Diesel CLI.
  `scripts/clean-room-diesel-cli.sh` runs it as written in a fresh Ubuntu
  container.
