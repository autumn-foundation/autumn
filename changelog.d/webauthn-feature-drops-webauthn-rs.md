### Changed

- **Breaking:** **features:** autumn-web's `webauthn` feature no longer pulls in
  `webauthn-rs`. A hand-written `webauthn-rs` entry must now list
  `danger-allow-state-serialisation` itself if the app serializes ceremony state
  ([migration guide](docs/migrations/next.md#features-webauthn-no-longer-turns-on-webauthn-rs-features)).
  Apps from `autumn generate auth --passkeys` already do. An app that turned the
  feature on without using passkeys compiles 38 fewer crates.
