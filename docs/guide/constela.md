# Generated UI (Constela)

You want a page a model wrote. Not a chat bubble containing a description of a
page — the actual interface: a filter panel shaped like the data it filters, a
dashboard laid out for the question someone just asked, a form with the fields
this particular record needs.

The obvious way to get one is to ask for HTML. That is remote code execution
with extra steps, and every mitigation for it costs the thing you wanted:
sanitize the output and the interactivity goes; sandbox an iframe and the page
is no longer part of your app.

[Constela](https://github.com/yuuichieguchi/constela) takes the other route. The
model does not emit code. It emits a **description**, in a constrained JSON
language with no escape hatch — no expression form that calls a function, no
attribute that holds script, no way to spell `eval`. What a document can express
is exactly what Autumn can check, and Autumn checks all of it before anything
renders.

```bash
cargo add autumn-web --features constela
```

The engine is its own published crate, `autumn-constela`, and autumn-web
re-exports it as `autumn_web::constela`, so an app names only autumn-web. A
crate that needs Constela without the web stack (a native client, a headless
tool) depends on `autumn-constela` directly.

## The shortest possible example

```rust
use autumn_web::constela::{Document, Limits, RenderContext};
use autumn_web::prelude::*;

#[get("/generated")]
async fn generated() -> AutumnResult<Markup> {
    // In a real app this string came back from a model.
    let source = r#"{
      "version": "1.0",
      "state": { "greeting": { "type": "string", "initial": "Hello, Autumn!" } },
      "actions": [],
      "view": {
        "kind": "element", "tag": "p",
        "props": { "class": { "expr": "lit", "value": "greeting" } },
        "children": [{ "kind": "text", "value": { "expr": "state", "name": "greeting" } }]
      }
    }"#;

    let document = Document::parse(source, &Limits::default())?;
    let ctx = RenderContext {
        state: document.initial_state(),
        ..RenderContext::default()
    };
    Ok(document.render(&ctx)?.body)
}
```

`?` on a Constela error produces a **422**, not a 500: a document that does not
describe a renderable UI is malformed input, the same class of fault a
`#[validate(...)]` rejection is.

## The pipeline

```text
 JSON  ──parse──▶  Program  ──validate──▶  Document  ──evaluate──▶  EvaluatedUi  ──write──▶  Markup
        limits              references,               policy,                   escaping
        depth               allowlists,               id prefixing,
        size                shapes                    render limits
```

`Document::parse` runs the first two stages. Both of its constructors — `parse`
and `from_program`, for a `Program` you already have — go through validation,
and there is no third, so holding a `Document` is a proof that the checks ran. A
function taking one never has to ask whether the names in it resolve or whether
its tags are allowed.

`Document::render` runs the last two. `Document::evaluate` stops after the
first: it returns the evaluated tree (`constela::tree`), with every loop,
branch and component expanded and every check made, and the same diagnostics a
render gives. An element in it holds its final tag and attribute values and
its event bindings, structured: event, action name and payload JSON.
`EvaluatedUi::to_rendered` writes the tree, byte for byte as `render` does.
Read the tree to render a document somewhere other than a browser.

## The safety guarantee

A Constela document is as trustworthy as the request body in
[the rich-text path](rich-text.md): the author is an attacker until proven
otherwise. Four **independent** controls are applied, all of them:

1. **Tags are allowlisted.** A curated set of structural, text, media and form
   elements. Every script-bearing, style-bearing and document-structure element
   — `script`, `style`, `iframe`, `object`, `embed`, `base`, `link`, `meta`,
   `svg`, `math`, `template`, `noscript`, `html`, `head`, `body`, `title` — is
   rejected at validation time and never reaches the renderer.
2. **Attributes are allowlisted.** Presentation, form, table and
   `aria-*`/`data-*` attributes. Every `on*` handler attribute is rejected
   first and explicitly, so it cannot be readmitted by a later rule. `style` is
   not on the list, and neither is anything under `data-constela-*` — that
   prefix is the renderer's own, and a document has a first-class way (an event
   binding, a `ref`, an `island` node) to say everything it carries. A
   `data-*` name that a script on the page acts on is rejected too:
   `data-hx-*` (htmx reads it as `hx-*`, including in content it swaps in),
   `data-sse-*`, `data-ws-*`, `data-autumn-*` and `data-webmcp-*`. Otherwise
   a document swapped into your htmx page could send a request of its choosing
   as the viewer, with the CSRF header, without a click.
3. **URL schemes are allowlisted.** Relative URLs plus `http`, `https`,
   `mailto` and `tel`, checked after stripping the ASCII whitespace and control
   characters a browser ignores when it resolves a scheme — so
   `java&#9;script:alert(1)` is rejected along with the plain spelling.
   Literal URLs are checked during validation, and **every computed URL is
   checked again at render time**, where its value is finally known.
4. **Text is escaped, never interpolated.** Every byte of document-derived
   output goes through the serializer's escape function, which escapes
   `&`, `<`, `>`, `"` and `'` in text and attribute values alike; attribute
   values are always written inside double quotes. Tag and attribute *names*
   are only ever written after passing the allowlists above, so they are
   fixed strings from a fixed set. There is no
   other path from a document to the page: the one node that yields markup
   rather than text, `markdown`, is rendered through
   autumn-rich-text's `render_user_content_html_bounded` (re-exported as
   `autumn_web::markdown::render_user_content_html_bounded`) — the same
   allowlist sanitizer the user-submitted rich-text path uses.

The lists are fixed, with no per-app configuration, for the same reason
`RICH_TEXT_ALLOWED_TAGS` has none: a guarantee that varies per call site is a
guarantee nobody can state. They live in `autumn_web::constela::policy`, and
the adversarial corpus that locks them down is
`crates/autumn-constela/tests/corpus.rs`.

### A panic is a vulnerability here, so it is a build failure

Not every attack on a page that renders generated input is an injection. An
index one past the end, or an add that overflows, is a 500 that anyone who can
influence the document can trigger at will. Every module in this path is
therefore enrolled in the [request-path panic gate](../../CONTRIBUTING.md):
`unwrap`, `expect`, `panic!`, indexing, string slicing and unchecked arithmetic
are all `deny`-level in production code, so a panic reachable from a document is
caught by `cargo clippy`, not by an incident.

### Element ids are prefixed, not banned

The rich-text path bans `id` outright, because a user-chosen id can shadow
`document.getElementById("login")` in the host page's own scripts — DOM
clobbering. A generated *interface* needs ids: `<label for>` and
`aria-labelledby` are how a form is accessible at all.

So Autumn prefixes them instead. Every id a document writes, and every attribute
that references one (`for`, `form`, `list`, `headers`, `aria-labelledby`,
`aria-describedby`, `aria-controls`, …), is rewritten with
`RenderContext::id_prefix` — `c-` by default:

```json
{ "kind": "element", "tag": "label", "props": { "for": { "expr": "lit", "value": "email" } } }
```

renders as `<label for="c-email">`. A same-document fragment link is rewritten
to match, so `href="#section"` becomes `href="#c-section"` and still reaches the
element the document called `id="section"` — prefixing one half and not the
other would break in-fragment navigation and let `#section` resolve against the
host page instead. A cross-document fragment (`/other#section`) is left alone;
it points at ids this render did not write.

Association inside the fragment keeps working; collision with the host page
becomes impossible.

An id must be unique in one render. If two elements get the same id, the
render fails with `constela.duplicate`. This occurs when you use a component
with a literal `id` two times. Validation also rejects an element with a
literal `id` in a loop body. Give each use its own id: pass a different param
value to each use, or set `"index": "i"` on the `each` and build the id with
`concat`. The renderer does not rename ids. A renamed id changes when the
document changes. Then the host page cannot find `#c-email`.

An id must be one token, so a value with whitespace fails with
`constela.eval`. `true` and `""` name no element, so the attribute is
omitted, as for `false` and `null`.

If a page embeds more
than one document, give each its own prefix:

```rust
let ctx = RenderContext {
    state: document.initial_state(),
    id_prefix: format!("panel-{panel_id}-"),
    ..RenderContext::default()
};
```

`target="_blank"` links also get `rel="noopener noreferrer"` added
automatically, whether or not the document remembered to ask for it.

## Diagnostics are a repair prompt

Validation collects **every** violation, not the first one, and each carries a
path into the JSON that was submitted plus a stable machine-readable code. A
generator that gets that list back converges in one round instead of six:

```rust
match Document::parse(&source, &Limits::default()) {
    Ok(document) => render(&document),
    Err(err) => {
        // A JSON array of { path, code, message } — hand it straight back.
        let repair_prompt = err.to_json();
        regenerate_with(&source, &repair_prompt).await?
    }
}
```

A typical report:

```json
[
  { "path": "view.children[0]",
    "code": "constela.tag_not_allowed",
    "message": "tag \"iframe\" is not on the allowlist; see `constela::policy::ALLOWED_TAGS`" },
  { "path": "view.children[1].props.href",
    "code": "constela.url_scheme",
    "message": "URL \"javascript:x\" uses a scheme that is not allowed; write a relative URL or one of: http, https, mailto, tel" },
  { "path": "view.children[2].value",
    "code": "constela.unknown_ref",
    "message": "no state field named \"nope\" is declared" }
]
```

The codes are part of the public surface (`autumn_web::constela::codes`) and
change with the same care as a function signature.

## Making it interactive

**Autumn ships no Constela client runtime, and generates no JavaScript.** What
it does instead fits the framework it is in — the interaction loop runs on the
server, over htmx.

An event binding renders as data attributes describing what the document asked
for:

```json
{ "kind": "element", "tag": "button",
  "props": { "onClick": { "event": "click", "action": "increment" } } }
```

```html
<button data-constela-on-click="increment"></button>
```

`Document::dispatch` runs an action's **pure** state steps — `set`, `update`,
`setPath`, `if` — on the server:

```rust
let mut state = session_state(&session);
let outcome = document.dispatch("increment", &mut state, &Map::new())?;
```

Put the two together and you have a working UI with no client-side interpreter
at all: post the action name, dispatch it, re-render, swap the fragment.

The renderer puts no `hx-*` attributes on the document's own elements — those
elements belong to the document, not to your app. Your app owns the wrapper, and
one delegated listener turns any `data-constela-on-click` into a post. That
listener is the only client-side code involved, and you write it once:

```js
// static/js/constela-bridge.js — served from your own origin. No eval, CSP-safe.
document.addEventListener("click", (event) => {
  const el = event.target.closest("[data-constela-on-click]");
  if (!el) return;
  const values = { action: el.dataset.constelaOnClick };
  if (el.dataset.constelaPayloadClick) values.payload = el.dataset.constelaPayloadClick;
  htmx.ajax("POST", "/panel/action", { target: "#panel", swap: "outerHTML", values });
});
```

```rust
use autumn_web::constela::{Document, Limits, RenderContext};
use autumn_web::prelude::*;
use serde_json::{Map, Value};

/// The htmx target. Re-rendered on every interaction.
fn panel(document: &Document, state: &Map<String, Value>) -> AutumnResult<Markup> {
    let ctx = RenderContext {
        state: state.clone(),
        ..RenderContext::default()
    };
    let body = document.render(&ctx)?.body;
    Ok(html! { div id="panel" { (body) } })
}

#[post("/panel/action")]
async fn act(session: Session, Form(form): Form<ActionForm>) -> AutumnResult<Markup> {
    let document = load_document(&session)?;
    let mut state = session_state(&session);

    // `dispatch` refuses an action the document does not declare, so the
    // action name arriving from the browser needs no allowlist of its own.
    document.dispatch(&form.action, &mut state, &form.payload())?;

    save_state(&session, &state);
    panel(&document, &state)
}
```

State lives wherever your app wants it — a session, a row, a cache entry. It is
a plain `serde_json::Map`, and a document never gets to touch anything else.

### Effects are reported, not performed

The browser-side steps — `fetch`, `storage`, `navigate`, `delay`, `interval`,
`focus` — are **not** executed by `dispatch`. They come back on
`Dispatched::effects` with their operands already evaluated, and the app decides
what, if anything, to do with them.

`fetch` is the clear reason why. Running a model-authored URL from inside your
app would give a prompt injection your app's own network position: SSRF by
construction, reaching whatever your app can reach. The app is the only party
that knows which hosts a generated document should be allowed to talk to, so the
app makes that call:

```rust
for effect in outcome.effects {
    match effect {
        Effect::Fetch { url, .. } if my_allowlist.permits(&url) => proxy(&url).await?,
        Effect::Navigate { url, .. } => return Ok(Redirect::to(&url).into_response()),
        other => autumn_web::reexports::tracing::debug!(?other, "declined effect from a generated document"),
    }
}
```

When an effectful step is reached, **execution stops** — neither its nested
`onSuccess`/`onError` branches nor any later step in the action is run, and
`Dispatched::suspended_at` names where it stopped.

That is a correctness requirement, not caution. An effect can bind a `result`
that later steps read; the server did not perform the effect, so it has no value
to bind, and running on would evaluate those reads as `null` and commit the
answer to state:

```json
{ "do": "fetch", "url": {"expr": "lit", "value": "/api"}, "result": "res" },
{ "do": "set", "target": "data", "value": {"expr": "var", "name": "res"} }
```

Continuing past the `fetch` would write `null` over whatever `data` held. So
dispatch stops, hands back the effects it reached, and leaves the rest of the
action to whoever performs them.

## Rendering through autumn-view

**Experimental** (ADR 0060, amendments 1 to 3, 9, 11 and 12). `Document::render` writes
HTML. An app that draws the same screen in a native client, or tests it
without a browser, renders through [autumn-view](../adr/0060-autumn-view-semantic-ui.md)
instead: the `constela` feature of the unpublished autumn-view crate lowers
an `EvaluatedUi` to an `autumn_view::View`, which renders as HTML through
autumn-ui, as a headless test `Screen`, and as JSON for a native client.
The feature turns on `wire` and the autumn-constela crate, never autumn-web
and not the `html` renderer. An app that renders the view as HTML turns `html` on too,
as `examples/view-tasks/web` does (`features = ["html", "wire", "constela"]`).

```text
 JSON ─parse─▶ Document ─evaluate─▶ EvaluatedUi ─lower─▶ View ─▶ HTML, Screen, JSON
                  │
                  └─check─▶ every lowering fault, at JSON paths
```

```rust
use autumn_view::{Key, Variant, region};
use autumn_view::constela::{Allowlist, Lowering, Offer};
use autumn_web::constela::{ConstelaError, RenderContext};

// Once, at startup: what a generated page may ask the app to do.
let actions = Allowlist::new()
    .offer(Offer::new("toggle", TaskAction::TOGGLE)?)?
    .offer(Offer::new("clearDone", TaskAction::CLEAR_DONE)?.variant(Variant::Secondary))?;

// Per request.
let ui = document.evaluate(&RenderContext { state, ..RenderContext::default() })?;
let view = Lowering::new(&actions)
    .host("task-summary", |_| Ok(summary(&tasks)))?
    .lower(&ui)
    .map_err(ConstelaError::from)?; // a 422 with the repair JSON
let page = region(Key::new("generated")?, view);
```

`examples/view-tasks` serves this page at `/generated`, with its action route
at `/generated/action`.

### What lowers to what

| Evaluated node | When | Becomes |
|---|---|---|
| text | blank, between blocks | dropped |
| text | otherwise | `Text` |
| element with `data-view` | a built-in or registered host | that host's view |
| `thead`, `tbody`, `tr`, `th`, `td`, `summary` | in place in a `table` or `details` host | a part of that view |
| `h1`, `h2`, `h3` | text only, plain | `Heading` |
| `p` | text only, plain | `Text`, toned by `data-view-tone` (`default`, `muted`, `strong`, `warning`) |
| `a` | text only, `href` a path on this app, plain | `Link` |
| `h1` to `h3`, `p`, `a` | as above, but the text is blank | dropped |
| `button` | in a `form` host, no binding, text only, plain | that form's `Submit` |
| `button` | one click binding, text only, plain | `Button`, through the allowlist |
| `div` | plain | its children: one as itself, several in a `Stack` |
| island | | its children, in place |
| markdown, any other element | | refused (`view.web_only`) |

*Plain* means no event binding, no `ref`, and no attribute but `class` and
`data-view-*` (a button may also carry `type` and `disabled`, a link `href`).
Anything else, such as an `aria-label` or an `id`, keeps its meaning only as
HTML, so the document is refused. So is a `section`, a table with no
`data-view`, a form control with no `data-view` and `h4` to `h6`. A page a model writes always draws on every renderer, and no
setting turns that off. For something the table lacks, register a host that
builds it from views.

Text is *blank* when it is empty or holds only whitespace and zero-width
characters. A blank value in the data, such as a note with no text, removes
its paragraph, heading or link from the lowered view. It does not refuse the
page. A button is different: a button with no text is refused, because its
text is its accessible name.

The fault names what to repair first. Inside markup that is refused, these
come before `view.web_only`:

- an event binding (`view.binding_unlowered`) or a `data-view` marker
  (`view.inside_raw`);
- an id, an id reference, or a URL fragment in the `view-` namespace
  autumn-view writes its own ids in (`view.id_namespace`). The fragment is
  checked in every URL attribute and every markdown link, after `/path`,
  `?query` or on its own, as written and percent-decoded;
- markup that would submit a request (`view.form_submit`): an `action` or
  `formaction`, a form whose method is not `get` or `dialog`, or a field named
  `_action` or `f.*` like the action route's. A search form that only
  navigates is `view.web_only`.

### Host components

A document asks for layout with a `data-view` attribute. Props are
`data-view-<prop>` attributes, so they are strings. Constela allows these
attributes and no script on an Autumn page reads them, so the document stays
valid upstream (where the markers are inert) and renders through
`Document::render` as plain elements.

| `data-view` | Props | Children | Becomes |
|---|---|---|---|
| `stack`, `row` | `gap`: `none` `xs` `sm` `md` `lg` `xl` (default `md`) | any | `Stack`, `Row` |
| `card` | `title`, `note` (optional; `note` is a short remark such as a count) | the body | `Card` |
| `list` | `key` (required) | only `item` hosts | `List` keyed `<prefix>-<key>` |
| `item` | `key` (required, unique in its list) | any | one list `Item` |
| `empty` | `title`, `body` (required) | none | `Empty` |
| `table` | `key`, `empty` (required; `empty` shows when there are no rows) | table markup, see below | `Table` keyed `<prefix>-<key>` |
| `stat` | `label`, `value` (required; `value` may be blank) | none | `Stat` |
| `details` | `key` (required) | a `summary`, then any | `Details` keyed `<prefix>-<key>` |
| `form` | `key` (required) | any, with one `input` for each field its offer takes and a submit button | `Form` keyed `<prefix>-<key>` |
| `input` | `name`, `label` (required), `value`, `error` | none | one line of text, in a `form` only |

A `table` and a `details` read the ordinary markup inside them, so the document
also draws them through `Document::render`:

```html
<table data-view="table" data-view-key="jobs" data-view-empty="No jobs.">
  <thead><tr><th>Name</th><th>State</th></tr></thead>
  <tbody>
    <tr data-view-key="mail"><td>send_mail</td><td data-view-tone="warning">late</td></tr>
  </tbody>
</table>

<details data-view="details" data-view-key="more">
  <summary>What this means</summary>
  <p>…</p>
</details>
```

- A table has one `thead` with one row of `th`, then rows. A `th` holds text,
  which names the column, so it cannot be blank.
- Each body row has a `data-view-key`, unique in the table, and one `td` for
  each column. A cell holds text, toned by `data-view-tone`, or any views, such
  as a button. A blank cell stays.
- A `summary` comes first and holds only text.
- These parts take no attribute but `class` and `data-view-*` (a `th` may have
  `scope`). `tfoot`, `caption`, `colspan` and a `th` in a body row are refused
  (`view.host_prop`), with the rule in the message.

`region` and `footer` are reserved. Any other name must be registered by the
app with `Lowering::host`: a closure that receives a `Host` (the name, its
props, its children already lowered, and its own bindings already resolved
through the allowlist) and returns a `View`. The closure is built per request,
so it can borrow request data. Props are document text, which
the renderers escape. A host that returns a `View::Raw` refuses the document.

To draw a bound action as a button, take it with `Host::offer("click")` and
call `HostAction::button(label)`: the button gets the offer's variant and label
where the offer fixes them, and `label` and `Primary` where it does not. A host
view that carries a bound action on a button without the variant or label its
offer fixes refuses the document with `view.host_offer`, so a host cannot draw
a destructive offer as a primary button labelled by the document. The same
holds for the submit button a host draws inside a form host.

A list key gets the lowering's prefix (`gen` by default, `Lowering::key_prefix`
to change it), so a generated list cannot take the key of a list the app
renders on the same page. The lowered view holds no region: the app wraps it in
its own, and an action answers by replacing that region whole.

### Actions go through an allowlist

A document's action names are its own. A button lowers only when the app
offers its action:

- `Offer::new("toggle", TaskAction::TOGGLE)` maps the document action `toggle`
  to the app action `task.toggle`. The view's `ActionRef` carries the **app's**
  name; the document's name never reaches it.
- The payload must be a JSON object of at most 16 fields whose values are
  strings, numbers or booleans, in at most 8 KiB. A number is written as JSON
  writes it.
- The fields are decoded by the app's own `Action::from_ref`, and the result is
  written back with `to_ref`. A field the action does not take, or a value it
  reads differently (`"03"` for `3`), refuses the document.
- `Offer::variant` and `Offer::label` let the app, not the document, choose the
  look and the text. A destructive offer must have the app's label, and a
  document cannot ask for the destructive look itself. Without a variant, the
  document picks primary, secondary or ghost with `data-view-variant`.
- A form needs an offer that says what a person types: see below.
- `data-view-about` says what a button acts on, when ten rows each have a
  "Retry". It is document text, and it is not drawn. It comes after the label
  in the accessible name ("Retry: send_mail"), also when the app fixed the
  label.

#### Text a person types

`Offer::input("title", "Water the plants")` says that a person types the field
`title`. The offer then lowers only on a form:

```html
<form data-view="form" data-view-key="new-task">   <!-- onSubmit: add -->
  <input data-view="input" data-view-name="title" data-view-label="New task">
  <button type="submit">Add task</button>
</form>
```

- The form binds `submit`, and nothing else. It holds exactly one `input` for
  each field the offer names. An `input` for any other field refuses the
  document, so a page cannot ask a person for something the app did not offer.
- The document cannot write a typed field, in the payload or on a button.
  It still writes the other fields, and it writes each input's label.
- The second argument is a sample. The lowering decodes the form's action
  before anybody types, and puts the sample in the field for that. It is never
  shown or sent.
- `Allowlist::decode` lets the app write typed text back another way, such as
  trimmed. Decode it into a `String`. A value that does not decode is a `422`,
  and htmx shows no error reply.
- To refuse a value, answer with the page again: put the text and the reason
  in the state, which the document reads into `data-view-value` and
  `data-view-error`. `Effect::Focus` takes the form's prefixed key.

The document still chooses the other field values, such as which task a button toggles.
Any client can post those to the action route, so the handler's own
authorization stays the trust boundary. On the route, decode with
`Allowlist::decode`: an action the page does not offer is `403`; one that does
not decode, or is not written the way the app writes it (`01` for `1`, a field
the action does not take), is `422`. The route then accepts exactly the
actions a lowered page can carry.

That bounds what the page's bindings and its own action route can do. It
says nothing of other routes: a page may still link to any page of the app.
Following a link is a `GET`, which meets that page's own handler.

A binding anywhere it cannot lower refuses the document with
`view.binding_unlowered`: on an element other than a button or an app host, an
event other than a click, or a second binding on one button. It is never stripped. A document's own action steps do not run on this
path: the offered app action runs instead, through the app's handler.

### Diagnostics

A `LowerError` holds Constela diagnostics, with codes in the `view.*`
namespace (`autumn_view::constela::codes`). `lower` reports the first fault, at
a tree path such as `ui.body[0].children[2]`. `check(&document, &lowering)`
reads the parsed document, every branch of every `if` and the body of every
`each`, and reports at JSON paths such as
`view.children[1].props.onClick.action` the faults of six rules: an action
not offered; a binding on an element that can never carry one (neither a
button with a click, nor a form host with a submit, nor an app host; an offer
with inputs needs the form host); a literal `data-view` naming no host; a
literal attribute that would submit a request; an element whose tag has no view, or
markdown; a portal. Call it once per
generated document and send the list back to the model, as with validation.
It does not replace `lower`, which sees the values expressions compute and the
shape of the tree around each element: a `div` inside a paragraph passes
`check` and is refused by `lower`, since a paragraph holds only text. So does a
`tr` or a `summary` outside its host.

`ConstelaError::from(err)` turns a `LowerError` into a `ConstelaError`, which
Autumn answers with `422` and the repair JSON.

### Bounds

An `Ok` passes `View::check`, nests at most `MAX_VIEW_DEPTH` (20) levels (a
table counts as two),
holds at most `MAX_VIEW_NODES` (9 000) nodes, and encodes to at most
`MAX_VIEW_BYTES` (960 KiB) of JSON, counted as it is written. Each bound sits
inside `autumn_view::wire::Limits::default()` with room for the page around
the view: 1 000 nodes, 64 KiB, and a region inside a stack. So a native
client decodes the app's page and its action outcomes whatever the document
was. Portals are refused: a lowered view has no place to put them.

## Limits

Two independent sets, because they bound different things.

`Limits` bounds the **document**, and applies before and around parsing:

| Field | Default | Why |
| --- | --- | --- |
| `max_bytes` | 512 KiB | Rejected before the JSON parser runs at all. |
| `max_depth` | 64 | Checked on the `Value` tree, *before* the typed deserialization that recurses once per level — so a document engineered to overflow the stack is rejected before it can. |
| `max_nodes` | 20 000 | Bounds the walk itself. |

`RenderLimits` bounds the **expansion** of that document against runtime state.
A 2 KB document that loops over a 100 000-element list is small and expensive:

| Field | Default |
| --- | --- |
| `max_depth` | 128 |
| `max_nodes` | 50 000 |
| `max_each_items` | 5 000 |
| `max_output_bytes` | 4 MiB |

`max_output_bytes` is not implied by the node or iteration counts, which is why
it is its own budget: a *single* text node can emit as much as
`RenderContext::state` holds, and the app owns that. A 5 000-iteration `each`
over a large string is a few dozen nodes, inside every other bound, and
gigabytes of markup. Counting nodes does not see that; counting bytes does. The
budget spans the body **and** every portal together, and it also caps what a
single expression may *build* — `concat`, `array`, `obj` and string `+` assemble
a finished value inside the evaluator before any of it reaches the output
buffer, so bounding only the output would leave the allocation unbounded.

Fuel bounds the **work** of a render. It is 320 units for each node that
`max_nodes` allows: 16 000 000 by default. One unit pays for one node, one
expression, or 64 bytes that a comparison, a string index, a path lookup, a
`markdown` source or a list update reads. Nested loops multiply, and a
comparison of two large values is one node, so the other bounds do not see
either. A render that spends all its fuel fails with `constela.render_limit`.
A dispatch uses the default. Paths are built only when a diagnostic is made,
so a long name costs nothing until then.

The same 4 MiB also bounds what one render *keeps*: each value an expression
builds or copies, route metadata, handler payloads, portal targets and
rendered ids. A dispatch always uses 4 MiB. A read that only shows a string
does not copy it, and does not charge the budget. A copy costs about its JSON
size, for example `set t = state(blob)`. A number or a list shown as text
costs the text it makes. The module `constela::budget` holds this one
budget. Each new path that keeps bytes must charge it (issue #2626).

A render builds the evaluated tree before it writes any markup, and the tree
has its own meter, sized from the two limits above: the most fixed structure
one node can keep (296 bytes on a 64-bit target) for each node `max_nodes`
allows, plus four bytes for each byte `max_output_bytes` allows. That is
about 30 MiB at the defaults. Each node, attribute, event binding and string
charges the bytes its allocation takes. No construct keeps more than four
bytes of tree for each byte of markup it writes, beyond its fixed structure,
so a document inside the node and markup limits is inside the tree's: no
document that rendered before the tree existed fails because of it, under
any `RenderLimits`. The proof is on `TreeBytes` in `constela::budget`.

One `markdown` node may make at most 50 000 Markdown nodes, or `max_nodes` if
that is higher. The Markdown parser and the sanitizer each hold a tree while
they work, at about 200 bytes for each node, and dense markup such as
`*a* *a*` makes a node for each byte or two. The limit keeps each tree near
10 MiB. The count is an estimate made before the parse: about two nodes for
each line and for each byte of markup. That is enough for about 700 KB of
prose, or a table of 3 000 rows and three columns. Past it, the render fails
with `constela.render_limit`. Split the text over more `markdown` nodes, or
raise `max_nodes`. A lower `max_nodes` does not lower this limit.

Two more bounds apply at validation. A portal `target` is at most 256 bytes. A
failed validation reports at most 256 faults (`MAX_DIAGNOSTICS`), and then one
`constela.limit` diagnostic. Fix these and validate again to see the rest.

`max_depth` caps the shape of state as well as the depth of the view. Every
state mutation is checked, not only `setPath`: state persists between
dispatches, so an action as ordinary as `set x = array(state x)` adds a nesting
level *per request*, and `serde_json::Value` drops recursively — an unbounded
version overflows the stack eventually, on a request that did nothing unusual.

`max_depth` also caps how deep a `setPath` step may write. That one is worth
knowing about, because the reason is not the obvious one: the walk over a long
path is iterative and would cope fine, but the *structure* it creates would not.
`serde_json::Value` drops recursively, so a document that wrote two hundred
thousand levels down would overflow the stack whenever that state was next
freed — a crash with no visible connection to the request that built it.
Refusing the write is the only fix that holds, and no real UI addresses a field
that deep.

Tighten any of these for a document arriving on an untrusted public endpoint.

## The supported subset

Autumn implements the part of the upstream AST a *server* can be faithful to.

**Expressions:** `lit`, `state`, `var`, `param`, `bin`, `not`, `cond`, `get`,
`index`, `concat`, `array`, `obj`, `route`, `style`.

**View nodes:** all twelve — `element`, `text`, `if`, `each`, `component`,
`slot`, `markdown`, `code`, `portal`, `island`, `suspense`, `errorBoundary`.

**State types:** `number`, `string`, `list`, `boolean`, `object`.

**Action steps:** `set`, `update`, `setPath`, `if` (run on the server), plus
`fetch`, `storage`, `navigate`, `delay`, `interval`, `focus` (reported as
effects).

Deliberately absent, and rejected at parse time with a message naming what *is*
supported: `call` and `lambda` (need a function registry), `ref` and `validity`
(need a live DOM), `import` and `data` (need a build-time loader), and `local`
(component-local state). A document using one fails loudly rather than rendering
something subtly different from what it asked for.

Some node kinds are rendered but cannot mean server-side quite what they mean in
a browser, and it is worth knowing which:

- `suspense` and `errorBoundary` render their **content**. Server-side nothing
  is pending and nothing has thrown. The fallbacks are validated and carried, for
  a client runtime to use.
- `island` renders its content inside a wrapper carrying the requested hydration
  strategy as data attributes. Hydrating it is the host app's business.
- `portal` content is **not** spliced into the body. It names a destination in
  the host page, which only your layout knows how to reach, so it comes back on
  `RenderedUi::portals` for you to place — or drop.
- `markdown` requires autumn-web's `markdown` feature (autumn-constela's own
  `markdown` feature, in a build without autumn-web). Without it, a document
  containing one fails validation with `constela.feature_required` rather than
  silently rendering nothing.
- `code` renders an escaped `<pre><code class="language-…">`. There is no
  server-side syntax highlighting; the language hint is reduced to characters
  that are safe in a class name and emitted for a highlighter of your choosing
  to pick up.
- An `each`'s `key` is parsed and validated but unused. A key exists to let a
  client runtime reconcile a list across re-renders; a server render has
  nothing to reconcile against.
- A component may contain **at most one** `slot`. The AST gives no way to say
  which children fill which named slot, so rather than pick a rule — duplicate
  the children into every slot, or silently fill only the first — a second slot
  is rejected.

### Evaluation semantics

Expressions follow upstream's JavaScript semantics exactly, so a document
rendered here and the same document rendered by the upstream client runtime
agree: `"a" + 1` is `"a1"`, `[1,2] + ""` is `"1,2"`, `==` is `===` (no type
juggling), `&&` and `||` yield the *operand* rather than a boolean, `[]` and `{}`
are truthy, and `<` on non-numbers compares stringified operands.

Number formatting matches too, thresholds included: ECMAScript switches to
exponential notation at `|x| >= 1e21` and again below `1e-6`, so `1e21` renders
as `1e+21` and `1e-7` as `1e-7` rather than as long decimal expansions.

Two things differ, both forced by JSON rather than chosen:

- **Division and remainder by zero yield `null`**, which renders as the empty
  string. JavaScript yields `NaN` and `±Infinity`, and JSON has no way to spell
  either.
- **`==` compares objects and arrays structurally**, where JavaScript's `===`
  compares them by reference. A value-based evaluator has no references to
  compare, and structural equality is the only total answer available. Scalars,
  which is what almost every document compares, behave identically — including
  numbers, where a computed `1 + 2` equals the literal `3`.

A `state`, `var`, `param` or `route` reference that resolves to nothing yields
`null` — JavaScript's `undefined` — rather than failing the render. By the time a
document renders, validation has already rejected every reference that
*statically* cannot resolve, so a null there means a value genuinely absent at
runtime, such as an optional query parameter.

One asymmetry is worth spelling out. In a **view**, a `var` naming nothing an
enclosing `each` binds is an error: nothing else can bind one there, so it is a
typo. In an **action**, it is not: an action's `var`s come from the payload it
was dispatched with, and that payload is chosen by the caller. The exception is
a name the action itself binds with a *later* step's `result` — that is
unambiguously an ordering mistake, and it is caught.

## Where Autumn diverges from upstream

Upstream Constela is a client runtime. Autumn renders on the server, and on the
lowered path renders through autumn-view. Every difference, in one place:

| Area | Upstream | Autumn |
|---|---|---|
| Expressions and steps | the full language | the server-only subset; `call`, `lambda`, `ref`, `validity`, `import`, `data` and `local` are refused at parse time ([the supported subset](#the-supported-subset)) |
| Browser-side steps | performed by the runtime | reported as effects, never performed; dispatch stops at the first one ([effects](#effects-are-reported-not-performed)) |
| Event bindings | run by the runtime | written as `data-constela-on-*` attributes for the app to wire; Autumn ships no client runtime |
| Script-read `data-*` names | allowed | `data-hx-*`, `data-sse-*`, `data-ws-*`, `data-autumn-*` and `data-webmcp-*` are refused (`policy::SCRIPT_DATA_PREFIXES`) |
| Element ids | written as given | prefixed with `RenderContext::id_prefix` ([ids](#element-ids-are-prefixed-not-banned)) |
| Division by zero | `NaN`, `±Infinity` | `null` ([evaluation semantics](#evaluation-semantics)) |
| `==` on objects and arrays | by reference | structural ([evaluation semantics](#evaluation-semantics)) |
| `slot` | several per component | at most one per component ([the supported subset](#the-supported-subset)) |
| `each` keys | reconcile the list | validated, then unused |
| `suspense`, `errorBoundary` | the fallback while pending or after a throw | the content; the fallback is carried for a client runtime |
| Islands | hydrated by the runtime | rendered with the strategy as data attributes; hydration is the app's |
| `data-view` attributes | inert data | host markers on the lowered path |
| Bindings, lowered | any element, any event | a click on a `button`, or any event on an app host; anything else refuses the document |
| Actions, lowered | the document's steps | the app action an `Offer` names; the document's steps do not run |
| Payloads, lowered | any JSON | a flat object of at most 16 scalar fields |
| `debounce`, `throttle`, lowered | honoured | dropped |
| Portals, lowered | placed by the runtime | refused |
| Generic elements and markdown, lowered | rendered | refused: a lowered page draws on every renderer |
| Islands, lowered | hydrated | transparent: their content lowers in place |
| List keys, lowered | the document's | prefixed with the app's key prefix |
| Regions, lowered | none | none from a document; the app wraps the lowered view in its own |

## See also

- [Rich text](rich-text.md) — the other untrusted-content path, and the
  allowlist this one is modelled on.
- `autumn_web::constela::policy` — the tag, attribute and URL allowlists.
- `crates/autumn-constela/tests/corpus.rs` — the adversarial corpus.
- [ADR 0060](../adr/0060-autumn-view-semantic-ui.md) — autumn-view;
  amendment 1, the lowering this guide's "Rendering through autumn-view"
  section describes; amendment 2, which folds it into autumn-view's
  `constela` feature; and amendment 3, which moves the engine into the
  autumn-constela crate so autumn-view never depends on autumn-web.
