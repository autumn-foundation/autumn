### Added

- **view (experimental):** a page a model writes can show a table, a figure and
  content that opens in place. The Constela lowering of `autumn-view` builds in
  the hosts `table`, `stat` and `details`. A table reads ordinary `thead`, `tr`
  and `td` markup, and details read a `summary`. A card takes `data-view-note`,
  and a button takes `data-view-about` for its accessible name. An app can no
  longer register those three host names
  (`docs/adr/0060-autumn-view-semantic-ui.md`, amendment 11). The crate is
  unpublished, so the Claude plugin has no entry for it yet [no-plugin].

### Fixed

- **view (experimental):** the Constela lowering counts a table as two levels
  of `MAX_VIEW_DEPTH`. Before, an app host that nested tables could lower to a
  page that a native client refused as too deep.
