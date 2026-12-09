### Added

- **edge:** autumn-ui at the edge. `autumn-edge`'s new `ui` feature re-exports
  autumn-ui as `autumn_edge::ui`, so an `#[edge]` route renders the same
  document shell, tokens and widgets as the origin. The new `EdgeAssets`
  extractor gives each asset the URL the origin gives: autumn-web installs
  `Fingerprinted` on each app route, and `autumn build` bakes the origin's
  asset map (`autumn_web::assets::asset_map`, `AUTUMN_DUMP_ASSET_MAP`) into
  the capsule. A capsule with no map falls through to the origin for those
  routes. `autumn_ui::AssetMap` is the shared format.
- **edge:** an HTML page served by a capsule now carries the `Vary: Accept`
  the origin's AEO layer gives it, and a request whose `Accept` names
  `text/markdown` falls through to the origin, which sends the Markdown copy.
  Before, the two lanes sent different headers, and the edge sent HTML to a
  Markdown request.
