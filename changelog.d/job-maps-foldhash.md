### Performance

- **jobs:** the job registry, the job admin memory backend, the local queue
  buffer and the capsule scope registry hash their keys (job names, queue
  names and framework-generated ids) with foldhash instead of SipHash. Maps
  keyed from job payload fields (unique keys, concurrency groups) keep
  SipHash. Per job on the `job_dispatch` workload: 9.4% fewer instructions
  (`docs/perf/bolt/autumn-web/job_dispatch/`).
