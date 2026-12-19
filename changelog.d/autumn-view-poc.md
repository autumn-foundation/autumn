### Added

- **view (experimental):** `autumn-view`, the phase 1 proof of concept of
  ADR 0060 (`docs/adr/0060-autumn-view-semantic-ui.md`). A screen is
  described once as a `View` tree with keyed regions and typed actions. The
  same tree renders to HTML through autumn-ui and htmx out-of-band swaps, to a
  headless renderer for tests, and to JSON for a native client. The crate is
  not published yet. `examples/view-tasks` shows one screen served to a browser
  and to a native GPUI window by the same autumn-web server, with CSRF on.
  [no-plugin]: the crate is unpublished, so apps and agents cannot depend on
  it yet; the plugin gains an entry when it is published.
