### Changed

- **templates:** **Breaking:** Autumn moves from maud 0.27 to 0.28. `Markup` is
  now `Html`, `Render` is now `ToHtml`, and `PreEscaped(..)` is now
  `Html::from_already_escaped(..)`. An app or plugin that uses `html!` must set
  `maud = "0.28"`. The prelude exports `Html`, and `Markup` stays as a
  deprecated alias. The `autumn_web::a11y` controls and `HtmxFragments`
  implement `maud::ToHtml`, so call `.to_html()`, not `.render()`. See the
  [migration guide](docs/migrations/next.md#templates-maud-028-renames-markup-to-html-and-removes-preescaped).
