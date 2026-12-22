### Fixed

- **ledger-capture:** [no-plugin] the Ledger capture records statements of an
  app that uses `autumn-web` from a registry, a git dependency or `vendor/`
  (issue #4070). It looked for call sites only in the framework's own
  directory, so an app's statements had a dependency as their site, or were
  not recorded and had no plan. The site is now in the app's Cargo workspace.
