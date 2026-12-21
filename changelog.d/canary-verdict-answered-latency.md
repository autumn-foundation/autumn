### Changed

- **cli:** `autumn canary verdict --errors` (and `--by-route --errors`) now
  compares the latencies of answered requests only. A `5xx` is judged by the
  error test alone, so a canary whose failures are slow, as every `500` is in
  a debug build that captures a backtrace, is reported as failing more, not as
  slower (#4085). Without `--errors`, a slower canary that also answers `5xx`
  more often gets a note pointing at `--errors`.
