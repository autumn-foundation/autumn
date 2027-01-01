### Fixed

- **repository:** Plain and hooked PostgreSQL repositories now use 1 ms for
  positive statement timeouts below 1 ms. Explicit zero still disables the timeout.
