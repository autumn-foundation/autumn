### Security

- **session:** a request that was running during a logout, or during a
  `rotate_id()` such as a password change, no longer brings the old session
  back. The session layer saved the data it had loaded without checking that
  the session still existed, so a holder of a captured cookie could keep one
  request open, wait for the logout, and use the cookie again. The layer now
  writes a loaded session only if the store still has it, and otherwise sends
  no session cookie.

### Added

- **session:** `SessionStore::update` writes a session only if it still
  exists. It has a default, so existing stores compile unchanged and are
  covered. The default loads and then saves; override it with one atomic
  operation if your backend has one. The memory and Redis stores do.
