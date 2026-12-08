### Security

- **csrf:** with `security.csrf.enabled = true`, a `WebSocket` handshake whose
  `Origin` is neither this app nor an `[cors] allowed_origins` entry now gets
  `403`. Before, the CSRF layer passed every handshake, so a page on another
  site could open a session-authenticated `#[ws]` route as the signed-in user
  whenever the browser sent the session cookie (`session.same_site = "None"`,
  or a same-site sibling origin). A handshake with no `Origin` (a client that
  is not a browser) is not checked. To accept another origin, add it to
  `[cors] allowed_origins`; to accept any origin on one socket path, list the
  path in `security.csrf.exempt_paths`.
