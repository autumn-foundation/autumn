### Added

- **edge:** theme and CSRF for autumn-ui pages at the edge. The capsule sees
  no cookie, so the browser fills both in.
  `Document::theme_from_cookie()` links `autumn-theme.js`, a blocking
  `<head>` script that applies the `autumn.theme` cookie before the first
  paint. `Document::csrf_from_origin()` and
  `autumn_ui::csrf::csrf_input_from_origin()` render empty token slots that
  `autumn-csrf.js` fills from the new `GET /_autumn/csrf` route (`no-store`,
  mounted when `security.csrf.enabled`). A form submit or a writing htmx
  request waits for the token. Both scripts are framework scripts at
  `/static/js/` with content-hashed URLs, so an edge page links the same
  URLs as the origin.
