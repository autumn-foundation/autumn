### Added

- **autumn-ui:** `Preview` (feature `preview`), a local server for a fixture
  catalogue with `std` only. It serves each fixture as a page, the app's
  `static/` tree and plugin assets, real htmx, and the mock routes, with the
  app's Content Security Policy and live reload. See `docs/guide/ui-preview.md`.
- **autumn-ui:** `autumn_ui::scripts` holds htmx, its SSE extension,
  idiomorph, the htmx CSRF helper, the live-reload client and `DEFAULT_CSP`.
  autumn-web serves the same bytes from there, at the same paths.
