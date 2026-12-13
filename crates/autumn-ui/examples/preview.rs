//! A fixture catalogue with live htmx, served with no backend.
//!
//! ```sh
//! cargo run -p autumn-ui --features preview --example preview
//! ```
//!
//! Then open <http://127.0.0.1:7878/>. Pass a directory to serve it at
//! `/static/`, such as an app's `static/`.

use autumn_ui::fixture::{Catalogue, Fixture, Method, MockRequest};
use autumn_ui::preview::{Preview, WIDGETS_CSS_PATH};
use autumn_ui::{AssetUrls, Document, scripts};
use maud::{Markup, html};

/// The app's layout: every fragment fixture is shown in it.
fn shell(title: &str, body: Markup) -> Document {
    Document::new(title, body)
        .stylesheet(WIDGETS_CSS_PATH)
        .deferred_script(scripts::HTMX_JS_PATH)
}

fn todo_list(_: &dyn AssetUrls) -> Markup {
    html! { main {
        form hx-post="/todos" hx-target="#todos" hx-swap="beforeend" {
            label for="title" { "New todo" }
            input id="title" name="title";
            button { "Add" }
        }
        ul id="todos" { li { "Water the plants" } }
    } }
}

fn empty_list(_: &dyn AssetUrls) -> Markup {
    html! { main { p { "Nothing to do." } } }
}

fn add_todo(request: &MockRequest<'_>) -> Markup {
    html! { li { (request.param("title").unwrap_or_default()) } }
}

fn main() -> std::io::Result<()> {
    let catalogue = Catalogue::new()
        .shell(shell)
        .fixture(Fixture::fragment("todos", "Todo list", todo_list).group("Todos"))
        .fixture(Fixture::fragment("todos-empty", "No todos", empty_list).group("Todos"))
        .mock(Method::Post, "/todos", add_todo);
    if let Err(errors) = catalogue.validate() {
        for error in errors {
            eprintln!("{error}");
        }
        std::process::exit(1);
    }
    let mut preview = Preview::new(catalogue);
    if let Some(dir) = std::env::args_os().nth(1) {
        preview = preview.static_dir(dir);
    }
    let server = preview.bind("127.0.0.1:7878")?;
    println!("Preview at http://{}/", server.local_addr()?);
    server.run()
}
