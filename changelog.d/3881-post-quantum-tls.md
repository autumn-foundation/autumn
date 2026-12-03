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
- **iroh:** the endpoint now asks every new client to prove its address (a
  QUIC retry) before the handshake, not only under load. A new connection
  takes one more round trip. A client that asks for a protocol the node does
  not serve now gets the error at once, not after its idle timeout.

### Added

- **tls:** `[server.tls] key_exchange = "post_quantum_only"`
  (`AUTUMN_SERVER__TLS__KEY_EXCHANGE`) makes the HTTPS and HTTP/3 listeners
  refuse a client with no ML-KEM group, for NSA CNSA 2.0 deployments. The
  default, `"hybrid"`, keeps the classical fallback.

### Breaking Changes

- **Breaking:** `TlsConfig` has a new `key_exchange` field. A struct literal
  without `..` needs `key_exchange: KeyExchange::Hybrid`
  ([migration guide](docs/migrations/next.md#tls-tlsconfig-has-key_exchange)).
