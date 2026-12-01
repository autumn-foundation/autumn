### Added

- **devtools:** a dev-only devtools protocol at `/_autumn/devtools`, the
  server half of the Autumn panel for Chrome devtools. With
  `[dev] devtools = true`, the `dev` profile of a debug build records each
  request (route, handler, status, timing, every SQL statement with its N+1
  template, htmx headers and error) and serves it as JSON and Server-Sent
  Events, joined to the browser's request by `X-Request-Id`. Every dev
  response carries an `X-Autumn-Devtools` discovery header. Reads need a local
  `Host`, the `X-Autumn-Devtools: 1` header and a same-origin or extension
  `Origin`; anything else is a 403 with no CORS headers. SQL bind values are
  hidden unless `devtools_sql_params = "show"`. New crate
  `autumn-devtools-core` holds the protocol types, ring buffer, redaction,
  guard and row join, with Verus models in `verification/devtools_*.rs`. See
  `docs/guide/devtools.md` and ADR 0055.
