### Performance

- **webhooks:** the SQL outbound webhook store reads the stored delivery log
  before a write only when the write is a failure, the one outcome that uses
  it. The dispatch write and a successful delivery skip the read: on the
  `docs/perf/webhook-log-read` workload, statements per delivery go from 9.17
  to 7.15 (−22%) and buffers from 47.7 to 40.6 (−14.9%). No schema change.
