### Fixed

- **cli:** `autumn canary watch` reads the stable log once, so it can come
  from a command: `--baseline <(kubectl logs -l app=shop,track=stable
  --tail=-1)`, a named pipe, or `--baseline -` when the canary is a file
  (#4050). The stable log used to be opened twice. From a pipe the second read was empty, so the
  baseline held 0 requests and a canary answering only `500` exited `0`; from
  a named pipe the second open blocked forever. Only one of `--baseline` and
  `--candidate` can be `-`.
