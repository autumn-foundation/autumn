# ADR 0054: autumn-ui, the Design Layer as a maud-only Crate

- Status: Accepted
- Date: 2026-11-29
- Deciders: Autumn maintainers
- Tags: ui, dev-loop, compile-time, design-tokens, htmx

## Context

To see a markup or style change, a developer rebuilds the app, which links
autumn-web (36 default features, 78 direct dependencies, about 686k lines of
source), starts its database and finds the page. A warm route edit has a p95
budget of 5 s for `examples/hello` and 10 s for a database example
(`docs/guide/dev-loop-latency.md`). A large app is far past that. A designer
pays the whole cost for a color change.

The tokens, theme, widgets and story gallery all live inside autumn-web. The
gallery at `/_stories` needs a running app. A state that is hard to reach, such
as an empty list or a read-only viewer, is hard to see at all.

A large Autumn app solved this for itself with a crate whose only dependency
is maud. Its markup is pure functions of plain data, and a catalogue shows
every layout from fixtures with no server. Its htmx was inert, because htmx
lives in autumn-web.

## Options

1. **Each app copies the pattern.** Every app writes its own crate, preview
   server and asset trait, and htmx stays inert. Rejected.
2. **A `ui-only` feature on autumn-web.** The proc macros and core still
   build, and Cargo feature unification turns the full set back on in any
   workspace that also builds the app. Rejected.
3. **A faster `/_stories`.** The full app build is the problem. Rejected.
4. **A new crate, `autumn-ui`, that depends on maud only, re-exported by
   autumn-web.** Chosen.

## Decision

1. `crates/autumn-ui` holds what a designer iterates on: design tokens, theme
   and density, the document shell, fixtures and mock routes. Later changes
   move the htmx files, a preview server and the widgets into it.
2. The default build depends on `maud` only. The optional `axum` feature adds
   `axum-core` and `http` for the `Theme` request extractor. Only autumn-web
   turns it on. `tests/boundary.rs` pins the manifest and bans file, network,
   environment and clock access, `tokio`, `diesel`, `autumn_web` and
   `.await` in `src/`.
3. autumn-web depends on it with `default-features = false` and re-exports
   it at the old paths (`ui::tokens`, `ui::theme`), so no app code changes.
   Its `maud` feature turns on `autumn-ui/maud`.
4. Markup names each asset by its served path and asks an `AssetUrls` for
   the URL. autumn-web hashes; a preview serves the bare path.
5. A `Catalogue` holds `Fixture`s (a page, or a fragment the catalogue's shell
   wraps) and `Mock` routes (`{name}` path segments, query and form
   parameters), so htmx requests get answers with no backend.
6. `concat_const!` joins `const` text at compile time, because `concat!`
   takes literals only and the tokens now live in another crate.
7. The crate sits under `crates/`, where the workspace crates are moving.

## Consequences

- A token, theme or layout edit in an app's UI crate rebuilds that crate and
  maud only.
- `autumn_web::ui::tokens::TOKENS_CSS`, `WIDGETS_CSS`, `Theme` and its
  extractor keep their paths and behavior. `ui::tokens::inspect` is public:
  it reads a token and checks WCAG contrast.
- The theme POST route stays in autumn-web: it needs the redirect checks and
  the CSRF layer.
- Next: the htmx files and a std-only preview server that serves the app's
  `static/` tree and each plugin's assets, then `autumn dev --ui`, then
  scaffolding, then the widgets.

## Amendment 1: scripts and the preview server

- `autumn_ui::scripts` holds htmx, its SSE extension, idiomorph, the htmx
  CSRF helper and the live-reload client, with their served paths, and
  `DEFAULT_CSP`. autumn-web serves those bytes and sends that policy from
  there, so the preview and production cannot drift.
- `autumn_ui::preview` (feature `preview`) is a local server with `std` only:
  one thread and one request per connection, no new dependency. It is the
  one part of the crate that reads files, the network and the environment;
  `tests/boundary.rs` exempts `src/preview/` and checks the feature gate.
- It serves `/static/css/autumn-widgets.css` with the tokens only until the
  widget styles move here.

## Amendment 2: `autumn dev --ui`

- A UI crate has a binary that calls `autumn_ui::preview::run(catalogue())`.
  `run` reads its address, the app's `static/` directory, plugin asset
  directories, the policy and the live-reload state from `AUTUMN_UI_*` and
  `AUTUMN_DEV_RELOAD_STATE`. The CLI and the crate share those names through
  `autumn_ui::preview`, so autumn-cli depends on autumn-ui directly.
- `autumn dev --ui` builds and runs only that binary. It is a mode of the
  existing loop, so change routing, Tailwind, live reload and the build-error
  overlay are the same code. `--with-ui` runs the app and the preview side
  by side; a broken UI crate shows its errors even when the app built.
- The preview has no state to drain, so the loop stops it with a kill.
- `dev-loop-bench` has a `ui_markup_edit` row with a p95 of 3 s, under the
  5 s of a warm route edit in `examples/hello`.

## Amendment 3: the catalogue check and the scaffold

- `autumn_ui::check` is pure: it takes a function that returns a file's
  bytes. `check::catalogue` passes the preview's own file lookup, so the check
  and the preview serve the same tree. It needs no browser.
- The class rule reads only the stylesheets a page links, and runs only when
  all of them exist. A rule over a partial set would report classes that are
  styled.
- `autumn new --ui` writes the UI crate as a workspace member and a path
  dependency, so `cargo build` in the app builds both and the app renders the
  same function the preview shows. `autumn generate ui` edits only the
  components module, between two marker lines, so the generator never parses
  Rust.

## Amendment 4: the widget styles

- The widget CSS (`widgets.css` and one file per opt-in family) is in
  `autumn_ui::widgets_css`. autumn-web re-exports `WIDGETS_CSS`,
  `WIDGETS_COMPONENT_CSS` and `WIDGETS_CSS_PATH` from there, so the paths
  apps use do not change.
- Each family's rules join `WIDGETS_CSS` under an autumn-ui feature of the
  same name (`widgets-search`, …). autumn-web's family feature turns it on.
- The preview serves `WIDGETS_CSS_ALL`, the tokens and every family, at
  `/static/css/autumn-widgets.css`. A UI crate's own features do not decide
  which widgets a fixture can show.
- The widget markup moves to `autumn_ui::widgets` in steps (amendment 5).

## Amendment 5: the widget markup

- The widgets move to `autumn_ui::widgets`, one group per PR: charts, data
  views and `SortDir` first; then layout, feedback and the a11y
  primitives; then navigation, search, workflow and social.
- autumn-web re-exports each moved widget at `autumn_web::widgets`, and
  `SortDir` at `autumn_web::pagination`, so app code does not change.
- A widget that takes an autumn-web type (a CSRF token, a changeset, a
  comment) takes plain data in autumn-ui. autumn-web keeps a function with
  the current signature that converts and calls it.
- A family's widgets build only with the autumn-ui feature of the same name,
  as its CSS does.
- autumn-ui keeps no dev-dependencies. A property test of a moved widget is
  an exhaustive loop over small inputs in autumn-ui, or stays in autumn-web
  when it tests the public API.
- The source gates (story coverage, CSS coverage, family features) read the
  widget modules in both crates until the move ends.

## Amendment 6: layout, feedback and links

- The layout and feedback widgets, `ButtonType`, and the link helpers
  (`link_to`, `button_to`, `method_input`) are in autumn-ui.
  `autumn_web::links`, `autumn_web::form::method_input` and
  `autumn_web::a11y::ButtonType` re-export them.
- `button_to`, `button_to_with` and `confirm_action` take the method as
  `impl AsRef<str>`. An `http::Method` still works, so app code does not
  change. autumn-ui does not depend on `http` for markup.
- `autumn_ui::widgets::error_summary` takes the field errors as pairs.
  `autumn_web::widgets::error_summary` keeps its `&Changeset` signature and
  calls it.
- The form helpers that write escaped attributes are shared: autumn-web's
  form builder uses them from `autumn_ui::widgets::support`.

## Amendment 7: navigation, search, workflow and the CSRF values

- `CsrfToken` and `CsrfFormField` are in `autumn_ui::csrf`, with their
  request extractors behind the `axum` feature (as `Theme` is).
  `autumn_web::security` re-exports them, and `CsrfLayer` still sets them.
  So a widget that takes them keeps its signature.
- The navigation, search and workflow widgets are in autumn-ui.
  `MenuEntry::action` takes the method as `impl AsRef<str>`.
- `autumn_ui::widgets::autocomplete_input_with_values` takes the submitted
  values and the field errors. `autumn_web::widgets::autocomplete_input_for`
  keeps its `&Changeset` signature and calls it.
- The social widgets stay in autumn-web for now: `CommentView::from_thread`
  and `CommentThread::from_spec` read autumn-web's comment models.

## Amendment 8: the social widgets

- The social widgets (`reaction_controls`, `comment_thread`, `feed_page`,
  `infinite_feed`) are in autumn-ui, behind its `widgets-social` feature.
  The amendment 7 note that they stay in autumn-web no longer applies.
- `CommentView::from_thread` and `CommentThread::from_spec` read
  autumn-web's `#[commentable]` types, so they cannot be inherent methods
  of an autumn-ui type. autumn-web declares them as the methods of two
  traits, `CommentViewFromThread` and `CommentThreadFromSpec`. The prelude
  exports both, so a call site that uses the prelude does not change.
- The widgets percent-encode a cursor and `return_to` by hand. autumn-ui
  adds no dependency for it.
