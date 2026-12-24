### Security

- **deps:** `ammonia`, the HTML sanitizer for rich text and Markdown, is now
  4.2.7 or later (RUSTSEC-2026-0716). Older versions let a `javascript:` link
  through when a policy allows the MathML `math` and `set` tags and `href` on
  `set`.
