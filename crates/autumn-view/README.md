# autumn-view

**Experimental.** A proof of concept for
[ADR 0060](../../docs/adr/0060-autumn-view-semantic-ui.md). The API will change,
and the crate is not published.

One semantic UI tree, with a renderer per target:

| Target | Where | Feature |
|---|---|---|
| Tests, with no browser or window | `autumn_view::headless` | none |
| HTML and htmx, through autumn-ui's widgets | `autumn_view::html` | `html` |
| JSON for a native client | `autumn_view::wire` | `wire` |

A `View` says what a screen means: cards, headings, keyed lists, buttons that run
typed actions, and **regions** an action can replace. An action returns an
`ActionOutcome`: the regions it changed and the `Effect`s it asks the client for.
The web applies the regions as htmx out-of-band swaps. A native client replaces
the subtree under each key. A test applies them to a `headless::Screen`.

The core uses std only (`tests/boundary.rs`). The `constela` feature lowers
model-written UI to a `View`; see [Model-written UI](#model-written-ui).

## A test with no browser

```rust
use autumn_view::headless::Screen;
use autumn_view::{ActionRef, Space, button, stack, text};

let screen = Screen::new(stack(Space::Md, [
    text("My project"),
    button("Open project", ActionRef::new("open")?).into(),
]))?;
screen.assert_visible("My project");
screen.assert_absent("Delete project");
assert_eq!(screen.click("Open project").name(), "open");
# Ok::<(), Box<dyn std::error::Error>>(())
```

## What the proof of concept leaves out

Text input, an effect a client completes and resumes (ADR 0060, decision 5),
the canonical Rust tokens (decision 10) and the autumn-web action route
(decision 8). `examples/view-tasks` shows the whole loop on the web, in tests
and in a native GPUI window.

## Model-written UI

The `constela` feature lowers an evaluated
[Constela](../../docs/guide/constela.md) document to a `View`, so UI a
language model wrote reaches every renderer above. It is phase 2, steps 2 to
5, of ADR 0060 (amendments 1 and 2). It turns on `wire` and autumn-web's
`constela` module, not `html`.

```text
 JSON ─parse─▶ Document ─evaluate─▶ EvaluatedUi ─lower─▶ View ─▶ HTML, Screen, JSON
                  │
                  └─check─▶ every lowering fault, at JSON paths
```

- **Hosts.** A document asks for layout with `data-view` markers:
  `stack`, `row`, `card`, `list`, `item` and `empty` are built in, with props
  as `data-view-<prop>` attributes. An app adds its own with
  `Lowering::host`; a host draws a bound action with `Host::offer`, which
  keeps the look and label the app's offer fixes. The markers are plain data
  attributes, so the same document is valid upstream and renders through
  `Document::render`.
- **Actions.** A button lowers only through the app's `Allowlist` of
  `Offer`s. The view carries the app's own action, decoded by its
  `Action::from_ref` and written back by `to_ref`. Payloads are flat objects of
  at most 16 scalar fields. On the page's route, `Allowlist::decode` accepts
  exactly the actions a lowered page can carry.
- **Raw.** Every other element lowers whole to `View::Raw`, holding
  Constela's own escaped markup. A binding, a host marker, a form that would
  submit a request, or an id or URL fragment in the `view-` namespace inside
  it refuses the document. `require_portable` refuses `Raw` altogether.
- **Bounds.** A lowered tree stays inside the wire's depth, node and byte
  limits with room for the app's page around it, so a native client decodes
  whatever the lowering accepts.
- **Errors.** A `LowerError` holds Constela diagnostics and converts into a
  `ConstelaError`, which Autumn answers with `422` and the repair JSON.

`examples/view-tasks` serves a generated task list at `/generated`. The guide
section is "Rendering through autumn-view" in
[`docs/guide/constela.md`](../../docs/guide/constela.md).

## Linting the crate alone

The tests build autumn-web, with only `constela` and `markdown`, and that build
is not warning-clean. `cargo clippy -p autumn-view --all-targets -- -D warnings`
therefore fails inside autumn-web, not here. The workspace clippy turns on
autumn-web's default features and passes. To lint this crate on its own:

```text
cargo clippy -p autumn-view --lib -- -D warnings
cargo clippy -p autumn-view --all-targets --all-features --features autumn-web/default -- -D warnings
```
