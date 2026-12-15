### Fixed

- `autumn generate wizard` now adds `serde` and `validator` to the app's
  `Cargo.toml` when they are missing. The generated step structs derive
  `Serialize`, `Deserialize` and `Validate`, so a fresh `autumn new` app
  failed to compile after following the wizards guide (#4024).
  `autumn destroy wizard` removes them again with the last wizard.
