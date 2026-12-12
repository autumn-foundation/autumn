### Fixed

- **cli:** `autumn logs triage` no longer calls a brand-new panic "in the
  baseline" when the app runs with `RUST_BACKTRACE` set (#3968). The
  `backtrace` field of a panic event is left out of the template, where its
  frames, shared by every panic, made any two panics one family. The frames
  now name the panic site instead: the first frame past the panic machinery,
  printed as `at <site>` under the family. Two panics at different sites are
  two families, and a baseline family only matches when its site is the same
  (a log written without `RUST_BACKTRACE` has no site and is matched by its
  words, as before). The report no longer prints whole backtraces.
