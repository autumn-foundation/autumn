### Added

- **Stories:** `StoryGallery::catalogue(catalogue)` adds each fixture of an
  autumn-ui `Catalogue` to `/_stories` as a story (slug `ui-<id>`), and links
  the catalogue shell's stylesheets on each gallery page.
  `/_stories/{slug}/page` shows a fixture as a whole page in that shell. See
  `docs/guide/stories.md`.
- **Assets:** `autumn_web::assets::Fingerprinted` is an
  `autumn_ui::AssetUrls` that gives `asset_url`'s content-hashed URLs, for
  rendering UI crate markup in the app.
- **autumn-ui:** `Document::stylesheets` and `Catalogue::shell_stylesheets`.
- **CLI:** `autumn new --ui` registers the UI crate's catalogue with the
  story gallery and turns `/_stories` on in the `dev` profile.
