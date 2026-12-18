### Security

- **experiments:** `PgExperimentStore` holds at most eight connections for
  its per-actor lookups, idle or in use. A lookup past that waits up to five
  seconds for one to come back, then fails. Each lookup used to open its own
  connection when none was idle, outside the app's pool, so a burst of
  anonymous visitors on a page with an A/B test held one Postgres backend
  each and could use up the server's `max_connections` for every client of
  that database.
