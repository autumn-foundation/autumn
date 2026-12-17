### Breaking Changes

- **Breaking:** `hash_password` returns `PasswordDigest`, and
  `verify_password` takes `&PasswordDigest`. A `#[model]` field of type
  `PasswordDigest` or `TokenDigest` without `#[private]` is a build error
  ([migration guide](docs/migrations/next.md#auth-password-digests-are-passworddigest)).

### Security

- **auth:** new secret types `PasswordDigest` and `TokenDigest`. They have no
  `Serialize`, print `<redacted>` for `Debug`, and map a `Text` column on
  Postgres and SQLite. `expose_secret()` is the named opt-out.
- **auth:** `autumn generate auth` marks every secret column `#[private]` and
  uses the new types. `totp_secret_encrypted`, recovery codes, sessions,
  remember-me and magic-link tokens are included.
- **model:** a `#[private]` column is redacted in `Debug` and is not a
  `?filter[..]` or `?sort=` key of the generated `list()`.
- **auth:** `ApiToken`, `RememberCredential`, `RememberRecord`, `CsrfToken`,
  `SubmitToken` and `OAuth2Callback` print `<redacted>` for `Debug`.
- **security:** `OAuth2ProviderConfig`, `SigningSecretConfig`,
  `ResolvedSigningKeys` and `BotProtectionConfig` hide their secrets in
  `Debug`.
