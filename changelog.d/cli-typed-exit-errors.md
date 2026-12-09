### Fixed

- **cli:** `autumn routes`, `autumn task`, `autumn graph` and the other
  commands that build and run the app print a `✗` line and exit 1 when
  `cargo build` or `cargo metadata` cannot start or prints bad JSON. Before,
  the CLI panicked with exit code 101. Every other exit code and message is
  the same.
