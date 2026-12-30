### Fixed

- **generate:** on Postgres, one statement that deletes several rows of a
  `position` list leaves no gap (issue #4300). A cascade with
  `on_delete = delete_all`, a foreign key with `ON DELETE CASCADE`, your own
  `DELETE`, and a bulk soft delete each left one, and then **Move up** and
  **Move down** could change nothing. The generated triggers are corrected. An existing app needs a migration: see the
  [migration guide](docs/migrations/next.md#repositories-replace-the-delete-trigger-of-each-position-list-on-postgres).
