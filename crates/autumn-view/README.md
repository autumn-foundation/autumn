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

The core uses std only (`tests/boundary.rs`).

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

[`autumn-view-constela`](../autumn-view-constela/README.md) lowers a Constela
document to a `View` (ADR 0060 phase 2), so generated UI reaches the same
renderers.
