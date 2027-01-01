### Performance

- An app that logs JSON at the default `info` level serves more requests per
  second, with no change to the app. In the benchmark app on one core, a JSON
  create serves 27% more, a JSON list 24% more, an HTML page 23% more and one
  JSON record 22% more.
  - The fields of a request's span are copied into its log lines. Before, each
    line parsed them from JSON and wrote them again, two times. The bytes of a
    line are the same.
  - While the server accepts requests, one thread writes the log lines together,
    at most 5 ms later. Before, each line was a system call on a request thread.
    No line is dropped, and a `WARN` or `ERROR` line is written at once.

### Added

- `log.buffered` (default `true`, environment variable `AUTUMN_LOG__BUFFERED`).
  Set it to `false` to write every JSON log line at once. A process that is
  killed or calls `std::process::exit` can otherwise lose the `INFO` lines of its
  last 5 ms.

### Breaking Changes

- **Breaking:** `LogConfig` has a new `buffered` field. A struct literal that
  names every field adds it, or ends with `..LogConfig::default()`
  ([migration guide](docs/migrations/next.md#config-logconfig-has-a-buffered-field)).
