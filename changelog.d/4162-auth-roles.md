### Added

- `autumn generate auth --roles` adds a nullable `role` column and copies it to
  `session["role"]` at each sign-in, so `#[secured("admin")]` and
  `autumn-admin-plugin` work with the generated accounts (#4162).
