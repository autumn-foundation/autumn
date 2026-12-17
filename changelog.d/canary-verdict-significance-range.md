### Fixed

- **cli:** `autumn canary verdict` refuses a `--significance` or `--accuracy`
  outside `(0, 1)` and exits 1, as `autumn canary watch` already does. A
  significance of `0` or `nan` used to make every test pass, so a canary that
  answered `500` to every request got `✅ NO MORE ERRORS` and exit 0; `1` or
  more failed every test.
