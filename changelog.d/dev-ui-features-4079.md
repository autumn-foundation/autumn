### Fixed

- **cli:** `[dev] ui_features` in `autumn.toml` names the Cargo features that
  `autumn dev --ui` and `--with-ui` build the UI crate with, so a preview
  binary behind `required-features` runs (issue #4079). A missing preview
  binary now prints a hint. See `docs/guide/ui-preview.md`.
