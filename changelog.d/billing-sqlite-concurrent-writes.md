### Fixed

- **billing:** concurrent webhooks and checkouts on `SQLite` no longer fail
  with `500` (issue #4144). The billing store takes the write lock before it
  reads, so concurrent writers wait for each other.
- **billing:** concurrent checkouts of one user no longer hold every pooled
  connection and time out, on `SQLite` or Postgres (issue #4144).
