# ADR 0056: Post-Quantum Key Exchange for Every Framework TLS Connection

- Status: Accepted
- Date: 2026-12-03
- Deciders: Autumn maintainers
- Tags: security, tls, crypto

## Context

On 2026-12-02 NSA advised owners and vendors of National Security Systems to
move to post-quantum cryptography now, and to give priority to the CNSA 2.0
suite (ML-KEM-1024, ML-DSA-87, AES-256, SHA-384).

The urgent threat is "record now, decrypt later": an attacker records TLS
traffic today and decrypts it when a quantum computer can break the key
exchange. Only the key exchange is exposed to that attack. A signature cannot
be forged after the handshake is over.

Before this change every framework TLS config used rustls with `ring`. `ring`
has no ML-KEM, so every connection used a classical group (X25519 or a NIST
curve). The rustls default provider, `aws-lc-rs`, already has
`X25519MLKEM768`, the IETF hybrid that browsers send.

## Inventory

| Surface | Primitive | Quantum risk | Who sets it |
| --- | --- | --- | --- |
| HTTPS, HTTP/3 listeners | TLS key exchange | Record now, decrypt later | Autumn (this ADR) |
| HTTP client, webhooks, Postgres, Redis, SMTP, ACME | TLS key exchange | Record now, decrypt later | Autumn (this ADR) |
| iroh endpoint | QUIC TLS key exchange | Record now, decrypt later | Autumn (this ADR) |
| TLS certificates | RSA, ECDSA | Forgery only, not retroactive | Public CAs |
| JWT `RS*`, `PS*`, `ES*`, `EdDSA` | Signatures | Forgery only | App choice; ML-DSA is a follow-up |
| Sessions, confidential columns, credentials | AES-256-GCM, HMAC-SHA256 | None at these key sizes | Autumn |
| Web Push | P-256 ECDH (RFC 8291) | Record now, decrypt later | Push services |
| WebAuthn | Authenticator keys | Forgery only | Authenticators |
| SES/SNS webhooks | RSA signatures | Forgery only | AWS |
| Web Bot Auth | Ed25519 | Forgery only | The spec |

## Options

1. Keep `ring` and write a hybrid group on the RustCrypto `ml-kem` crate.
   Rejected: a new dependency, a hand-written hybrid, and no validated ML-KEM.
2. Move framework TLS to the rustls `aws-lc-rs` provider. rustls maintains
   the hybrid. `aws-lc-rs` was already in the lockfile (OpenTelemetry, the S3
   SDK, the CLI release build) and builds on Linux, macOS and Windows CI.
3. Option 2 behind an opt-in feature. Rejected: the safe path must be the
   default, and a default build would stay exposed.

## Decision

Option 2.

- `autumn_web::tls_provider::provider()` is the one provider for framework
  TLS. It is `aws-lc-rs` with these groups, in order: `X25519MLKEM768`,
  `MLKEM1024`, `SECP256R1MLKEM768`, `X25519`, `SECP256R1`, `SECP384R1`.
- `X25519MLKEM768` is first because browsers and current TLS stacks send it.
  `MLKEM1024` is next for peers that follow CNSA 2.0.
- The classical groups stay last, so a peer with no post-quantum group still
  connects. TLS 1.3 signs the transcript, so an attacker in the path cannot
  force a classical group on two peers that both have a post-quantum one.
- Dependencies that build their rustls config from the process default
  (`redis`, `instant-acme`, `lettre`) get this provider through
  `tls_provider::install_process_default()`. A provider that the app
  installed stays.
- The iroh endpoint takes the same provider through
  `Endpoint::Builder::crypto_provider`, and iroh builds with `tls-aws-lc-rs`.
  This replaces the "ring stays the only TLS backend" line of ADR 0053.
- The rustls feature `prefer-post-quantum` is on, so a client that a
  dependency builds from the stock `aws-lc-rs` provider also sends
  `X25519MLKEM768` first.
- A test scans `autumn-web/src` and fails on a `ring` provider.
- `[server.tls] key_exchange = "post_quantum_only"` is the explicit opt-in to
  refuse classical clients on the listeners. The default stays `"hybrid"`, so
  no app loses a client it serves today.

## Consequences

- An app build compiles `aws-lc-sys` (C). It needs a C compiler on the host.
  A cross-compiled target follows the `aws-lc-rs` platform requirements.
- A ClientHello with `X25519MLKEM768` is about 1.2 KB larger. Middleboxes
  that drop large ClientHellos are rare now that browsers send it.
- Certificates and JWT signatures stay classical. ML-DSA JWT algorithms are
  the follow-up (#3881). iroh endpoint identities stay Ed25519: iroh sets
  them.
