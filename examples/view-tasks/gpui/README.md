# view-tasks-gpui

A native client for an Autumn app, drawn with [GPUI](https://crates.io/crates/gpui).
It is the GPUI step of ADR 0060 (`docs/adr/0060-autumn-view-semantic-ui.md`).

The client knows no app. It asks the server for a screen as JSON, draws the
`autumn_view::View` that comes back, posts the action a button carries, and
applies the `ActionOutcome`: it replaces the regions the server names, and
follows a navigate effect. Colors and sizes come from autumn-ui's
`tokens.css`, the file the web build reads.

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
| Open a screen | `GET <path>`, `Accept: application/json` | a `View` as JSON |
| Press a button | `POST /_view/action`, JSON `{"name":…,"fields":[[k,v],…]}` | an `ActionOutcome` as JSON |

Autumn's CSRF check is a double submit. The client keeps the cookies the
server sets, sends them back on every request, and echoes the `autumn-csrf`
cookie in `X-CSRF-Token` on a POST.

Every body is decoded with `autumn_view::wire`'s bounded decoders. A `Raw`
node, which holds HTML for the web only, is not drawn: an error panel names
it in its place.

## Limits

- `http://` only. The client is built without TLS.
- One window, one screen. No text input: `View` has no input node yet.
- GPUI is pre-1.0. A new GPUI release can break this crate.

## CI

`.github/workflows/view-tasks-gpui.yml` builds this workspace on the toolchain
`rust-toolchain.toml` pins, runs fmt, clippy and the unit tests, and draws
`fixtures/screen.json` under Xvfb with Mesa's software Vulkan driver. It runs
when this directory, `crates/autumn-view` or `crates/autumn-ui` changes, and
weekly. `fixtures/screen.json` is the seed screen the web server sends; the
server's test `the_gpui_smoke_fixture_is_the_seed_screen` fails when it goes
stale.
