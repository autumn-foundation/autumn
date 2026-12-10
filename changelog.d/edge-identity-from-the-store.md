### Added

- **edge:** `autumn edge bundle --store durable-object --identity session`
  gives `needs(identity)` routes the claims of the request's session. The
  Worker reads the session cookie (`--session-cookie`, default
  `autumn.sid`) and the `session:<hex SHA-256 of the id>` record that the
  origin publishes into the tenant's Durable Object. No live record falls
  through to the origin. The capsule never sees the cookie, and its
  `needs(kv)` reads miss every `session:` key. The JS host exports
  `sessionIdentity`, `durableObjectSessions`, `sessionCookieId` and
  `sessionKey` (ADR-0058).
