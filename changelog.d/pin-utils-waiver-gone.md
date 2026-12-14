### Security

- **supply-chain:** `autumn new` no longer ships a waiver for
  RUSTSEC-2026-0441 (`pin-utils`, unmaintained). autumn-web now asks for
  `loom` 0.7.3, which dropped `pin-utils`, and `wasmtimer` 0.4.5 (under
  `--bundled-pg`) dropped it too, so a scaffolded app's graph no longer
  contains it. An existing app can delete the waiver once `cargo deny`
  reports it unused.
