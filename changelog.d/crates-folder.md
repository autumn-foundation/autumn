### Changed

- **repo layout:** the framework crates moved into `crates/`. The `autumn`
  directory is now `crates/autumn-web`, matching its package name, and every
  other crate keeps its name (`crates/autumn-cli`, `crates/autumn-macros`, …).
  Crate names, versions and the crates.io and git dependencies are unchanged.
  An app that depends on a local checkout by path adds `crates/` to it:
  `autumn-web = { path = "../autumn/crates/autumn-web" }`.
