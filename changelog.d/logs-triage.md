### Added

- **cli:** `autumn logs triage --log <FILE>` groups the warnings and errors of
  an Autumn log (JSON or text) into families: every word that holds a digit
  is masked, and templates of one level and target whose words overlap by
  `--similarity` (default 0.7) merge. It prints each family's count, share,
  first and last time seen and an example. With `--baseline <FILE>` it marks
  the families the baseline lacks as `NEW` and exits 2, so a canary that is
  as fast as stable but fails in a new way is caught. `--level error` keeps
  errors only; `--log -` reads standard input.
