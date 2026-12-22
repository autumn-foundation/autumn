### Fixed

- The admin guide (`docs/guide/admin.md`) now reaches the admin page in a fresh
  app. It mounts the panel with `autumn plugin add`, and shows how an account
  gets the `admin` role. A test runs the guide's commands and code (#4162).
- `autumn generate admin` prints the steps that remain: mount the panel,
  declare `mod admin;`, register the adapter, and give an account the `admin`
  role (#4162).
- Generators that run in the same second no longer give two migrations the same
  version. `autumn migrate` failed or ran them in name order (#4162).
