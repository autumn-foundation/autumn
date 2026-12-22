### Fixed

- **generate wizard:** the generated step, 422 and confirm pages were bare
  HTML fragments, with no `<title>`, `lang`, heading, `<main>` or
  stylesheet, so the progress indicator rendered unstyled and axe reported
  two serious violations on every page. They now render through a
  `wizard_page` helper that adds the wizard's heading and uses the app's
  shared `layout` (or a minimal document when the project has none). Each
  page is titled after its step, for example `Shipping - Checkout`.
