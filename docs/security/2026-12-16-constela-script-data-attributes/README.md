# 2026-12-16: A Constela document could make the viewer's browser send htmx requests

## Surface

`autumn_web::constela::policy::is_allowed_attr`, which `Document::parse`
(validation) and `Document::render` both use to judge every attribute a
document writes. Feature `constela`, off by default, released in 0.8.0.

## Threat model

Against an app that serves a model-written Constela document the way
`docs/guide/constela.md` ("Making it interactive") shows, rendered into an
`#panel` that htmx swaps on every interaction, an attacker who can steer
the model's output (prompt injection through any text the model reads; no
account in the app needed) gets a document that, when a signed-in user views
it, makes that user's browser send a request of the attacker's choosing to
any route of the app: on render, with no click, with the user's session
cookie and the `X-CSRF-Token` header `autumn-htmx-csrf.js` adds to every htmx
request. That is a CSRF bypass with the viewer's privileges (an admin viewing
the panel acts as admin). The app author parsed the document with
`Document::parse`, which the guide calls the safety guarantee, and wired
htmx as the guide shows.

## Problem

`is_allowed_attr` allowed every `data-*` name with a plain suffix. htmx reads
each `hx-*` attribute under a `data-` prefix too (`te(e,"data-"+t)` in
`htmx.min.js` 2.0.4), and processes the content it swaps in. So
`data-hx-post="/account/delete"` with `data-hx-trigger="load"` is an htmx
request. `data-hx-on-*` runs script (where the CSP allows eval). The sse
extension opens `data-sse-connect`. Autumn's own scripts read
`data-autumn-*` (`data-autumn-csrf` makes `autumn-csrf.js` write the CSRF
token into the element) and `data-webmcp-*`.

The module promised "no attribute that holds script" and that actions are not
executed by the browser as a result of anything it renders. A `data-hx-*`
attribute is an instruction to a script on the page, not data.

The rich-text path (`markdown::render_user_content`) is not affected: ammonia
there keeps no generic attributes.

## Reproduction

`crates/autumn-web/tests/integration/constela.rs`,
`a_document_cannot_write_attributes_the_host_pages_scripts_act_on`:

```
cargo test -p autumn-web --features constela --test integration_tests \
  constela::a_document_cannot_write_attributes_the_host_pages_scripts_act_on
```

Since ADR 0060, amendment 3, the corpus is the autumn-constela crate's
`crates/autumn-constela/tests/corpus.rs`, and the command above matches no
test. Run it there:

```
cargo test -p autumn-constela --test corpus \
  a_document_cannot_write_attributes_the_host_pages_scripts_act_on
```

`trunk-failure.txt` is the red run on trunk-dev a15ce56: `data-hx-post` is
accepted with no diagnostic. `browser-requests.txt` is the same document
rendered by trunk-dev, swapped into a page holding htmx 2.0.4 and
`autumn-htmx-csrf.js`, in Chromium: the server saw the swap's GET and then a
`POST /account/delete` carrying the session cookie and the CSRF header, with
no user input. `after.txt` is the green run. The tests ran from a binary
holding only this module, because the consolidated binary needs more memory
than the machine had.

## Fix

`policy::SCRIPT_DATA_PREFIXES` lists the `data-*` prefixes a script on an
Autumn page acts on: `hx-`, `sse-`, `ws-`, `autumn-`, `webmcp-`.
`is_allowed_attr` rejects them, ahead of the `data-*` family rule, so
validation reports `constela.attr_not_allowed` and the renderer refuses the
same names. Other `data-*` attributes still pass (`data-hxx`, `data-testid`).

## Variants checked

- Bare `hx-*`, `sse-*`: not on the allowlist, already rejected.
- `is_reserved_attr` (`data-constela-*`): unchanged, still checked first.
- Every `data-*` read in `autumn-ui/vendor/*.js` and `autumn-web/vendor/*.js`:
  `data-autumn-*`, `data-webmcp-*`, `data-hx-*` now refused. The UI-only
  ones (`data-modal-open`, `data-drawer-open`, `data-popover-toggle`,
  `data-nav-toggle`, `data-ac-*`) open or toggle an element by id on a click.
  They are not prefixed like `id`, so a document can open a host dialog when
  the user clicks it, but they send nothing. Left allowed.
- A document `<form>` under a host `hx-boost` is submitted by htmx with the
  CSRF header, but only when the user submits it, and the guide's panel does
  not boost. Not changed.
- `markdown` node: ammonia, no generic attributes.

## Compatibility

A document that wrote one of these attributes now fails validation. No
document could use one on purpose: the guide's bridge wires
`data-constela-on-*`, which the renderer emits itself. Fragment:
`changelog.d/constela-script-data-attributes.md` (Security).
