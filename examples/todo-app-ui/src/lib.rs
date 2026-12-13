//! The todo list markup, with no database and no app build.
//!
//! A handler loads the todos, builds [`TodoView`]s and calls [`todo_list`].
//! A fixture builds the same views by hand, so each state is one fixture.
//! `autumn dev --ui` in `examples/todo-app` serves them with real htmx.

use autumn_ui::fixture::{Catalogue, Fixture, Method, MockRequest};
use autumn_ui::preview::WIDGETS_CSS_PATH;
use autumn_ui::{AssetUrls, Document, scripts};
use maud::{Markup, html};

/// One todo, as the markup needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoView {
    /// The row id.
    pub id: i64,
    /// The title.
    pub title: String,
    /// Whether it is done.
    pub completed: bool,
}

impl TodoView {
    fn new(id: i64, title: &str, completed: bool) -> Self {
        Self {
            id,
            title: title.to_owned(),
            completed,
        }
    }
}

/// The app's layout. Every fragment fixture is shown in it.
#[must_use]
pub fn shell(title: &str, body: Markup) -> Document {
    Document::new(title, body)
        .stylesheet(WIDGETS_CSS_PATH)
        .stylesheet("/static/css/autumn.css")
        .deferred_script(scripts::HTMX_JS_PATH)
}

/// One row: a toggle button and the title.
#[must_use]
pub fn todo_item(todo: &TodoView) -> Markup {
    let label = if todo.completed {
        format!("Mark \"{}\" as not done", todo.title)
    } else {
        format!("Mark \"{}\" as done", todo.title)
    };
    html! {
        li id=(format!("todo-{}", todo.id)) class="todo" {
            button hx-post=(format!("/todos/{}/toggle", todo.id))
                hx-target=(format!("#todo-{}", todo.id))
                hx-swap="outerHTML"
                aria-label=(label)
                aria-pressed=(todo.completed) {
                @if todo.completed { "\u{2713}" }
            }
            @if todo.completed { s { (todo.title) } } @else { span { (todo.title) } }
        }
    }
}

/// The form and the list. An empty list says so.
#[must_use]
pub fn todo_list(todos: &[TodoView]) -> Markup {
    html! {
        main {
            h1 { "Todos" }
            form hx-post="/todos" hx-target="#todos" hx-swap="beforeend" {
                label for="title" { "New todo" }
                input id="title" name="title" required;
                button { "Add" }
            }
            ul id="todos" {
                @for todo in todos { (todo_item(todo)) }
            }
            @if todos.is_empty() { p { "Nothing to do." } }
        }
    }
}

fn some_todos(_: &dyn AssetUrls) -> Markup {
    todo_list(&[
        TodoView::new(1, "Water the plants", false),
        TodoView::new(2, "Write the release notes", true),
    ])
}

fn no_todos(_: &dyn AssetUrls) -> Markup {
    todo_list(&[])
}

fn long_title(_: &dyn AssetUrls) -> Markup {
    todo_list(&[TodoView::new(
        1,
        &"A very long todo title ".repeat(12),
        false,
    )])
}

fn add(request: &MockRequest<'_>) -> Markup {
    todo_item(&TodoView::new(
        99,
        &request.param("title").unwrap_or_default(),
        false,
    ))
}

fn toggle(request: &MockRequest<'_>) -> Markup {
    let id = request
        .path_param("id")
        .and_then(|id| id.parse().ok())
        .unwrap_or_default();
    todo_item(&TodoView::new(id, "Toggled todo", true))
}

/// Every fixture and mock route of this crate.
#[must_use]
pub fn catalogue() -> Catalogue {
    Catalogue::new()
        .shell(shell)
        .fixture(Fixture::fragment("todos", "Some todos", some_todos).group("Todos"))
        .fixture(Fixture::fragment("todos-empty", "No todos", no_todos).group("Todos"))
        .fixture(Fixture::fragment("todos-long", "Long title", long_title).group("Todos"))
        .mock(Method::Post, "/todos", add)
        .mock(Method::Post, "/todos/{id}/toggle", toggle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use autumn_ui::preview::{Preview, Request};

    #[test]
    fn the_catalogue_is_valid() {
        assert!(catalogue().validate().is_ok());
    }

    #[test]
    fn every_fixture_renders_with_the_shell() {
        let preview = Preview::new(catalogue());
        for id in ["todos", "todos-empty", "todos-long"] {
            let response =
                preview.handle(&Request::new("GET", &format!("/_autumn/ui/fixtures/{id}")));
            assert_eq!(response.status, 200, "{id}");
            assert!(response.text().contains("/static/css/autumn.css"), "{id}");
        }
    }

    #[test]
    fn the_mocks_answer_the_list_htmx_requests() {
        let preview = Preview::new(catalogue());
        let added = preview.handle(
            &Request::new("POST", "/todos")
                .header("content-type", "application/x-www-form-urlencoded")
                .body("title=Buy+milk"),
        );
        assert!(added.text().contains("Buy milk"), "{}", added.text());
        let toggled = preview.handle(&Request::new("POST", "/todos/7/toggle"));
        assert!(
            toggled.text().contains(r#"id="todo-7""#),
            "{}",
            toggled.text()
        );
        assert!(toggled.text().contains(r#"aria-pressed="true""#));
    }

    #[test]
    fn an_empty_list_says_so() {
        assert!(todo_list(&[]).into_string().contains("Nothing to do."));
        assert!(
            !some_todos(&autumn_ui::Unhashed)
                .into_string()
                .contains("Nothing to do.")
        );
    }
}
