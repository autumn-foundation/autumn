### Added

- **autumn-ui:** a new crate for the design layer, built on `maud` only, so an
  app's UI crate rebuilds in seconds with no database and no app build. It
  holds the design tokens (`tokens::TOKENS_CSS`, `FLASH_CSS`, and
  `tokens::inspect` to read a token or check WCAG contrast), `theme::Theme`
  and `theme::Density`, a `Document` shell with no inline script or style,
  and a `fixture::Catalogue` of fixtures and mock routes that answer htmx
  requests from mock data. `concat_const!` joins `const` text at compile
  time. `autumn_web::ui::tokens` and `autumn_web::ui::theme` re-export it, so
  every existing path still works; `ui::tokens::inspect` is new there too.
