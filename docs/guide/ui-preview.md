# UI Preview

Iterate on pages, components and states with no database and no app build.
A UI crate depends on `autumn-ui` only (maud, no axum, no diesel). It lists
each layout and state as a fixture, and each htmx endpoint as a mock route.
The preview serves them with real htmx, the app's own `static/` files and the
app's Content Security Policy.

## Start with `autumn new --ui`

```sh
autumn new shop --ui
cd shop
autumn dev --with-ui   # the app on :3000, the preview on :7878
```

`--ui` adds a `shop-ui` workspace member with maud and autumn-ui only:

| File | What it holds |
| --- | --- |
| `shop-ui/src/lib.rs` | `shell` (the app's stylesheets and scripts), `welcome` (the `/` page body) and `catalogue()` |
| `shop-ui/src/main.rs` | The preview binary: `autumn_ui::preview::run(shop_ui::catalogue())` |
| `shop-ui/src/components/` | One module for each component: a view model, the markup, fixtures and mock routes |
| `shop-ui/tests/catalogue.rs` | The catalogue check (see below) |

The app depends on `shop-ui`, and its `/` handler calls
`shop_ui::welcome(..)`. `static/css/input.css` has
`@source "../../shop-ui/src";`, so Tailwind builds the classes of the UI crate
too. The Dockerfile copies `shop-ui/` for the release build.

`--ui` does not go with `--api`, which has no pages.

## Add a component

```sh
autumn generate ui price_tag
```

This writes `shop-ui/src/components/price_tag.rs` with `PriceTagView`, the
function `price_tag(&PriceTagView) -> Markup` and a `price-tag` fixture. It
adds `pub mod price_tag;` and `price_tag::register(catalogue)` to
`components/mod.rs`, above the `// autumn:ui-modules` and
`// autumn:ui-register` lines. Run it in the app or in the UI crate. `autumn
destroy ui price_tag` removes the file and both lines.

## Check the catalogue

`autumn_ui::check::catalogue(&catalogue, static_dir)` renders every fixture
and follows each `hx-get`, `hx-post`, `hx-put`, `hx-patch` and `hx-delete`
URL to its mock route, then checks what a page needs under the default
policy:

- No `style` attribute, no inline `<script>` and no `on*` handler: the
  default CSP blocks them. A JSON `<script>`, such as the
  `application/ld+json` block `JsonLd` renders, is data and passes.
- Each `/static/` and `/__autumn/` file that a page links exists.
- Each htmx URL has a mock route for its method.
- Each class has a rule in a linked stylesheet. This rule runs only when every
  linked stylesheet exists, so build the CSS first (`cargo build` in the app).
  A missing `/static/css/autumn.css` is not a problem: Tailwind writes it.
  The check reads escaped characters and quoted strings in the stylesheet, so
  a class such as `content-[';']` has its rule.

```rust
// shop-ui/tests/catalogue.rs
#[test]
fn every_fixture_passes_the_catalogue_check() {
    let static_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../static");
    if let Err(problems) = autumn_ui::check::catalogue(&shop_ui::catalogue(), static_dir) {
        panic!("{}", autumn_ui::check::report(&problems));
    }
}
```

The generated CI and `autumn test` run `cargo test --workspace`, so this test
runs with the app's tests. A bare `cargo test` in the app runs only the app's
tests.

`check::catalogue_with(&catalogue, fetch)` is the same check with a function
that returns a file's bytes, for a test with no files.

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
autumn-ui = { version = "0.12", features = ["preview"] }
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

## Run it in `autumn dev`

Give the UI crate a binary that calls `autumn_ui::preview::run`, with the
catalogue in its library:

```rust
// ui/src/main.rs
fn main() -> std::io::Result<()> {
    autumn_ui::preview::run(my_app_ui::catalogue())
}
```

Then, in the app's directory:

```sh
autumn dev --ui        # the preview only: no app build, no database
autumn dev --with-ui   # the app and the preview side by side
```

`autumn dev` finds the UI crate in this order: `ui_package` under `[dev]` in
`autumn.toml`, the member named `<app>-ui`, then the one member whose name
ends in `-ui`. It builds only that crate, starts its binary and watches its
directory. A `.rs` save rebuilds and restarts the preview, and the page
reloads. A compile error shows in the same overlay as an app build error. A
CSS save runs Tailwind, and a `static/` save reloads the page. With `--ui`
there is no app build to write the stylesheet, so the loop runs Tailwind at
start. With either flag it runs Tailwind on each UI build when
`static/css/input.css` exists, so a new class in the markup gets its style on
the same save. Tailwind scans the app
directory; for a UI crate beside it, add `@source "../../my-app-ui/src";` to
`static/css/input.css` (the path is from that file). `autumn new --ui` adds
it.

`run` reads its settings from the environment that `autumn dev` sets:

| Variable | From | Use |
| --- | --- | --- |
| `AUTUMN_UI_ADDR` | `[dev] ui_addr`, else `127.0.0.1:7878` | The address to listen on. |
| `AUTUMN_UI_STATIC_DIR` | The app's `static/` directory | Served at `/static/`. |
| `AUTUMN_UI_PLUGIN_ASSETS` | `[dev.ui_plugin_assets]` | Each plugin's assets, one `namespace=dir` per line. |
| `AUTUMN_UI_CSP` | `[security.headers] content_security_policy` | The policy each response carries. |
| `AUTUMN_DEV_RELOAD_STATE` | The live-reload state file | Live reload and the error overlay. |

```toml
# autumn.toml
[dev]
ui_package = "shop-ui"      # only when the name is not <app>-ui
ui_addr = "127.0.0.1:7878"
ui_features = ["preview"]   # only when the binary needs a feature

[dev.ui_plugin_assets]
motion = "../plugins/motion/assets"   # relative to this file
```

`autumn dev` builds the UI crate with its default features. When the preview
binary has `required-features`, name them in `ui_features`. The app then
builds the UI crate without the preview server:

```toml
# shop-ui/Cargo.toml
[features]
preview = ["autumn-ui/preview"]

[[bin]]
name = "shop-ui"
path = "src/main.rs"
required-features = ["preview"]
```

A save that changes `ui_features` rebuilds the preview.

`examples/todo-app-ui` is the todo list as a UI crate. Run `autumn dev --ui`
in `examples/todo-app`.

## What the preview serves

| Path | Content |
| --- | --- |
| `/` | The fixture index. |
| `/_autumn/ui/fixtures/{id}` | One fixture as a whole page. A fragment is shown in the catalogue's shell. |
| `/static/js/htmx.min.js`, `sse.js`, `idiomorph.min.js`, `autumn-htmx-csrf.js`, `autumn-theme.js`, `autumn-csrf.js` | The same bytes autumn-web serves at these paths. The preview has no `/_autumn/csrf`, so `autumn-csrf.js` fills nothing there. |
| `/static/css/autumn-widgets.css` | The design tokens and the rules of every widget family, the same rules autumn-web serves. |
| `/static/...` | The directory given to `static_dir`, custom JavaScript included. A file there wins over a framework file at the same path. |
| `/static/_plugins/{namespace}/...` | The directory given to `plugin_assets`, where autumn-web mounts that plugin's bundle. |
| `/__autumn/live-reload`, `/__autumn/live-reload.js` | Live reload, the same client `autumn dev` uses. |
| Any other request | The first mock route that matches the method and path, else 404. |

The preview always serves the htmx scripts. autumn-web serves `htmx.min.js`,
`sse.js`, `idiomorph.min.js` and `autumn-htmx-csrf.js` only with its `htmx`
feature, which is on by default. An app with `default-features = false` adds
`"htmx"`, or a page that works in the preview gets `404` for them in the app.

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

## Show the fixtures in `/_stories`

The running app can show the same fixtures in its widget gallery, beside the
built-in widgets:

```rust
autumn_web::app().with_story_gallery(StoryGallery::builtin().catalogue(shop_ui::catalogue()));
```

See [Widget stories](stories.md#stories-from-a-ui-crate).

## Limits

- The preview has no authentication. Bind it to a loopback address.
- It reads one request per connection and closes it. A body is at most 1 MiB.
- A mock route answers with markup and status 200. Use a fixture for an error
  state.
