### Fixed

- **cli:** `autumn build` prints a `✗` line and exits 1 when `cargo build`
  or `cargo metadata` cannot start, `cargo metadata` prints bad JSON, or the
  working directory cannot be read. Before, the CLI panicked with exit
  code 101. Every other exit code and message of `autumn build`,
  `autumn openapi export` and `autumn routes audit` is the same.
