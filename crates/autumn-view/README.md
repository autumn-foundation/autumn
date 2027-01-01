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

A `View` says what a screen means: cards, headings, keyed lists, buttons and
forms that run typed actions, and **regions** an action can replace. An action returns an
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

## A form

A `form` runs one action. Each `input` in it adds its text to that action as a
field named after the input, so the app decodes one typed action.

```rust
use autumn_view::headless::Screen;
use autumn_view::{ActionRef, Key, Space, form, input, row, submit};

let mut screen = Screen::new(form(
    Key::new("new-task")?,
    ActionRef::new("task.add")?,
    row(Space::Sm, [
        input(Key::new("title")?, "New task").into(),
        submit("Add task").into(),
    ]),
))?;
screen.fill("New task", "Water the plants");
assert_eq!(screen.click("Add task").get("title"), Some("Water the plants"));
# Ok::<(), Box<dyn std::error::Error>>(())
```

`Input::format` asks for a text area, a password, a number or a date.
`select` and `checkbox` are the other controls. A checked box sends `true`, and
an unchecked one sends no field, so read it with `ActionRef::checked`. A format
is not a check: a client can post any text. `Format::Code` is a text area in a
fixed-width font.

`required(true)` marks an input or a select. Every client stops a submit while
one is empty and moves the focus to it. It is not a check either.

The server validates. It answers with the form again and an error on the
input, and `Effect::Focus` puts the caret back in it. Typed text stays until
an outcome replaces the region around the form.

## After a save

`Effect::navigate_with("/members", "Saved.")` opens another screen and tells
the user something there. A native client shows the message above that screen.
On the web the next page is a new request, so the handler keeps
`ActionOutcome::message` until then, for example in autumn-web's `Flash`.

`link_button("Cancel", "/members", Variant::Secondary)` is a link that looks
like a button. It opens a screen and runs no action.

## An action that takes time

`ActionOutcome::load(resume)` splits a slow action in two. The first half
answers at once with what to show. The client draws it, then posts `resume`,
an ordinary action that does the slow part.

The server keeps nothing between the two. So `resume` is checked like every
other action: a client can post it on its own, or twice. If the slow part
fails, answer with an outcome that says so. htmx does not swap an error reply.

## A question first

`ActionOutcome::confirm("Delete 2 members?", rest)` stops an action until the
user answers. The client asks, and posts `rest` on a yes. A browser asks with
htmx's `hx-confirm`, and the GPUI client draws a dialog. In a test,
`Screen::asks` reads the question, `resume` says yes and `decline` says no.

The question helps the user. A client can post `rest` with no question, so the
handler checks it like every other action.

## Rows to pick, and columns to sort by

```rust
use autumn_view::headless::Screen;
use autumn_view::{
    ActionRef, Column, Key, Order, Space, form, pick_table, picks, stack, submit, table_row, text,
};

let members = pick_table(
    Key::new("members")?,
    picks(Key::new("ids")?, "Select all rows"),
    [Column::new("Name").sort("/members?sort=name&dir=desc", Some(Order::Ascending))],
    [table_row(Key::new("7")?, [text("Ada")]).pick("Select Ada")],
    "No members.",
);
let mut screen = Screen::new(form(
    Key::new("bulk")?,
    ActionRef::new("members.delete")?,
    stack(Space::Sm, [members, submit("Delete").into()]),
))?;
screen.pick("Select Ada", true);
let action = screen.click("Delete");
assert_eq!(action.picked("ids").collect::<Vec<_>>(), ["7"]);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The picked rows are one field of the action, however many there are. On the web
the checkbox that picks every row needs `html::VIEW_JS`. Serve it at
`html::VIEW_JS_PATH` and link it with `defer`.

A sorted header is a link. The app orders the rows, because a client has one
page of many.

## What the proof of concept leaves out

The autumn-web action route (ADR 0060, decision 8), and file uploads and
downloads. `examples/view-tasks`
shows the whole loop on the web, in tests and in a native GPUI window.

## Model-written UI

The `constela` feature lowers an evaluated
[Constela](../../docs/guide/constela.md) document to a `View`, so UI a
language model wrote reaches every renderer above. It is phase 2, steps 2 to
5, of ADR 0060 (amendments 1 to 3, 9, 11 and 12). It turns on `wire` and the
autumn-constela crate, not `html`, and never autumn-web.

```text
 JSON ─parse─▶ Document ─evaluate─▶ EvaluatedUi ─lower─▶ View ─▶ HTML, Screen, JSON
                  │
                  └─check─▶ every lowering fault, at JSON paths
```

- **Hosts.** A document asks for layout with `data-view` markers:
  `stack`, `row`, `card`, `list`, `item`, `empty`, `table`, `stat`,
  `details`, `form` and `input` are built in, with props as `data-view-<prop>` attributes. A table
  and details read ordinary markup (`tr`, `td`, `summary`) inside them. An app adds its own with
  `Lowering::host`; a host draws a bound action with `Host::offer`, which
  keeps the look and label the app's offer fixes. The markers are plain data
  attributes, so the same document is valid upstream and renders through
  `Document::render`.
- **Actions.** A button lowers only through the app's `Allowlist` of
  `Offer`s. The view carries the app's own action, decoded by its
  `Action::from_ref` and written back by `to_ref`. Payloads are flat objects of
  at most 32 scalar fields. `Offer::input` names a field a person types: only a
  form carries that offer, and the document cannot write the field. On the page's route, `Allowlist::decode` accepts
  exactly the actions a lowered page can carry.
- **No web-only markup.** Every other element, and markdown, refuses the
  document (`view.web_only`), so each page a model writes draws on every
  renderer. An app host may not return `View::Raw` either. `check` reports
  each such element at once, for the repair loop.
- **Bounds.** A lowered tree stays inside the wire's depth, node and byte
  limits with room for the app's page around it, so a native client decodes
  whatever the lowering accepts.
- **Errors.** A `LowerError` holds Constela diagnostics and converts into a
  `ConstelaError`, which Autumn answers with `422` and the repair JSON.

`examples/view-tasks` serves a generated task list at `/generated`. The guide
section is "Rendering through autumn-view" in
[`docs/guide/constela.md`](../../docs/guide/constela.md).

## Linting the crate alone

autumn-view depends on autumn-web in no dependency table, dev included
(`tests/boundary.rs`). Its tests build autumn-constela with `markdown`, not
the web stack, so the crate lints on its own:

```text
cargo clippy -p autumn-view --all-targets --all-features -- -D warnings
```
