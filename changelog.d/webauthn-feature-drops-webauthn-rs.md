### Changed

- **features:** autumn-web's `webauthn` feature no longer pulls in
  `webauthn-rs`. The framework never called it; passkey apps declare
  `webauthn-rs` themselves, as `autumn generate auth --passkeys` writes it. An
  app that turned the feature on without using passkeys compiles 38 fewer
  crates. If you wrote your own `webauthn-rs` entry and serialize ceremony
  state, check that it lists the `danger-allow-state-serialisation` feature:
  autumn-web no longer turns it on for you.
