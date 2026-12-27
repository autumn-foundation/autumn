# autumn-ui

The design layer of the [Autumn](https://github.com/autumn-foundation/autumn)
web framework: design tokens, theme and density, the HTML document shell, and a
catalogue of fixtures and mock routes. It depends on
[maud](https://maud.lambda.xyz) only, so a UI crate built on it rebuilds in
seconds, with no database and no app build.

`autumn-web` re-exports it (`autumn_web::ui::tokens`, `autumn_web::ui::theme`),
so the preview and the production app render the same functions.

| Module | What it holds |
| --- | --- |
| `tokens` | `TOKENS_CSS` (colors in light and dark, space, type, radius, z-index, breakpoints), `FLASH_CSS`, `table` (the same tokens as Rust values, the source of `tokens.css`), and `inspect` to read a token or check contrast |
| `theme` | `Theme` (system, light, dark) from the `autumn.theme` cookie, and `Density` |
| `document` | `Document`: `<html>`, `<head>` and `<body>` with no inline script or style |
| `fixture` | `Catalogue`, `Fixture` and `Mock`: every layout and state from mock data, and fragments that answer htmx requests |
| `assets` | `AssetUrls`: markup names an asset by its served path; production hashes it, a preview does not |
| `scripts` | htmx, its SSE extension, idiomorph, the CSRF helper and the live-reload client, with their served paths, and `DEFAULT_CSP` |
| `check` | `catalogue`: render every fixture, follow its htmx URLs to the mock routes, and report an inline style or script, a class with no rule, a missing `/static/` file or an unanswered URL |
| `preview` | `Preview`: a std-only local server for a catalogue, and `run`, the one call a UI crate's binary makes for `autumn dev --ui` (feature `preview`) |

```rust
use autumn_ui::fixture::{Catalogue, Fixture, Method, MockRequest};
use autumn_ui::{AssetUrls, Document};
use maud::{Markup, html};

fn page(assets: &dyn AssetUrls) -> Markup {
    Document::new("Contacts", html! { main { input name="q" hx-get="/search" hx-target="#hits"; ul id="hits" {} } })
        .stylesheet("/static/css/app.css")
        .script("/static/js/htmx.min.js")
        .render(assets)
}

fn hits(req: &MockRequest<'_>) -> Markup {
    html! { li { "Match for " (req.param("q").unwrap_or_default()) } }
}

pub fn catalogue() -> Catalogue {
    Catalogue::new()
        .fixture(Fixture::page("contacts", "Contacts", page))
        .mock(Method::Get, "/search", hits)
}
```

Keep markup a pure function of its inputs: a handler in the app loads data,
checks permissions and builds a view model, then calls in. A fixture builds the
same view model by hand. See `docs/adr/0054-autumn-ui-markup-crate.md`.

## Changing a token

`src/tokens/table.rs` is the source. `src/tokens.css` is written from it and
stays committed, so the CSS is there to read. Edit the table, then write the
file again and review the diff:

```sh
UPDATE_GOLDEN=1 cargo test -p autumn-ui --test tokens_css
```

Without `UPDATE_GOLDEN`, that test fails when the two differ.

## Features

- `maud` (default): `document` and `fixture`.
- `axum`: `Theme` as a request extractor and `Theme::from_headers`.
  `autumn-web` turns it on. A UI crate leaves it off, so it does not build axum.
- `preview`: `Preview`, a local server for a catalogue, with `std` only. It
  serves the fixtures, the framework scripts, the app's `static/` tree and
  plugin assets, answers htmx requests from the mock routes, sends the app's
  CSP and reloads the page on a rebuild. See `docs/guide/ui-preview.md`.
- `widgets-search`, `widgets-social`, `widgets-workflow`, `widgets-charts`:
  that widget family in `widgets` and its rules in `widgets_css::WIDGETS_CSS`.
  autumn-web turns on the families it builds. The preview serves every
  family's CSS.

## Widgets

`autumn_ui::widgets` holds the framework widgets as pure functions: the
layout widgets (`card`, `hero`, `modal`, `drawer`, `tabs`, `accordion`,
`button`, ...), the feedback widgets (`alert`, `error_summary`, `toast`,
`tooltip`, `progress`, `meter`, `confirm_action`, ...), the data widgets
(`property_list`, `data_table`, `badge`, `avatar`, `kbd`) and, with
`widgets-charts`, `sparkline`, `bar_chart` and `line_chart`.
With `widgets-search`, `widgets-social` and `widgets-workflow`, it also
holds the search, social (`reaction_controls`, `comment_thread`,
`infinite_feed`) and workflow widgets; the navigation widgets (`nav_bar`, `breadcrumb`,
`theme_toggle`, `dropdown_menu`, ...) are always there.
`autumn_ui::links` holds `link_to`, `button_to` and `method_input`. A
method is a string or an `http::Method`. `autumn_ui::csrf` holds
`CsrfToken` and `CsrfFormField`. autumn-web re-exports all of them at
`autumn_web::widgets`, `autumn_web::links` and `autumn_web::security`.
There, the `CommentViewFromThread` and `CommentThreadFromSpec` traits in
the prelude build the social widgets from `#[commentable]` models (see ADR
0054, amendments 5 to 8).
