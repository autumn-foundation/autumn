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
   (Amendment 5 builds this without an id.)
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
   (Amendment 3 moves both suites to `crates/autumn-constela/tests/corpus.rs`
   and `crates/autumn-constela/tests/constela_memory.rs`.)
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

Steps 2 to 5 are built as amendment 1 below describes. It changes where step
2's registry lives. Amendment 2 folds the lowering into autumn-view's
`constela` feature.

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
   desktop through the HTML backend. (Answered in amendment 3.)
2. Must model-written UI render natively or be tested headlessly? If not,
   phase 2 does not happen. (Answered in amendment 9.)
3. How does a native client authenticate an action: the session cookie and
   a CSRF token, as the web does, or a bearer token? (Answered in
   amendment 3.)
4. Is autumn-view opt-in for views with more than one target, or the
   long-term home of every view? (Answered in amendment 3.)
5. Does the web path move to out-of-band swaps now, or keep its `hx-target`
   wiring until a screen needs two regions? (Answered in amendment 3.)

## Amendment 1 (2026-12-20): phase 2, steps 2 to 5

Status stays Proposed. Phase 2 steps 2 to 5 are built as one crate,
`crates/autumn-view-constela` (`publish = false`), with no change to
autumn-web. The guide section is "Rendering through autumn-view" in
`docs/guide/constela.md`, with a table of every divergence from upstream.

### The crate, and how it folds in

It depends on autumn-view's core and on autumn-web with only the `constela`
feature, plus serde, serde_json and thiserror. `tests/lower/boundary.rs` pins
that list, and checks that autumn-web never names autumn-view and that
autumn-view never names this crate. Once the ADR is accepted the crate becomes
autumn-view's `constela = ["dep:autumn-web"]` feature, and its paths change
from `autumn_view_constela::` to `autumn_view::constela::`.

That fold-in is a package cycle if autumn-web ever depends on autumn-view.
So phase 1 step 8, the typed action route, does not go into autumn-web. It
goes into autumn-view (behind a feature) or into a crate of its own. If it
must live in autumn-web, this crate stays separate for good. (Amendment 3
moves the engine into autumn-constela, so the cycle no longer arises; step 8
may live in autumn-web behind an optional feature.)

### Step 2: the registry lives in the lowering

Step 2 asked for host-component resolution behind a registry the app opts
into. It is in the lowering, not in autumn-web:

- autumn-web cannot name `View`, so a registry there could only emit markup
  or a placeholder, and the lowering would need a second registry. Two
  registries drift.
- It would make `Document::parse` depend on the app, against the fixed lists
  `policy.rs` states.
- It would touch evaluation, the ADR 0025 meter, the fuzz target and
  `constela_memory` right after step 1 settled them, and grow a published API.

A document names a host with a plain attribute, `data-view="<name>"`, and
passes props as `data-view-<prop>`. Constela already allows both, and no
script on an Autumn page reads them, so one document is valid upstream (the
attribute is inert), renders through `Document::render`, and lowers. The
marker cannot be spelled `data-autumn-*`: #4057 refuses that prefix. Built in
are `stack`, `row`, `card`, `list`, `item` and `empty`; `region` and `footer`
are reserved. The app registers more with `Lowering::host`, a closure built
per request that gets the lowered children and the element's allowlisted
actions, each with the variant and label its offer fixes
(`Host::offer`, `HostAction::button`). A host view that draws a bound action
on a button without that variant or label refuses the document
(`view.host_offer`), so the app's look for a destructive action holds through
its hosts too. Props are strings and unknown names are caught at lowering, not
at validation; `check` reports literal ones statically, at JSON paths.

### Step 3: the lowering

Headings `h1` to `h3`, text-only paragraphs, same-app links, buttons bound to
offered actions, and plain `div`s (as a transparent stack) lower to their
views; islands lower to their content. Lists and cards come only from host
markers; regions come only from the app. Every other element, and markdown,
lowers whole to `View::Raw`, which the crate builds in one place, from
`Node::to_markup`, so every byte stays behind Constela's escaping guarantee.
Before it does, an iterative scan refuses a binding, a host marker, an id, id
reference or URL fragment (in any URL attribute or markdown link) in the
`view-` namespace autumn-view's HTML renderer writes ids in, markup that would
submit a request (an `action`, a `formaction`, a form that posts, a field
named like the action route's), and any node kind the crate does not know.
`require_portable` refuses `Raw` outright.

A lowered tree holds no `View::Region`: the app wraps it in its own region,
and an action answers by replacing that region. List keys get the app's
prefix (`gen` by default), so a generated list cannot take an app list's key.
A tree nests at most 20 levels, holds at most 9 000 nodes and encodes to at
most 960 KiB, counted as it is written. Each bound sits inside
`wire::Limits::default()` with room for the page the app builds around the
view (a region in a stack, 1 000 nodes, 64 KiB), so a native client decodes
the page and its outcomes. Counting bytes is why the crate turns on
autumn-view's `wire` feature; it adds no crate to its graph. Portals are
refused.

### Step 4: actions through an allowlist

#4057 is not an app-supplied allowlist: it is the fixed
`policy::SCRIPT_DATA_PREFIXES` refusal, and it stays as it is, keeping htmx
attributes out of `Raw`. Step 4 keeps its principle, that a document cannot
choose a request its page makes, with a new mechanism the app supplies at the
lowering: bindings lower only through offers, and `Raw` may not hold a form
that submits. `Raw` may still link to other pages; a request there meets that
route's handler and CSRF check, and `require_portable` removes `Raw`.

An `Allowlist` holds `Offer`s. `Offer::new("toggle", TaskAction::TOGGLE)`
maps a document action to an app action name. A binding lowers only through
an offer: its payload is parsed as a flat JSON object of at most 16 scalar
fields, in at most 8 KiB checked before parsing; an `ActionRef` is built under
the app's name; the app's `Action::from_ref` decodes it; and `to_ref` must
write back the same name and fields. A field the action does not take, or a
non-canonical value, refuses the document. So every action in a lowered tree is
one the app's own code produced. The document still picks field values, so
the handler's authorization stays the trust boundary. On the route,
`Allowlist::decode` answers `403` for an action the page does not offer and
`422` for one that does not decode or is not canonical, so the route accepts
exactly the actions a lowered page can carry.

The app picks a button's look (`Offer::variant`) and may fix its text
(`Offer::label`). A destructive offer must carry the app's label, and a
document cannot ask for the destructive look. A binding the lowering cannot
carry, anywhere, including inside `Raw`, refuses the document with a located
diagnostic; there is no option to strip it. The document's own action steps do
not run on this path.

A `LowerError` converts into `ConstelaError::Invalid`, so Autumn answers it
with `422` and the same repair JSON as a validation fault.

### Step 5

`docs/guide/constela.md` gains "Rendering through autumn-view" and "Where
Autumn diverges from upstream".

### The action path of a screen

Every page used to post to one route, `/_view/action`. A generated page posts
to its own route, so its allowlist decodes its actions and not the app's
whole action set. A native client therefore needs each screen's action path.

The server names it in the `autumn-view-action` response header
(`autumn_view::wire::ACTION_PATH_HEADER`) on a screen it answers as JSON:
`autumn-view-action: /generated/action`. A screen without the header posts
to `autumn_view::DEFAULT_ACTION_PATH`, `/_view/action`, which is also the
HTML renderer's default. The path is per screen: the client reads it with
each screen it opens, and an action goes to the path of the screen it was
pressed on, even if another screen loads while it is in flight. An action's
answer carries no header, because it patches the screen it came from.

A header, not an envelope around the body, because the screen's JSON stays a
bare `View`: a client that predates the header still decodes every screen,
and a fixture file is the tree the server sends. The client treats the value
as untrusted input. It accepts a path on the same origin of at most 256
bytes of visible ASCII that its HTTP client sends unchanged (one leading `/`,
not `//`, no `\`, no fragment), and a screen that names anything else, or
names a path twice, fails to load rather than post to a route the server did
not mean.

The header routes the client; it does not guard the server.
`/_view/action` decodes the app's whole action set, which holds the generated
page's `task.toggle` and `task.clear-done`, so a client that posts a
generated action there (one that predates the header, or one behind a proxy
that drops it) still changes the list and gets the hand-written page's
regions back. Only `/generated/action` enforces an allowlist: it refuses an
action its page does not offer, such as `task.delete`.

### Consequences

- The crate, and `examples/view-tasks/web`, turn on autumn-web's `constela`
  feature in every `cargo build --workspace` and `cargo test --workspace`.
  The constela unit tests, the `constela` module of the `integration_tests`
  binary (with `markdown`, which `examples/wiki` already unifies), the
  `constela_memory` binary and the constela doctests now run in the default
  `test` and `doctest` lanes too. Locally, building autumn-web's library with
  and without the feature took the same time within noise (about 85 s either
  way; the module is 1.6 % of the crate's lines). The `test-features`
  `constela` leg stays: it keeps the generated-UI corpus in a lane of its own
  if the workspace stops unifying the feature.
- The example serves `/generated` and `/generated/action`. Both JSON
  screens name their action path in `autumn-view-action`, so the GPUI client
  opens `/generated` and runs its actions. Its CI smoke run draws
  `fixtures/generated.json` beside `fixtures/screen.json`.
- Not done here: regions supplied by a document, offers that pin field values,
  running a document's steps on the lowered path, and portals as web-only
  markup for the app to place.

## Amendment 2 (2026-12-21): the lowering folds into autumn-view

Status stays Proposed. Amendment 1 said the lowering would become an
autumn-view feature once the ADR is accepted. The maintainers folded it in
now, before acceptance. The crate was never published, so no user changes a
dependency; amendment 1 above still describes the code as it was when it was
written.

- `crates/autumn-view-constela` is gone. Its code is
  `crates/autumn-view/src/constela/`, behind
  `constela = ["wire", "dep:autumn-web", "dep:thiserror"]`. Amendment 1 wrote
  `["dep:autumn-web"]`; the lowering also counts the view's wire encoding and
  builds its errors with thiserror, so the feature turns on `wire` and
  thiserror too. It never needs `html`. autumn-web stays
  `default-features = false, features = ["constela"]`.
- Paths change from `autumn_view_constela::` to `autumn_view::constela::`.
  The items and their behaviour are the same.
- The request-path panic gate moves from the crate root to
  `src/constela/mod.rs` and covers every submodule. autumn-view as a whole
  denies `clippy::unwrap_used` outside tests.
- autumn-web still never names autumn-view, so the feature is not a package
  cycle. Phase 1 step 8 stays out of autumn-web for the same reason as
  before. (Amendment 3 removes that reason.)
- autumn-view gains its first dev-dependencies, for the moved tests: proptest,
  and autumn-web with `constela` and `markdown`. They build only for
  autumn-view's own tests, never for a crate that depends on it and never
  into the GPUI client's lockfile, which is unchanged. They do make every
  `cargo test -p autumn-view` build autumn-web: from an empty target
  directory it took 70 s and 263 units, against 4 s for the std-only core
  before; with autumn-web built, a rerun after an edit to autumn-view takes
  about 1 s, as before. The workspace's `cargo test --workspace` builds
  autumn-web anyway, so CI pays nothing more. autumn-web built with only
  `constela` and `markdown` is not warning-clean, so `cargo test -p
  autumn-view` prints autumn-web's warnings, and `cargo clippy -p autumn-view
  --all-targets -- -D warnings` fails inside autumn-web, with or without
  features, though it passed for the core before. The workspace clippy turns
  on autumn-web's default features and is clean. To lint the crate alone, add
  `--features autumn-web/default` (with `constela` or `--all-features`), or
  lint the core with `--lib`. A `-p autumn-view` lane in CI would need the
  same, so there is none. (Amendment 3 removes the autumn-web dev-dependency;
  these build and lint facts no longer hold.)
- `tests/boundary.rs` holds both boundary suites. It pins the dependency and
  dev-dependency lists, the feature, autumn-web never naming autumn-view,
  `View::Raw` being built in one place, the panic gate, no manifest naming
  the old package, and a workspace member turning the feature on. The last
  rule matters because the workspace clippy compiles the module's panic gate
  only while some member enables the feature (`examples/view-tasks/web` does).

## Amendment 3 (2026-12-21): the Constela engine is its own crate

Status stays Proposed. Amendment 2 left autumn-view's `constela` feature
depending on autumn-web, the framework, for one module of it. The graph had
no cycle, but it was upside down: a low-level crate depended on the
framework, so the framework could never use it, and phase 1 step 8 could not
go in autumn-web. The maintainers' rule is that every dependency in the
workspace forms a DAG, dev-dependencies included.

### The layering

- The Constela engine moves from `crates/autumn-web/src/constela/` to a new
  published crate, `crates/autumn-constela`. The module tree, every item and
  its behaviour are unchanged. autumn-web's `constela` feature turns it on
  and re-exports it as `autumn_web::constela`, so every app, guide and
  example keeps its paths. `ConstelaError` still answers `422` through
  autumn-web's `AutumnError`.
- The user-content Markdown sanitizer, which both autumn-web's `markdown`
  feature and Constela's `markdown` node kind use, moves the same way into
  `crates/autumn-rich-text`, re-exported at `autumn_web::markdown`. There is
  still one sanitizer. autumn-constela's own `markdown` feature turns the
  node kind on, and autumn-web's `markdown` feature forwards to it.
- autumn-view's `constela` feature depends on autumn-constela. autumn-view
  names autumn-web in no dependency table, normal, dev or build.
- The graph is now `autumn-rich-text` ← `autumn-constela` ← `autumn-web`,
  with `autumn-constela` ← `autumn-view` beside it. autumn-constela names
  neither autumn-web nor autumn-view.

### The rule, and the gates that hold it

- autumn-view and autumn-constela never depend on autumn-web, in any
  dependency table. autumn-constela never depends on autumn-view.
- autumn-web may depend on autumn-view only as an optional `[dependencies]`
  entry behind a non-default feature, never in a dev or build table, and its
  `default` features never reach it. It does not depend on autumn-view today.
- `crates/autumn-view/tests/boundary.rs`, `crates/autumn-constela/tests/boundary.rs`
  and `crates/autumn-rich-text/tests/boundary.rs` hold each crate's edges.
- `crates/autumn-cli/tests/integration/dependency_dag.rs` reads every
  workspace member's manifest and fails on any cycle through normal, dev,
  build or target dependencies.

### Decisions on the open questions

- autumn-view is opt-in, always, even if this ADR is accepted. autumn-web is
  web-first and never requires autumn-view; it may depend on it only behind
  an optional, non-default feature. None is added here. (Question 4.)
- The native client is an exploration. The GPUI client stays an example
  outside the workspace, with no product commitment. (Question 1.)
- A native client authenticates an action with a bearer token. The web keeps
  the session cookie and the CSRF layer. (Question 3.)
- The web path keeps its `hx-target` wiring until a screen needs two
  regions. (Question 5.)
- Question 2 stays open. (Answered in amendment 9.)

### Phase 1 step 8

The typed action route can now live in autumn-web, behind an optional,
non-default feature that depends on autumn-view. It answers htmx fragments or
serialized region trees by `Accept`, and authenticates a native client with
a bearer token. This records where step 8 would live; whether it is built
is not decided here.

### Consequences

- A cold `cargo test -p autumn-view --no-run` builds 104 packages in about
  15 s (17 s with `constela`) on a 4-core machine, against 263 packages and
  75 s when autumn-view's dev-dependency was autumn-web, measured the same
  way. `cargo clippy -p autumn-view --all-targets --all-features -- -D
  warnings` passes on its own; it no longer needs `autumn-web/default`.
- The workspace's `cargo test --workspace` unifies autumn-constela's
  `markdown` feature on. The `test-features` `constela` leg runs
  autumn-constela's suites alone, with `markdown` off and on, then
  autumn-web's side.
- autumn-web's `markdown` feature no longer names `ammonia`; it reaches it
  through autumn-rich-text. The two new crates publish before autumn-web.

## Amendment 4 (2026-12-27): the tokens are canonical in Rust

Status stays Proposed. Decision 10 is built. `tokens.css` was canonical when
this ADR was written; the table is now.

- The table is `autumn_ui::tokens::table`. Each scale is an enum (`Color`,
  `Space`, `FontSize`, `Radius`, …) with the CSS name and a typed value for
  each token. The macro that declares an enum also builds its `ALL`, so
  `table::css` cannot leave out a token of a scale.
- `table::css` writes `tokens.css`. The bytes did not change, so no
  stylesheet, URL hash or page changed. The file has no "generated" header
  for the same reason: the text ships to browsers.
- `crates/autumn-ui/tests/tokens_css.rs` fails when the two differ, and
  writes the file with `UPDATE_GOLDEN=1`. There is no build script.
- The contrast tests still read the CSS. They check what a browser gets.
- The GPUI client reads the table as constants. It parses no CSS, so its
  fallback colors and its "tokens missing" notice are gone.
- autumn-view's core does not name the table. It is std only, and a native
  client builds it without autumn-ui. `Space::rem` repeats the five lengths it
  offers, and a test holds each one to the generated `tokens.css`.
- autumn-view has no `Color` type. No node takes a color: `Tone` and
  `Variant` name a role, and each renderer picks the token. Decision 1 listed
  `Color`; it waits for a screen that needs it.
- `Level::rem`, the heading size a native renderer uses, is not a token.
  `tokens.css` has no size for 1.75 rem or 1.375 rem, and adding one would
  change the stylesheet. The screen port decides it.

## Amendment 5 (2026-12-27): text input and effect resume

Status stays Proposed. Two parts of decisions 1 and 5 that the proof of
concept left out are built.

### Text input

- `View::Form { key, action, child }` holds inputs and one or more submits. A
  submit, or Enter in an input, runs the form's action with the text of each
  input added as a field. The action stays one typed value, and the app
  decodes it as it decodes a button's.
- `View::Input { name, label, value, error }` is one line of text. Each input
  has a label, and an error is tied to it on the web with `aria-describedby`.
  Passwords, selects and text areas wait for a screen that needs them.
- `View::Submit { label, variant, disabled }` sends the form around it.
- `View::check` refuses a form in a form, an input or a submit outside a form,
  a region inside a form, a form with no submit, and two inputs with one name.
  So no renderer has to decide what those mean.
- An input has no `required` flag. The server is the one place that validates,
  and it answers with an error on the input.
- Typed text belongs to the client until an outcome replaces the region around
  the form. An action elsewhere on the screen does not lose it.
- `Effect::Focus { form, input }` puts the caret in an input. The input must be
  in a region that the outcome replaces. On the web this is `autofocus`, so no
  script is needed.
- An action body may be 256 KiB, not 16 KiB. The largest action a form can
  send, percent-encoded, did not fit.

### Effect resume

Decision 5 said that the client sends the id of the pending effect and its
result. This builds less: **a pending effect carries the action that
continues it.**

```rust
pub enum Pending {
    /// Show what was replaced, then run `resume`.
    Load { resume: ActionRef },
}
```

- An action that needs time answers at once with what to show ("Importing…")
  and `Pending::Load`. The client draws that, then posts `resume` to the same
  action route.
- The server holds no suspended action. There is no id to look up, expire or
  bind to a session, and a restart between the two requests loses nothing.
- `resume` is an ordinary action, so the handler decodes and authorizes it
  again. A client can post it without the first half, or twice. The handler
  must allow for both, as for every action.
- A load has no result: that it completed is the result. An effect that has
  one, such as a confirm or a file, would add it to `resume` as a field, as a
  form adds its text. That is not built.
- An outcome with a pending effect replaces at least one region, so the user
  sees that something is under way. It cannot also navigate, because that
  would drop the continuation.
- On the web, the last replaced region holds a hidden element with
  `hx-trigger="load"`. htmx swaps no error reply, so a load that fails must
  answer with an outcome that says so. A native client keeps the error on
  screen and fetches the screen again.

### Consequences

- The GPUI client needs its own text field, because GPUI has none. It is
  more code than the rest of its drawing. Its editing rules are a pure type with
  unit tests.
- `examples/view-tasks` adds a task from a form and imports tasks through a
  load, on the web, in headless tests and in the GPUI window.
- What is left of phase 1 is the vertical slice: two widgets with identical
  HTML, and one real screen. Step 8 is still not built.

## Amendment 6 (2026-12-27): the first two widgets

Status stays Proposed. Step 3 of the slice asks for two existing widgets
through `View` with identical HTML.

- `View::Stat` is `stat_card`, and `View::Table` is `data_table`. For each, a
  test draws the same data by hand and through a `View`, and compares the
  bytes. Both match.
- Text in a table cell is bare text, as a hand-written cell is, not a
  paragraph.
- `View::check` refuses a table with no columns, a blank header, a repeated
  row key, or a row whose cells do not match the columns.
- autumn-ui has no rules for a bare table, so `VIEW_CSS` adds plain ones under
  `autumn-view-table`.
- A table has no sort links and no caption. They wait for a screen that needs
  them.

## Amendment 7 (2026-12-27): one real screen

Status stays Proposed. Steps 4 and 5 of the slice port one real screen. The
port is the admin panel's Jobs page (`jobs_page` in autumn-admin-plugin), in
`examples/view-tasks/web/src/jobs.rs`, served at `/jobs`. It reads the same
`JobAdminSnapshot` through the same `JobAdminBackend`. It is a copy: the admin
panel still serves its own page.

### What works

- One tree draws in the browser, in the headless tests and in the GPUI
  window, from the same jobs.
- Retry, Discard and Cancel replace a notice, the counters and the lists the
  job moved between. The original reloads the page.
- The page has no `Raw` node. The view code is 256 lines. The maud it copies
  is 313.
- The GPUI client sizes table columns from their text, because GPUI has no
  table layout.

### What the port loses

| The original | The port |
|---|---|
| Counters refresh every 2 seconds | They change only after an action. No node asks for a refresh. |
| A long error opens in place | It is cut at 80 characters. There is no disclosure node. |
| Bold job names, and a warning color on a blocked job | Plain and muted text. `Tone` has two values. |
| The total at the right of a card's header | The total is in the card's text. |
| Numbered page links | Previous and Next. |

Two limits come from the design, not from a missing node:

- A button's label is its accessible name. Five rows each have a "Retry", and
  a screen reader cannot tell them apart. The original has the same fault.
  The headless screen refuses to click an ambiguous label.
- A row key must be a valid `Key`. A job id is the backend's own text, so rows
  are keyed by position.

### The stop rules

- **Edit loop under 3 s p95:** a markup edit in a crate that depends on the
  core only took 0.24 s at the median and 0.26 s at most, over 12 edits. That
  is a build and a render of the fixture page, on 4 cores. It is not the
  `ui_markup_edit` row, which measures `autumn dev --ui` with a maud crate.
  The Jobs page is over the limit: 3.3 to 3.7 s over 5 edits, for the build
  alone. It is in the server's crate, because it reads autumn-web's job types.
  A screen meets the limit only when it takes plain view models in a crate of
  its own, as ADR 0054 asks of maud.
- **`Raw` for much of the area:** none.
- **Harder to write than maud:** a judgement for a person who writes both. It
  is open.

## Amendment 8 (2026-12-28): the gaps of the Jobs page

Status stays Proposed. Amendment 7 lists what the port loses. This one fills
that list, in the core and in every renderer, before a decision on step 8.

| The gap | What fills it |
|---|---|
| Counters refresh every 2 seconds | `refresh(seconds, action)`: the client posts the action again and again |
| A long error opens in place | `details(key, summary, child)`: autumn-ui's `collapsible`, byte for byte |
| Bold names and a warning color | `Tone::Strong` and `Tone::Warning` |
| The total at the right of a card's header | `card().note(text)` |
| Numbered page links | links in the port; no new node |
| Five buttons named "Retry" | `button().about(text)`: the accessible name is "Retry: send_mail job-5" |

### Refresh

- It is an action like any other, so the app decodes and authorizes it the
  same way. No person asks for each run, so it must only read.
- It waits 1 to 3600 seconds. `View::check` refuses other values, so a server
  cannot make a client post without a pause.
- One run at a time: a slow answer skips runs, it does not stack them.
- A form cannot hold one. htmx would send the form's inputs with it.
- An outcome replaces regions only, so the focus, open details and typed text
  elsewhere stay. Put a refreshed region around the part that changes.
- `Effect::Focus` works here as after a click, on every renderer. It takes the
  caret from a person who did nothing, so an app seldom wants it.
- The native client drops an answer that a click overtook. A page does not: it
  can show the older figures until the next run.
- A failed run leaves the screen as it is. The native client says so in its
  status bar. The page says nothing, as the original.

### Details

- The client alone knows whether they are open. New content starts closed.
- They hold no input. Closed, they would hide its error, and `Effect::Focus`
  could name an input nobody sees.
- The headless screen reads what they hold, open or not: a user can open them.

### What is still different

- The wait for a concurrency slot has a line of its own. A run of text has one
  tone.
- A summary in GPUI has a `+` or `−`, not a chevron.
- Page links have no accessible name beyond their number.
- A row key is still the row's position, for the reason amendment 7 gives.

## Amendment 9 (2026-12-28): model-written UI draws natively, always

Status stays Proposed. This answers open question 2: yes. Each page a model
writes must draw on every renderer, native ones too.

- The lowering refuses markup that has no view (`view.web_only`). Before, it
  became `View::Raw`, which only the web draws, and `require_portable` was the
  opt-in to refuse it. That method is gone, and no setting replaces it. This
  changes amendment 1, steps 3 and 4.
- An app host may not return `View::Raw` either. The page is one promise, and
  a host is part of the page.
- `check` reports each element with no view, and markdown, at its JSON path. A
  generator then repairs them all in one round.
- The scan of refused markup stays. It names the sharper fault, such as a
  binding on a `span`.

The cost: a model has fewer elements. It has no table, markdown, external link
or `strong` inside a paragraph. An app adds what its pages need as a host built
from views, for example a table from `table`. (Amendment 11 builds in tables,
figures and details.)

A page an app writes by hand is not bound by this. It may hold `View::Raw`, and
the native client shows an error panel in its place.

## Amendment 10 (2026-12-28): the action route stays in the example

Status stays Proposed. Phase 1 step 8 is not built now. The typed action route
stays in `examples/view-tasks/web`, and autumn-web gains no dependency on
autumn-view. Amendment 3 still says where the route goes if a real app needs
it. With this, phase 1 has no step left to build.

## Amendment 11 (2026-12-28): tables, figures and details in model-written UI

Status stays Proposed. Amendment 9 left a model with fewer elements than the
core has views. This adds the ones that only show data.

- Three built-in hosts: `table`, `stat` and `details`. A card takes a `note`,
  and a button takes an `about`. An app can no longer register those three
  names.
- A table host reads `thead`, `tbody`, `tr`, `th` and `td`, and a details host
  reads `summary`. The other hosts name each part with a marker. A table has
  tags for its parts, a model writes them anyway, and the same document then
  draws a table through `Document::render`.
- A part that a view cannot hold (`tfoot`, `caption`, `colspan`, a header in a
  body row) refuses the document where it is. Nothing is dropped without a
  word.
- `check` does not report a table part outside a table. A component may hold a
  row, and `check` reads each component alone. `lower` reports it.
- **A fault fixed:** a table is four JSON levels on the wire, where every
  other view is at most three. `MAX_VIEW_DEPTH` was set for three. An app host
  that nested tables could lower to a page a native client then refused. A
  table now counts as two levels.

A model still has no form. Text a person types is not in the document, so the
allowlist must first say which fields an offer takes from inputs. (Amendment 12
builds it.)

## Amendment 12 (2026-12-28): forms in model-written UI

Status stays Proposed. A document can now ask a person for text. Each action in
a lowered tree is one the app's own decoder accepted (amendment 1, step 4). A
form's action is not complete until somebody types, so that rule needs more.

- **The app names the typed fields.** `Offer::input(name, sample)` says that a
  person types the field. The lowering puts the sample in the field, runs the
  same decode and write-back check as for a button, and takes the field out
  again. So a fixed field is still checked, and a sample never leaves the
  server.
- **The document cannot write such a field.** Not in the payload, and not on a
  button or an app host: only a form carries the offer. An action that says
  "a person typed this" is not one a model filled in. A client can still post
  any text, so the handler authorizes it as before.
- **A form holds exactly the inputs its offer names.** A page cannot ask for a
  field the app did not offer.
- The route no longer asks that typed text is written the way the app writes
  it. A person may type a space that the app trims. The other fields keep that
  rule.
- `form` and `input` are built-in hosts. The submit is a plain `button` with no
  binding. The offer's variant and label hold for it.
- The document writes each input's label. A label can mislead about what a
  field is for. The text goes to the offered action and nowhere else.

With this, a document can use every view of the core but three. `Region` is
the app's. `Refresh` runs an action that no person asked for, so it stays with
the app too. `Raw` is only for the web.

## Amendment 13 (2026-12-30): a second real screen

Status stays Proposed. The port is the admin panel's create and edit form
(`model_form_page` in autumn-admin-plugin), in
`examples/view-tasks/web/src/record_form.rs`, served at `/members/new` and
`/members/{id}/edit`. It draws the same `AdminField` list, so it can show any
admin model. It is a copy: the admin panel still serves its own form.

### New controls

The core had one control, a line of text. The form needs more:

- `Input` has a `Format`: a line, an area, a password, a whole or decimal
  number, a date, or a date and time. It says what the text is, and each
  renderer picks a control. The value is always text.
- `Select` holds its options. Its value must be one of them.
- `Checkbox` sends `true` when it is checked and no field when it is not, as a
  browser does. `ActionRef::checked` reads it.
- `Input` also has a `hint`.

A format is not a check. A client can post any text, so the handler reads and
refuses it, as before.

A password goes one way. The builder drops a value the app gives it, so a
stored secret does not reach a client. No renderer shows typed text, and the
headless outline hides it.

An action now carries up to 32 fields, and its values up to 256 KiB together.
A text area holds 16 384 characters. A form that could send more than an
action carries is refused when it is drawn, not when a person sends it.

### What works

- One tree draws in the browser, in the headless tests and in the GPUI window.
  In both windows a record was created, refused with reasons, corrected and
  saved.
- The page has no `Raw` node. A password or an encrypted value is never in it.
- A refused form keeps what the person typed, gives each field its own reason,
  and puts the focus in the first one. The original shows one message at the
  top.
- The GPUI client scrolls to the control that Tab reaches.

### What the port loses

| The original | The port |
|---|---|
| The browser stops an empty required field | The server answers with the reason. A `View` has no `required`. |
| A red `*` for a required field | A plain `*` in the label. |
| JSON in a fixed-width font | The font of every other text. |
| Cancel looks like a button | It is a link. A button always runs an action. |
| A long text has no limit | An area holds 16 384 characters. |
| "Leave blank to keep current" inside the password box | A hint above it. |
| A date picker | The same on the web. The GPUI client asks for `YYYY-MM-DD`. |
| A flash message after a save | None. The list shows the change. |

Two limits come from the design:

- An action holds about five text areas. A model with more long texts does not
  fit in one form.
- An input's name is a `Key`, which has no `_`, because an element id joins two
  keys with it. A column does, so the port writes `joined_on` as `joined-on`.

A model-written document still has only the one-line input (amendment 12).

## Amendment 14 (2026-12-31): the gaps of the record form

Status stays Proposed. Amendment 13 lists what the port of the admin form
loses. This one fills four of those gaps, on the web, on the headless screen
and in the GPUI client. They change public types, so they come before the
crate is published.

### Required controls

`Input` and `Select` have `required`. `View::missing` names the first required
control of a form that holds nothing. A client asks it before a submit. While
there is one, the client sends nothing, says so at that control and moves the
focus there.

- The rule is a browser's, so all clients agree: a space is text, and a select
  holds nothing while its first option is chosen and has an empty value.
- HTML writes `required`, and the browser does the rest. The GPUI client says
  "Fill in this field." or "Choose an option." above the control.
- A headless `click` fails the test, as a press would run nothing.
  `Control::missing` says what is empty.
- It helps the user and protects nothing. The server still checks each field.
- A checkbox has no `required`. In a browser that means "must be checked", and
  no screen needs it yet.

GPUI has no attribute for a required control. The client says "Required." in
the description of the control.

### Code

`Format::Code` is an area in the font of `--font-mono`. It holds as much text
as an area and sends the same.

### A link that looks like a button

`View::Link` has an optional `variant`, and `link_button` sets it. It stays a
link in the markup and for a screen reader, and it runs no action. autumn-ui's
`.autumn-button` is now `border-box`, because an `<a>` with those classes was
2 px higher than a button beside it.

### A message for the next screen

`Effect::Navigate` has an optional `message`. A message goes only with a
navigate: an outcome that stays on the screen replaces a region to say
something.

A native client reads it from the outcome and shows it above the screen it
opens. If that screen does not load, the error line has the message too. On the
web the next page is a new request, and only the app has a session to keep the
message in. So `autumn-view` writes no header for it. The handler takes
`ActionOutcome::message` and gives it to autumn-web's `Flash`, and the next
page shows it. This needs no script.

### What the port still loses

- A long text has a limit of 16 384 characters.
- "Leave blank to keep current" is above the password box, not in it.
- The GPUI client has no date picker. It asks for `YYYY-MM-DD`.
- A form holds about five text areas.

## Amendment 15 (2027-01-01): a third real screen, the record list

Status stays Proposed. `examples/view-tasks` now has the admin panel's list of
records (`model_list_page`) as a `View`, at `/members`. It searches, filters,
sorts and pages, and it runs an action on the records a user picks. It reads
the same `AdminField`, `AdminAction` and `ListResult` as the original. Three
things had no node. They are built on the web, on the headless screen and in
the GPUI client.

### A question before the rest of an action

`Pending::Confirm { question, resume }` is a second step an action can stop at
(amendment 5). The client shows the replaced regions, asks the question, and
posts `resume` on a yes. On a no it does nothing.

- The app writes the question, so it names the action and the number of
  records. It asks only when there is something to ask: with no row picked,
  the answer is a note and no question.
- Nothing waits on the server. `resume` is an ordinary action, and the handler
  checks it again. The question protects a user from a slip. It does not
  protect the app from a client, which can post `resume` at once.
- On the web it is `hx-confirm` on the element that `Pending::Load` uses, so it
  needs no script. The browser draws the dialog. The GPUI client draws its
  own. The focus starts on Cancel and stays in the dialog, and Escape says no.
- That element now has `hx-history="false"`. htmx keeps a copy of a page a user
  leaves, and a copy with the element would ask again on Back.
- A test reads `Screen::asks`, then says yes with `resume` or no with
  `decline`.

The other design was a `confirm` text on a button. It cannot say how many rows
are picked, and here the chosen option decides if there is a question.

### Rows a user picks

`pick_table` is a table in a form whose rows have a checkbox. The form sends the
keys of the picked rows as **one** field, with a space between two, and
`ActionRef::picked` reads them. A key has no space. One field per row would
reach the limit of 32 fields, and a field name cannot repeat.

- HTML sends one `p.<field>` per checked box, and `action_from_form` joins
  them. So a browser and a native client send the same action.
- A row without `.pick(…)` has no checkbox, such as a record with no id.
- The header has a checkbox that picks every row. HTML has none, so
  `html::VIEW_JS` is the first script of this crate: 22 lines, and only for
  this. Without it a user picks each row.

### Columns a user sorts by

A `Column` has an optional `sort`: the path its header opens, and the order the
rows have now. The app makes the path and orders the rows, because a client has
one page of many. HTML writes `aria-sort`. GPUI has no attribute for it, so the
client says the order in the name of the link.

### What needed nothing new

- **Search.** A form posts `list.find`, and the answer navigates to the URL of
  that search. The form's own fields carry the sort and the filters. So the URL
  holds the whole state on the web and in the GPUI client.
- **Pages** are links, as on the Jobs page.

### What the port loses

| The original | The port |
|---|---|
| A search runs while the user types | It runs on Enter or on the button. |
| "Download CSV" and "Import CSV" | Left out. A link opens a screen, and a native client has no way to save a file. |
| Buttons in the title line of the card | A line above the card. The title line holds text. |
| The page's own dialog | The browser's dialog on the web. |
| "View" in each row | Left out, because the record page is not ported. |
| Small buttons in each row | A link. A button has one size. |

Ten "Edit" links have the same accessible name, as in the original. A button
has `about` for that (amendment 8), and a link does not.

The port also found a fault in autumn-admin-plugin: `AdminAction` has a public
field of the type `ActionStyle`, which the crate did not export. So no app
could declare a bulk action of its own. It is exported now.
