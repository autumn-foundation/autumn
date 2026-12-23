### Security

- **markdown:** the HTML sanitizer `ammonia` is now 4.2.7 or later, which fixes
  RUSTSEC-2026-0716 (an XSS through the `set` tag). Run
  `cargo update -p ammonia` if your `Cargo.lock` has an older version.
