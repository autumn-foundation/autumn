### Fixed

- **CLI:** an app made by `autumn new --ui` runs its UI crate's tests in CI.
  The generated workflow runs `cargo test --workspace` and
  `cargo clippy --workspace`. `autumn test` adds `--workspace` when the app is
  a root package with workspace members and no `default-members`. Before, a
  bare `cargo test` tested only the app, so the catalogue check did not run.
  `autumn upgrade` updates the workflow of an older `--ui` app when its
  scaffold manifest shows that nobody edited the file.
- **autumn-ui:** `check::catalogue` reads escaped characters, quoted strings
  and unquoted `url(…)` values in a stylesheet. A class such as
  `content-[';']`, `content-['{']` or `content-['→']` is no longer reported
  as unstyled. A `.` in a quoted attribute selector or an escaped `\.` no
  longer counts as a class.
