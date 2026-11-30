### Performance

- **jobs:** an enqueue and a run on the local backend no longer deep-copy the
  job's JSON payload three extra times when no `JobInterceptor` is installed.
  Per job on the `job_dispatch` workload: 10.9% fewer instructions, 27% fewer
  allocations (`docs/perf/bolt/autumn-web/job_dispatch/`).
