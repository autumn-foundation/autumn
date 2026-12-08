### Added

- **CLI:** `autumn dev --ui` runs only the app's UI preview: it builds the UI
  crate (autumn-ui and maud, no app build, no database), restarts it on each
  save, and reloads the page, with the same error overlay. `autumn dev
  --with-ui` runs the app and the preview side by side. The UI crate is
  `[dev] ui_package`, else `<app>-ui`. See `docs/guide/ui-preview.md`.
- **autumn-ui:** `autumn_ui::preview::run(catalogue)` and
  `Preview::from_env`, so a UI crate's preview binary is one line.
  `examples/todo-app-ui` is the todo list as a UI crate.

### Fixed

- **CLI:** `autumn dev` on Linux no longer rebuilds in a loop. The file
  watcher reports a file that was only opened, and Cargo opens each manifest
  on every build. The loop now counts an event only when the file is gone or
  its modification or status change time moved since the loop last acted on
  it. A file moved or unpacked into the tree with an old time still counts.
