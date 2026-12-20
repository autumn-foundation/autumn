# ADR 0060: autumn-view, a Semantic UI Tree with HTML, Headless and Native Renderers

- Status: Proposed
- Date: 2026-12-18
- Deciders: Autumn maintainers
- Tags: ui, rendering, htmx, gpui, testing, constela, design-tokens

## Context

An Autumn view is a maud function. It returns `Markup`, and the markup
carries the interaction: `hx-get`, `hx-target`, `hx-swap`, `hx-swap-oob`.
That is the right model for the web. It makes HTML the only output.

Three needs do not fit it.

1. **Native desktop.** Tauri wraps the HTML in a webview. That works, but it
   is a web page in a window. A native toolkit such as GPUI (Zed's GPU UI
   library, flexbox layout) draws text and handles input without a DOM.
   Translating HTML into GPUI means writing a browser.
2. **Tests without a browser.** A test that asks "can a read-only viewer
   delete this project?" today parses HTML or starts Chromium. The question is
   about which actions the screen offers, not about markup.
3. **One description for several targets.** The same view model, design
   tokens and fixtures should drive every target.

What exists:

- **autumn-ui** (ADR 0054) builds with maud only by default. An optional
  `axum` feature adds axum-core and http for the `Theme` extractor. It holds
  the tokens, the widgets, fixtures, htmx mock routes and a catalogue check
  that needs no browser (`autumn_ui::check`). Its widgets take
  `maud::Markup` as their slots, owned or borrowed. `tests/boundary.rs` pins
  its dependencies to exactly maud, axum-core and http.
- **Tokens.** `tokens.css` is canonical. It holds CSS custom properties. The
  color tokens are `light-dark()` pairs, the space scale follows
  `data-density`, and a fallback block covers browsers without
  `light-dark()`. Rust reads the CSS back (`tokens::inspect`) to check
  contrast.
- **Typed choices already exist.** `autumn_ui::theme` has `Theme` (`System`,
  `Light`, `Dark`) and `Density` (`Compact`, `Comfortable`, `Spacious`), each
  with its `data-*` value. Widgets have variant enums: `ButtonVariant`,
  `AlertVariant`, `BadgeVariant`.
- **Constela** (`autumn_web::constela`, feature `constela`) parses, validates
  and renders a JSON UI language for UI a model writes. It looks like the
  representation this ADR needs. It is not, and the reasons shape the
  decision.

### What Constela has, and what it does not

Constela has the interaction contract this ADR needs:

- `Document::dispatch` runs an action's pure steps (`set`, `update`,
  `setPath`, `if`) on the server, against state the app stores.
- Browser-side steps (`fetch`, `navigate`, `focus`, …) are returned as
  `Effect`s, not performed. The app decides.
- Dispatch stops at the first effect. `Dispatched::suspended_at` holds the
  JSON path of that step. It stops because a later step may read the
  effect's result, and running on would commit `null` to state.
- A `Document` exists only after validation, so holding one proves the
  checks ran.
- A fault is a `{ path, code, message }` diagnostic. Validation returns
  every fault it finds, up to 256, so a caller can repair them in one round.
  A syntax, limit or render error carries one diagnostic.

Constela cannot be the semantic tree:

- **Its vocabulary is HTML.** The general view node is
  `element { tag, props }`, checked against `policy::ALLOWED_TAGS`. Style is
  a CSS class string: `Expr::Style` selects a named preset and its variants,
  in the CVA style, and evaluates to classes. Those variants are class
  names, not design tokens. It has no card and no spacing token. A GPUI
  renderer for it would interpret `div` and class strings: a browser.
- **It renders straight to strings.** `render.rs` writes escaped HTML as it
  walks: one string for the body and one for each portal. Expansion of `if`,
  `each` and `component` is interleaved with the writes. No tree exists for a
  second renderer. The renderer, the evaluator's entry points and the budget
  are private to the crate; `constela::eval` is public but exposes only
  `RouteValues` and the coercion helpers.
- **Its actions are untyped.** Action names are strings, state is a
  `serde_json::Map`, expressions follow JavaScript coercion. An app action
  such as `Action::OpenProject(id)` wants a Rust type.
- **It follows an outside language.** Upstream
  (`github.com/yuuichieguchi/constela`) is web-only and has one maintainer.
  Autumn already implements a server-only subset. Intent-level nodes would
  fork it.
- **It lacks parts the protocol needs.** It has no regions that an action
  can replace. Portals name a host-page destination and islands wrap content
  with an id, but dispatch returns only state changes and effects. The guide
  re-renders the whole document into one fixed target (`#panel`,
  `outerHTML`). It cannot resume an
  action after an effect completes, so it does not cover asynchronous loading.
  It leaves authentication and CSRF to the app.

So Autumn already has the interaction model. It does not have the view
vocabulary.

## Options

1. **Constela is the semantic tree.** Add host components and regions to
   Constela, write GPUI and headless renderers for its documents, and give
   Rust views a builder that emits it. Rejected: the shared part would be
   control flow, JavaScript-semantics expressions and string actions. The new
   vocabulary is the part that matters, and the reused parts work against
   typed actions.
2. **A new semantic tree, and Constela lowers into it.** Constela stays the
   input format for model-written UI and compiles into the new tree, so that
   UI reaches every renderer. Deferred to phase 2: lowering needs a
   restructure of `render.rs` (a tree first, HTML from the tree), and
   generic `element` content never reaches a native renderer anyway.
3. **A new semantic tree whose action protocol follows Constela's contract.**
   Constela stays as it is. Chosen.
4. **Keep maud and add a headless HTML query layer.** It gives tests without a
   browser. It gives no native target. Rejected as the whole answer; the
   catalogue check stays as it is.

## Decision

### Phase 1

```mermaid
flowchart TD
    VM[View models] --> V["autumn-view core<br/>View, Region, Action, tokens"]
    V --> H["html feature<br/>→ autumn-ui widgets → maud"]
    V --> T["headless renderer<br/>(core, std only)"]
    V --> W["wire feature<br/>serde, bounded decode"]
    H --> Web[Browser, PWA, Tauri]
    T --> Tests[Tests]
    W --> R["autumn-web action route"]
    R -->|htmx out-of-band fragments| Web
    R -->|serialized region trees| G["GPUI client<br/>(outside the workspace)"]
```

1. **A new crate, `crates/autumn-view`,** in `members`. Its core uses std
   only. It holds:
   - `View`: about a dozen primitives to start (`Region`, `Stack`, `Row`,
     `Card`, `Heading`, `Text`, `Button`, `Link`, `Input`, `List`,
     `EmptyState`, `Raw`).
   - Tokens as Rust types. `Space` and `Color` are new, named after the
     custom properties in `tokens.css`. `Theme`, `Density` and the widget
     variant enums are autumn-ui's, re-exported under the `html` feature and
     mirrored in the core, so one choice has one name everywhere.
   - `Action`, a trait an app's own enum implements. On the wire an action is
     a name and a payload.
   - A boundary test in the style of autumn-ui's: no tokio, no autumn-web, no
     file, network or clock access in the core.
2. **The `html` feature** renders a `View` with autumn-ui's widgets: `Card`
   calls `autumn_ui::widgets::card`, whose `CardConfig` already has a title,
   a header action and a footer. The dependency is autumn-view → autumn-ui.
   autumn-ui does not depend on autumn-view, and its boundary test does not
   change.
3. **`Raw` holds markup for the web only.** A view that contains `Raw` renders
   on the web and in the headless renderer (as an opaque node). A native
   renderer refuses it with an error that names the node. A fixture can be
   marked portable, and a portable fixture that contains `Raw` fails its
   check.
4. **Regions replace `hx-target` and `hx-swap`.** A `Region` has a stable key.
   An action returns:

   ```rust
   pub struct ActionOutcome {
       /// The regions to replace, each with its new tree.
       pub replaced: Vec<(RegionKey, View)>,
       /// What the server declined to do, in the order reached.
       pub effects: Vec<Effect>,
       /// The effect execution stopped at, if any.
       pub pending: Option<PendingEffect>,
   }
   ```

   On the web, the first replaced region is the htmx target and the rest are
   `hx-swap-oob`. A native client replaces the state behind each key.
5. **Effects follow Constela's contract.** They are reported, never performed
   by the server. Execution stops at the first one. The set starts as
   `Navigate { url, replace }`, `Focus { key }` (a region or element key, not
   a DOM ref) and `Load { … }`. Unlike Constela, the protocol has a resume
   entry point: the client sends the pending effect's id and its result, and
   the action continues. That covers asynchronous loading.
6. **The `wire` feature** adds serde derives and a decoder for posted actions
   and received trees. The decoder bounds bytes, depth and node count, in the
   manner of `constela::Limits`. Constela's `dispatch` takes an
   already-decoded map. It bounds what it copies from that map, but not the
   map itself. So the decoder is new code.
7. **The headless renderer is in the core.** `assert_visible`,
   `assert_absent` and `actions()` read the rendered tree. `actions()` lists
   the actions bound on nodes that rendered, not every action the app
   declares. `assert_effect` and `assert_regions_replaced` read an
   `ActionOutcome`. Fixtures gain a variant that returns a `View`.
8. **autumn-web gets one action route,** behind a feature. It decodes the
   typed action, runs it, and answers with htmx fragments or serialized
   region trees, chosen by `Accept`. The web path keeps the session cookie
   and the CSRF layer. How a native client authenticates is decided before
   this step ships (open question 3).
9. **The GPUI client is outside the workspace.** `crates_layout.rs` fails on
   a crate under `crates/` that is not a member, and every member builds in
   `cargo build --workspace`. The client goes in a root directory listed in
   `exclude` (as `examples/island-flock` is) or in its own repository. It
   depends on `autumn-view` with `wire` only. GPUI never joins feature
   unification.
10. **Tokens become canonical in Rust,** as a separate first PR. A table in
    autumn-ui generates `tokens.css`. The generated file stays committed, so a
    designer still reads CSS, and a test fails when it drifts. The GPUI client
    maps the same table to its theme.

### Phase 2, only if model-written UI must leave the web

1. Restructure Constela's renderer into an evaluated tree, then serialize
   HTML from the tree. The output stays byte-identical in
   `crates/autumn-web/tests/integration/constela.rs`. The fuzz target and
   `crates/autumn-web/tests/constela_memory.rs` keep passing (ADR 0025,
   constela retention accounting); they check for panics and peak memory,
   not output. Step 1 keeps the tree under its own meter,
   `max_nodes × STRUCT_PER_NODE + 4 × max_output_bytes`, which no document
   inside the node and markup limits can reach (ADR 0025, amendment).
2. Add host-component resolution behind an explicit registry the app opts
   into.
3. Lower Constela to autumn-view. A generic `element` subtree becomes a `Raw`
   node, so it stays web-only.
4. A Constela document reaches a typed action only through an allowlist the
   app supplies at the lowering. Generated UI must not name an action the
   app did not offer. #4057 drew the same line for htmx: Constela refuses
   `data-hx-*` and other attributes a page script acts on, so a document
   cannot make htmx send a request of its choosing.
5. Document the divergence from upstream in `docs/guide/constela.md`.

## How to prove it

Phase 1 ends with one vertical slice:

1. The token PR.
2. autumn-view with its primitives, the `html` backend and the headless
   renderer.
3. Two existing widgets expressed through `View`, with HTML identical to the
   current widget output.
4. One real screen of a large Autumn app, ported, rendered from the same
   fixture data in the browser, in the headless renderer and in a GPUI
   spike.
5. One stateful interaction with two regions, working over htmx and in the
   GPUI client.

Stop, or narrow the scope, if any of these holds:

- `dev-loop-bench`'s `ui_markup_edit` row goes over its 3 s p95.
- The ported screen needs `Raw` for much of its area.
- A web-only developer finds a `View` harder to write than the maud it
  replaces.

## Consequences

- An app writes a view once and gets HTML, a headless test surface and,
  later, a native client.
- maud stays the web escape hatch. No existing app has to migrate.
  autumn-ui's widgets stay the HTML implementation.
- Constela does not change in phase 1. Its dispatch contract is prior art,
  not shared code: its evaluator and step interpreter are built for untrusted
  JSON, and the new protocol carries typed actions.
- The primitive set will pull toward what every target can draw. It starts
  small and grows only with a screen that needs a primitive.
- GPUI is pre-1.0 and moves with Zed. The client pins it and lives outside
  the workspace, so a GPUI break never fails CI for the framework.
- On the web, accessibility comes from semantic HTML. The `widgets-browser`
  job runs axe over the framework's widget stories and packs, when widget
  code changes and once a week; it does not check an app's own screens. A
  native renderer needs its own story. Check GPUI's screen-reader support
  before phase 1's GPUI step.

## Open questions

1. Is the native client a product commitment or an exploration? As an
   exploration, phase 1 stops after the headless renderer, and Tauri covers
   desktop through the HTML backend.
2. Must model-written UI render natively or be tested headlessly? If not,
   phase 2 does not happen.
3. How does a native client authenticate an action: the session cookie and
   a CSRF token, as the web does, or a bearer token?
4. Is autumn-view opt-in for views with more than one target, or the
   long-term home of every view?
5. Does the web path move to out-of-band swaps now, or keep its `hx-target`
   wiring until a screen needs two regions?
