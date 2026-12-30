# view-tasks-gpui

A native client for an Autumn app, drawn with [GPUI](https://crates.io/crates/gpui).
It is the GPUI step of ADR 0060 (`docs/adr/0060-autumn-view-semantic-ui.md`).

The client knows no app. It asks the server for a screen as JSON, draws the
`autumn_view::View` that comes back, posts the action a button carries to the
path that screen names, and applies the `ActionOutcome`: it replaces the
regions the server names, follows a navigate or a focus effect, and posts the
action that continues a pending load. Colors and sizes
come from autumn-ui's token table (`autumn_ui::tokens::table`), which also
writes the web's `tokens.css`.

It depends on `autumn-view` (feature `wire`) and `autumn-ui` (tokens only). It
does not depend on autumn-web or on the view-tasks app.

## Build

This directory is its own workspace, listed in the root `Cargo.toml`'s
`exclude`, so GPUI never joins `cargo build --workspace`. It pins its own
toolchain in `rust-toolchain.toml`: gpui 0.3 needs a newer Rust than the
workspace's.

```sh
cd examples/view-tasks/gpui
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
```

On Linux, GPUI needs the X11, xcb and xkbcommon development libraries, and a
Vulkan driver at run time.

## Run

Start the view-tasks server (`cargo run -p view-tasks-web` from the
repository root), then:

```sh
cargo run -- --url http://127.0.0.1:3000/
cargo run -- --url http://127.0.0.1:3000/generated   # the generated page
cargo run -- --url http://127.0.0.1:3000/jobs        # a page of tables
cargo run -- --url http://127.0.0.1:3000/members/new # a form with each control
cargo run -- --json-file screen.json     # no server; clicks are logged
cargo run -- --dark                      # the dark side of the tokens
```

Without a display, run it under Xvfb with Mesa's software Vulkan driver:

```sh
VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json \
  xvfb-run -a -s "-screen 0 1280x900x24" cargo run -- --json-file screen.json
```

## The protocol it speaks

| Step | Request | Answer |
|---|---|---|
| Open a screen | `GET <path>`, `Accept: application/json` | a `View` as JSON, and its action path in the `autumn-view-action` header |
| Submit a form | the same `POST`, with each input's text as one more field | the same |
| Finish a load | the same `POST`, with the `resume` action of the outcome's `pending` | the same |
| Refresh | the same `POST`, every few seconds while a `Refresh` node is on screen | the same |
| Press a button | `POST <action path>`, JSON `{"name":…,"fields":[[k,v],…]}` | an `ActionOutcome` as JSON |

A load is posted after the regions of its outcome are drawn. If it fails, the
client shows the error and fetches the screen again, so nothing stays at
"Importing…".

A refresh never holds back a click. It waits while a click or a load is in
flight, and its answer is dropped when a click overtook it. When one fails,
the status bar says "Not updating. Trying again." until one works.

The action path is per screen. `GET /` names `/_view/action`, and
`GET /generated` names `/generated/action`. A screen whose reply has no
`autumn-view-action` header posts to `/_view/action`
(`autumn_view::DEFAULT_ACTION_PATH`), so a server that predates the header
still works. An action goes to the path of the screen it was pressed on, even
if another screen loads while it is in flight.

The header value comes from the network. The client accepts it only as a
path on the same app that its HTTP client sends unchanged: 1 to 256 bytes of
visible ASCII that start with one `/` (not `//`) and hold no `\`, no `<`, `>`
or `` ` `` (which the HTTP client refuses in a path) and no `#` (a fragment
never reaches the server, so the action would go to a shorter path). Any
other value fails the screen load with an error that names the value, and
the header twice fails it with an error that says so. The client does not
fall back to the default, which would post the screen's actions to a route
the server did not name for them.

Autumn's CSRF check is a double submit. The client keeps the cookies the
server sets, sends them back on every request, and echoes the `autumn-csrf`
cookie in `X-CSRF-Token` on a POST.

Every body is decoded with `autumn_view::wire`'s bounded decoders. A `Raw`
node, which holds HTML for the web only, is not drawn: an error panel names
it in its place.

## Limits

- `http://` only. The client is built without TLS.
- One window, one screen.
- A text input has no undo. GPUI has no text field, so this crate has its own:
  `src/edit.rs` holds the editing rules, `src/field.rs` draws. A password shows
  as dots and cannot be copied.
- GPUI has no select either. `src/controls.rs` draws one that opens in the
  page. A date is typed, with its pattern as the placeholder.
- Tab scrolls to an input, a select or a checkbox. It does not scroll to a
  button or a link.
- GPUI is pre-1.0. A new GPUI release can break this crate.

## CI

`.github/workflows/view-tasks-gpui.yml` builds this workspace on the toolchain
`rust-toolchain.toml` pins, runs fmt, clippy and the unit tests, and draws
`fixtures/screen.json` and `fixtures/generated.json` under Xvfb with Mesa's
software Vulkan driver. It runs when this directory, `crates/autumn-view` or
`crates/autumn-ui` changes, and weekly. `fixtures/screen.json` is the seed
screen the web server sends for `GET /`, and `fixtures/generated.json` the one
it sends for `GET /generated`. The server's tests
`the_gpui_smoke_fixture_is_the_seed_screen` and
`the_gpui_generated_fixture_is_the_seed_generated_screen` fail when either
goes stale.
