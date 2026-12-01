# UI Preview

Iterate on pages, components and states with no database and no app build.
A UI crate depends on `autumn-ui` only (maud, no axum, no diesel). It lists
each layout and state as a fixture, and each htmx endpoint as a mock route.
The preview serves them with real htmx, the app's own `static/` files and the
app's Content Security Policy.

## The parts

| Part | What it is |
| --- | --- |
| `Fixture` | One layout, component or state, rendered from a hand-built view model. |
| `Mock` | A fragment that answers one htmx request (`hx-get`, `hx-post`, ...). |
| `Catalogue` | Every fixture and mock of a UI crate, plus the app's layout (`shell`). |
| `Preview` | A std-only local server for a catalogue. Feature `preview`. |

The app renders the same functions in production. A handler loads data,
checks permissions and builds the view model, then calls the UI crate. A
fixture builds the view model by hand.

## Run a preview

```toml
# ui/Cargo.toml
[dependencies]
autumn-ui = { version = "0.11", features = ["preview"] }
maud = "0.27"
```

```rust
use autumn_ui::fixture::{Catalogue, Fixture, Method, MockRequest};
use autumn_ui::preview::Preview;
use autumn_ui::{AssetUrls, Document, scripts};
use maud::{Markup, html};

fn shell(title: &str, body: Markup) -> Document {
    Document::new(title, body)
        .stylesheet("/static/css/app.css")
        .deferred_script(scripts::HTMX_JS_PATH)
        .deferred_script("/static/js/app.js")
}

fn todo_list(_: &dyn AssetUrls) -> Markup {
    html! {
        form hx-post="/todos" hx-target="#todos" hx-swap="beforeend" {
            label for="title" { "New todo" }
            input id="title" name="title";
            button { "Add" }
        }
        ul id="todos" {}
    }
}

fn add_todo(req: &MockRequest<'_>) -> Markup {
    html! { li { (req.param("title").unwrap_or_default()) } }
}

fn main() -> std::io::Result<()> {
    let catalogue = Catalogue::new()
        .shell(shell)
        .fixture(Fixture::fragment("todos", "Todo list", todo_list).group("Todos"))
        .mock(Method::Post, "/todos", add_todo);
    Preview::new(catalogue)
        .static_dir("../static")
        .plugin_assets("motion", "../plugins/motion/assets")
        .bind("127.0.0.1:7878")?
        .run()
}
```

Open `http://127.0.0.1:7878/`. The index lists every fixture by group.

`crates/autumn-ui/examples/preview.rs` is a complete example:
`cargo run -p autumn-ui --features preview --example preview`.

## What the preview serves

| Path | Content |
| --- | --- |
| `/` | The fixture index. |
| `/_autumn/ui/fixtures/{id}` | One fixture as a whole page. A fragment is shown in the catalogue's shell. |
| `/static/js/htmx.min.js`, `sse.js`, `idiomorph.min.js`, `autumn-htmx-csrf.js` | The same bytes autumn-web serves at these paths. |
| `/static/css/autumn-widgets.css` | The design tokens. The widget styles follow when the widgets move to `autumn-ui`. |
| `/static/...` | The directory given to `static_dir`, custom JavaScript included. A file there wins over a framework file at the same path. |
| `/static/_plugins/{namespace}/...` | The directory given to `plugin_assets`, where autumn-web mounts that plugin's bundle. |
| `/__autumn/live-reload`, `/__autumn/live-reload.js` | Live reload, the same client `autumn dev` uses. |
| Any other request | The first mock route that matches the method and path, else 404. |

A path segment of `..`, `.`, or one with `\` is refused, and a symlink out of
a served directory is not followed.

## Content Security Policy

Every response carries `Content-Security-Policy`. By default it is the policy
autumn-web sends by default (`autumn_ui::scripts::DEFAULT_CSP`), so a page
that needs an inline script fails in the preview before it fails in
production. Pass the app's policy from `autumn.toml` with
`.csp("default-src 'self'; ...")`, or `.csp("")` for none.

## Live reload

Each page polls `/__autumn/live-reload`. With no state file, the preview
answers with its start time, so the page reloads when the preview restarts
after a rebuild. With `AUTUMN_DEV_RELOAD_STATE` set (`autumn dev` sets it), or
`.reload_state_file(path)`, the preview answers with that file. A `"css"`
change then reloads only the stylesheets.

## Limits

- The preview has no authentication. Bind it to a loopback address.
- It reads one request per connection and closes it. A body is at most 1 MiB.
- A mock route answers with markup and status 200. Use a fixture for an error
  state.
