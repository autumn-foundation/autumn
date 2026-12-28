### Fixed

- **seed:** `autumn seed`, `autumn console` and `SeedContext` now use the same
  database as `autumn migrate`. They ignored `autumn-<profile>.toml`, `.env`,
  and the other spelling of a profile (`prod` / `production`), so they could
  write to the database in the base `autumn.toml`. A config file that does not
  parse now stops the seed.
