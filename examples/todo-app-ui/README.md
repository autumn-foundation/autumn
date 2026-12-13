# todo-app-ui

The todo list markup of `examples/todo-app` as a UI crate. It depends on
`autumn-ui` and `maud` only, so a markup edit builds in seconds, with no
database and no app build.

## Prerequisites

- Rust 1.97.0+
- The `autumn` CLI (`cargo install --path crates/autumn-cli`), for `autumn dev --ui`

## Quick start

```sh
cd examples/todo-app
autumn dev --ui
```

Open <http://127.0.0.1:7878/>. Edit `src/lib.rs` and save: the preview
rebuilds and the page reloads. Without the CLI, `cargo run -p todo-app-ui`
serves the same preview, with no rebuild on save.

`src/lib.rs` holds the view model (`TodoView`), the markup, three fixtures
(some todos, none, a long title) and two mock routes (add, toggle).
`src/main.rs` is one call to `autumn_ui::preview::run`. See
`docs/guide/ui-preview.md`.
