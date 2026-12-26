### Performance

- The counters of the admin jobs dashboard, which every open tab polls every 2
  seconds, no longer read the five job lists that they do not show. On Postgres
  a poll sends 4 statements instead of 9 and reads 27% to 53% fewer buffers.
  A custom `JobAdminBackend` can override the new `counts` method. The default
  takes the totals from `snapshot`, as before.
