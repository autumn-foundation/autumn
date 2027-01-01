### Security

- **deps:** `ammonia`, the HTML sanitizer for rich text and Markdown, is now
  4.2.9 or later (RUSTSEC-2026-0756). Versions 4.2.0 to 4.2.8 panic on deeply
  nested CSS when a policy uses `filter_style_properties`. Run
  `cargo update -p ammonia` if your `Cargo.lock` has an older version.
