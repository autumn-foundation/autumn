### Added

- **ui:** `autumn_ui::tokens::table` (also `autumn_web::ui::tokens::table`)
  holds the design tokens as Rust values, for output that is not CSS:
  `Color::Primary.in_scheme(Scheme::Dark)`, `Radius::DEFAULT.value().px()`.
  It is now the source of `tokens.css`, which is written from it and did not
  change (ADR 0060, decision 10).
