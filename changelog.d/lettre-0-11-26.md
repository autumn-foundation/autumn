### Security

- **mail:** the `mail` feature now requires `lettre` 0.11.26 or later, which
  fixes RUSTSEC-2026-0665 to RUSTSEC-2026-0669 (SMTP command and header
  injection through line breaks, quadratic line-ending conversion, file
  transport path traversal, predictable MIME boundaries on wasm). The
  lockfile also takes `p521` 0.14.1 for RUSTSEC-2026-0662.
