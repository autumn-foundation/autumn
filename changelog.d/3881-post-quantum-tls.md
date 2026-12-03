### Security

- **tls:** (#3881) every framework TLS connection now offers post-quantum key
  exchange first (`X25519MLKEM768`, then `MLKEM1024`), with the classical
  groups kept for older peers. This covers the HTTPS and HTTP/3 listeners, the
  iroh endpoint, the framework HTTP client and webhooks, Postgres, Redis, SMTP
  and ACME. The
  provider is `autumn_web::tls_provider::provider()`, on `aws-lc-rs`, because
  `ring` has no ML-KEM. A recorded session cannot be decrypted later by a
  quantum computer. See `docs/guide/tls.md` and ADR 0056.

### Changed

- **build:** the framework TLS stack now builds on `aws-lc-rs`, not `ring`.
  The build needs a C compiler on the host. See the `aws-lc-rs` platform
  requirements for cross-compiled targets.
