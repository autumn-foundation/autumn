### Breaking Changes

- **Breaking:** the session id is a typed `autumn_web::session::SessionId`
  (ADR 0061, stage 3). `SessionStore::{load, save, destroy}` take
  `&SessionId`, `Session::id` returns one, and `SessionRotation`'s ids are
  `SessionId`s. Cookies and stored keys are unchanged
  ([migration guide](docs/migrations/next.md#sessions-the-session-id-is-a-sessionid)).

### Security

- **session:** a session id no longer prints from `Debug`. `SessionId`,
  `Session` and `SessionRotation` show `SessionId(<redacted>)`, and
  `RedisStore` error text names the key prefix only.
