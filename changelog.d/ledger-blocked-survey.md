### Performance

- **jobs:** on Postgres, the gauge of jobs that wait on a `concurrency` limit
  (`blocked_on_concurrency` in `/actuator/jobs`) reads the running jobs once per
  5-second refresh, not once per waiting job. With 50,000 waiting jobs a refresh
  reads 95–97% fewer buffers. The numbers it reports do not change.
