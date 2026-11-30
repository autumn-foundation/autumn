### Security

- **deps:** `jsonwebtoken` 12, `ed25519-dalek` 3, `rsa` 0.10 and
  `curve25519-dalek` 5.1. An app on autumn-web no longer compiles `rsa` 0.9
  (RUSTSEC-2023-0071), `crypto-bigint` 0.5 (RUSTSEC-2026-0387) or
  `curve25519-dalek` 4.1.3 / 5.0.0 (RUSTSEC-2026-0620). An app with `jwt` and
  `push` on compiles 30 fewer crates. None of these crates' types are in autumn-web's API.
- **tenancy:** an empty `tenancy.jwt_secret` now rejects every token with
  401. jsonwebtoken 12 refuses empty HMAC keys. JWT and OIDC `id_token`
  verification also rejects a token whose `crit` header names an extension
  it does not know (RFC 7515 §4.1.11).
- **cli:** `autumn new` no longer pre-waives RUSTSEC-2023-0071 and
  RUSTSEC-2026-0387 in the generated `deny.toml`. An existing app can delete
  both waivers after it upgrades autumn-web; cargo-deny reports them unused.
