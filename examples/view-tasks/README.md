# view-tasks: one view, three targets

A proof of concept for
[ADR 0060](../../docs/adr/0060-autumn-view-semantic-ui.md). A task list is
written once as an `autumn_view::View`. The same tree is:

- rendered as HTML through autumn-ui's widgets, with htmx for the buttons;
- read and clicked in tests with `autumn_view::headless::Screen`, with no
  browser;
- sent as JSON to a native GPUI client, which draws it without a webview.

| Package | Path | What it is |
|---|---|---|
| `view-tasks` | `examples/view-tasks/app` | The screen (`page`), the typed actions (`TaskAction`), the handler (`handle`) and the fixtures. It depends on the autumn-view core only: std, no web stack. |
| `view-tasks-web` | `examples/view-tasks/web` | The Autumn server: the page as HTML or JSON, and one action route for both clients. |
| `view-tasks-gpui` | `examples/view-tasks/gpui` | A native GPUI client. It is its own workspace, listed in `exclude` in the root `Cargo.toml`, so GPUI never builds with the framework. |

## Prerequisites

- Rust 1.97.0 or newer.
- No database and no config file.
- For the native client only: the system libraries GPUI needs on your OS.

## Quick start

```sh
# The server, on http://127.0.0.1:3000/
cargo run -p view-tasks-web

# The native client, against that server
cargo run --manifest-path examples/view-tasks/gpui/Cargo.toml -- --url http://127.0.0.1:3000/
# ... or on the generated page
cargo run --manifest-path examples/view-tasks/gpui/Cargo.toml -- --url http://127.0.0.1:3000/generated

# The tests: headless screens, then the server in process
cargo test -p view-tasks
cargo test -p view-tasks-web
```

Open `http://127.0.0.1:3000/` and press a button. `/generated` is the same
list, written as a Constela document. Each press updates the
open count, the list and the "Clear done" button in one round trip.
`/fixtures/some`, `/fixtures/empty`, `/fixtures/all-done` and
`/fixtures/read-only` show the named states. Each fixture has its own task
list, so its buttons are drawn disabled: a live one would act on a task of the
shared list, not the one its label names.

Type a title and press Enter to add a task. An empty title comes back with an
error, and the caret returns to the input. "Import tasks" is an action in two
halves: the first answers at once with "Importing…", and the client then posts
`task.finish-import`, which takes 600 ms here and adds the tasks.

## Routes

| Route | Browser | Native client (`Accept: application/json`) |
|---|---|---|
| `GET /` | the page, as HTML | the `View` tree, as JSON, with `autumn-view-action: /_view/action` |
| `GET /fixtures/{name}` | a named state, as HTML | the same, as JSON, with `autumn-view-action: /_view/action`; `404` for an unknown name |
| `POST /_view/action` | htmx posts a form; the answer is out-of-band fragments, one per replaced region | post an `ActionRef` as JSON; the answer is an `ActionOutcome` as JSON |
| `GET /generated` | the task list as a model wrote it: a Constela document, lowered to a `View`, as HTML | the lowered `View`, as JSON, with `autumn-view-action: /generated/action` |
| `POST /generated/action` | the generated page's buttons; the answer replaces the `generated` region | the same, as JSON |
| `GET /jobs` | the admin panel's Jobs page, ported to a `View`, with sample jobs | the same, as JSON, with `autumn-view-action: /jobs/action` |
| `POST /jobs/action` | retry, discard or cancel a job; the answer replaces the notice, the counters and the lists that changed. The page itself posts `job.counters` every 2 seconds, which replaces the counters | the same, as JSON |
| `GET /members` | the admin panel's list of records, ported to a `View`. It reads `q`, `sort`, `dir`, `page` and `filter.role` | the same, as JSON, with `autumn-view-action: /members/list/action` |
| `POST /members/list/action` | search, or run an action on the picked records; a delete asks first | the same, as JSON |
| `GET /members/new`, `GET /members/{id}/edit` | the admin panel's create and edit form, ported to a `View` | the same, as JSON, with `autumn-view-action: /members/action` |
| `POST /members/action` | create or save a record, then show the list; a refused record answers with the form and each reason | the same, as JSON |
| `GET /static/css/autumn-view.css` | the layout rules the markup uses | - |
| `GET /static/js/autumn-view.js` | the script of the checkbox that picks every row | - |
| `GET /static/css/view-tasks.css` | the page frame: background, text color, font and column, from the same tokens the native client reads | - |

An action that does not decode is `400`. A known action on a task that does
not exist is `404`. A read-only viewer is `403`, and the list is left as it
was. The example has no sign-in, so a request names its viewer in the
`X-Demo-Viewer` header (`read-only`, else an editor), a stand-in for the role a
real app reads from its session. A body that is neither
JSON nor a form is `415`, and one over 1 MiB is `413`.

## The Jobs page

`/jobs` is a real screen of the framework, the Jobs page of
autumn-admin-plugin, written as a `View` (`web/src/jobs.rs`). It has five
tables of nine columns. The jobs are samples held in memory. The
counters update every 2 seconds, and a long error opens in place. Amendments 7
and 8 of ADR 0060 say what the port keeps and what it loses.

## The record form

`/members/1/edit` is a second real screen, the create and edit form of
autumn-admin-plugin (`web/src/record_form.rs`). It draws any list of
`AdminField`. The sample record (`web/src/members.rs`) has one field of each
kind: text, a long text, numbers, dates, a select, a checkbox, a password,
JSON, a field that is fixed after creation, and an encrypted one. Leave a
required field blank, and the client stops the submit. Type `{broken` in
Settings to see the form come back with the reason. After a save the list says
what was saved. Amendments 13 and 14 of ADR 0060 say what the port keeps and
what it loses.

## The record list

`/members` is a third real screen, the list of records of autumn-admin-plugin
(`web/src/record_list.rs`), with twelve sample members. Sort by a column, search
with Enter, or open `/members?filter.role=reader`. Pick some rows and press
Apply: a delete asks first, and "Deactivate selected" does not. Amendment 15 of
ADR 0060 says what the port keeps and what it loses.

## The generated page

`/generated` shows the same task list from a Constela document
(`web/src/generated.json`), the kind of JSON a language model returns. The
server evaluates it against state built from the store and lowers it with
autumn-view's `constela` feature (ADR 0060 phase 2), so the browser, the
headless tests and a native client all get an ordinary `View`:

- `data-view` attributes in the document name the layout: a `card`, a `list`
  of `item`s, `row`s, two `stat` figures, a `table` inside `details`, and
  `task-summary`, a host the app registers to show its own open count.
- Its form adds a task. The offer says that a person types the title, so the
  document cannot write one. A refused title comes back in the form with the
  reason.
- The document's `toggle`, `clearDone` and `add` actions are offered as
  `task.toggle`, `task.clear-done` and `task.add`. It also declares `delete`, which is not
  offered: a document that binds it does not lower (`422`), and
  `POST /generated/action` refuses `task.delete` with `403` even though the
  hand-written page offers it.
- An offered action that does not decode is `422`. The handler's own checks
  still answer: a read-only viewer is `403`, an unknown task `404`.
- The lowering always refuses web-only markup, so the whole page is portable.

The generated page's buttons post to `/generated/action`. Its JSON names that
path in the `autumn-view-action` response header, so the GPUI client posts
its actions there too.

The allowlist holds on `/generated/action` only. `/_view/action` decodes the
app's whole action set, which includes the three the page offers,
so a generated action posted there still runs and answers with the
hand-written page's regions. The header tells a client where to post; it is
not a check on the server.

## The action path header

A JSON screen names the route its buttons post to in the
`autumn-view-action` response header (`autumn_view::wire::ACTION_PATH_HEADER`).
A native client posts that screen's actions there. A screen without the
header posts to `/_view/action`. An action's answer carries no header: it
patches the screen it was posted from. HTML pages do not need it, because
each button carries its own `hx-post`.

```sh
curl -s -D - -o /dev/null -H 'Accept: application/json' http://127.0.0.1:3000/generated \
  | grep -i autumn-view-action
# autumn-view-action: /generated/action
```

## The CSRF flow

CSRF protection is on in every profile here (`CsrfOn` in `src/lib.rs`), so
both clients go through the same check: a double-submit cookie.

1. Any `GET` answers with `Set-Cookie: autumn-csrf=<token>` when the request
   has no such cookie. The cookie is `HttpOnly`.
2. Every `POST` sends the cookie back and the same token in the
   `X-CSRF-Token` header. A missing or different token is `403`.

The browser page carries the token in `<meta name="csrf-token">`, and
autumn-ui's htmx helper (`/static/js/autumn-htmx-csrf.js`) copies it into the
header of each htmx request. A native client keeps a cookie jar: it reads the
token from the `Set-Cookie` of its first `GET /` (or from
`GET /_autumn/csrf`, which answers `{"field","header","token"}`), and sends
both on each action.

```sh
curl -s -c jar -H 'Accept: application/json' http://127.0.0.1:3000/ > /dev/null
TOKEN=$(awk '$6 == "autumn-csrf" { print $7 }' jar)
curl -s -b jar -H "X-CSRF-Token: $TOKEN" \
  -H 'Accept: application/json' -H 'Content-Type: application/json' \
  -d '{"name":"task.toggle","fields":[["id","2"]]}' \
  http://127.0.0.1:3000/_view/action
```

## The wire shapes

A `View` is a tree of objects tagged by `kind`:

```json
{"kind":"region","key":"summary","child":{"kind":"text","text":"3 of 4 open","tone":"muted"}}
```

An action is a name and its string fields, in order:

```json
{"name":"task.toggle","fields":[["id","2"]]}
```

An outcome lists the replaced regions and the effects the client is asked
for:

```json
{"replaced":[{"key":"summary","view":{"kind":"text","text":"2 of 4 open","tone":"muted"}}],"effects":[]}
```

A form sends its action with the text of each input as a field:

```json
{"name":"task.add","fields":[["title","Water the plants"]]}
```

An outcome that is only half done says what continues it. The client draws the
regions, then posts `resume` as it would a button's action:

```json
{"replaced":[…],"effects":[],"pending":{"kind":"load","resume":{"name":"task.finish-import","fields":[]}}}
```

On the web, a button sends the same action as form fields through
`hx-vals`: `_action=task.toggle&f.id=2`.
