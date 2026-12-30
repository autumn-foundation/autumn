//! The task list as a model would write it: a Constela document, lowered to
//! an autumn-view tree.
//!
//! [`SOURCE`] stands in for a document a language model returned. The server
//! never runs it. It evaluates it against state built from the app's own
//! [`Tasks`], lowers the result with `autumn_view::constela`, and serves the
//! lowered `View` like any other screen: HTML to a browser, JSON to a native
//! client, a headless `Screen` in tests.
//!
//! The document reaches the app's actions only through [`actions`]: its
//! `toggle` runs [`TaskAction::Toggle`], its `clearDone` runs
//! [`TaskAction::ClearDone`], and its form runs [`TaskAction::Add`] with the
//! title a person types. It also declares `delete`, which is not
//! offered, so a document that binds it does not lower, and the action route
//! refuses `task.delete` with `403`. The task summary is the app's own view,
//! reached through the `task-summary` host.

use std::sync::LazyLock;

use autumn_view::constela::{Allowlist, ConfigError, LowerError, Lowering, Offer};
use autumn_view::{Effect, Key, View, region};
use autumn_web::constela::{ConstelaError, Document, EvaluatedUi, Limits, RenderContext};
use autumn_web::{AutumnError, AutumnResult};
use serde_json::{Map, Value, json};
use view_tasks::{TITLE, TaskAction, Tasks, Viewer, summary, title_fault};

/// The page that shows the generated screen.
pub const GENERATED_PATH: &str = "/generated";

/// The path the generated screen's buttons post to.
pub const GENERATED_ACTION_PATH: &str = "/generated/action";

/// The region the app wraps the lowered view in. An action answers by
/// replacing it whole.
pub const REGION: &str = "generated";

/// The key of the document's form: `new-task` under the lowering's prefix.
pub const FORM: &str = "gen-new-task";

/// The document, as a model would return it.
pub const SOURCE: &str = include_str!("generated.json");

/// The document, parsed and validated once.
static DOCUMENT: LazyLock<Result<Document, ConstelaError>> =
    LazyLock::new(|| Document::parse(SOURCE, &Limits::default()));

/// The offers, built once.
static ACTIONS: LazyLock<Result<Allowlist<TaskAction>, ConfigError>> = LazyLock::new(allowlist);

/// The actions the generated screen may offer.
///
/// # Errors
///
/// [`ConfigError`] only if an offer is written wrong, which the tests rule
/// out.
pub fn allowlist() -> Result<Allowlist<TaskAction>, ConfigError> {
    Allowlist::new()
        .offer(Offer::new("toggle", TaskAction::TOGGLE)?)?
        .offer(
            Offer::new("clearDone", TaskAction::CLEAR_DONE)?
                .variant(autumn_view::Variant::Secondary),
        )?
        .offer(Offer::new("add", TaskAction::ADD)?.input(TITLE, "Water the plants")?)
}

/// The offers, for the action route.
///
/// # Errors
///
/// A `500` if they failed to build.
pub fn actions() -> AutumnResult<&'static Allowlist<TaskAction>> {
    ACTIONS.as_ref().map_err(internal)
}

/// The parsed document.
///
/// # Errors
///
/// A `500` if [`SOURCE`] does not parse, which the tests rule out.
pub fn document() -> AutumnResult<&'static Document> {
    DOCUMENT.as_ref().map_err(internal)
}

/// The lowering for one render: the offers, and the app's `task-summary` host
/// showing `tasks`.
///
/// # Errors
///
/// [`ConfigError`] only if the host is registered wrong.
pub fn lowering<'a>(
    actions: &'a Allowlist<TaskAction>,
    tasks: &'a Tasks,
) -> Result<Lowering<'a, TaskAction>, ConfigError> {
    Lowering::new(actions).host("task-summary", move |_| Ok(summary(tasks)))
}

/// What the new-task form shows: a title the server refused, and why. Empty
/// for a fresh form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    /// The title as typed.
    pub title: String,
    /// Why it was refused.
    pub error: Option<&'static str>,
}

impl Draft {
    /// What the form shows after `action`.
    #[must_use]
    pub fn after(action: &TaskAction) -> Self {
        match action {
            TaskAction::Add(title) => title_fault(title).map_or_else(Self::default, |fault| Self {
                title: title.clone(),
                error: Some(fault),
            }),
            _ => Self::default(),
        }
    }
}

/// The state the document renders against, built from the app's store.
#[must_use]
pub fn state(tasks: &Tasks, viewer: Viewer, draft: &Draft) -> Map<String, Value> {
    let list: Vec<Value> = tasks
        .all()
        .iter()
        .map(|task| json!({ "id": task.id, "title": task.title, "done": task.done }))
        .collect();
    let mut state = Map::new();
    state.insert("tasks".into(), Value::Array(list));
    state.insert("hasTasks".into(), Value::Bool(!tasks.all().is_empty()));
    state.insert("openCount".into(), json!(tasks.open_count()));
    state.insert("doneCount".into(), json!(tasks.done_count()));
    state.insert("newTitle".into(), json!(draft.title));
    state.insert(
        "newTitleError".into(),
        json!(draft.error.unwrap_or_default()),
    );
    // The app decides what the viewer may do; the document only reads it.
    let editor = viewer == Viewer::Editor;
    state.insert(
        "canClear".into(),
        Value::Bool(editor && tasks.done_count() > 0),
    );
    state.insert("readOnly".into(), Value::Bool(!editor));
    state
}

/// Evaluate `document` against the store.
///
/// # Errors
///
/// [`ConstelaError`] when the document fails to evaluate.
pub fn evaluate(
    document: &Document,
    tasks: &Tasks,
    viewer: Viewer,
    draft: &Draft,
) -> Result<EvaluatedUi, ConstelaError> {
    document.evaluate(&RenderContext {
        state: state(tasks, viewer, draft),
        ..RenderContext::default()
    })
}

/// Lower `document` for the store: the view inside [`REGION`].
///
/// # Errors
///
/// [`ConstelaError`] (a `422`) when the document fails to evaluate or to
/// lower. A `500` if the lowering is set up wrong.
pub fn lower(
    document: &Document,
    tasks: &Tasks,
    viewer: Viewer,
    draft: &Draft,
) -> AutumnResult<View> {
    let actions = actions()?;
    let ui = evaluate(document, tasks, viewer, draft)?;
    let lowered: Result<View, LowerError> = lowering(actions, tasks).map_err(internal)?.lower(&ui);
    Ok(lowered.map_err(ConstelaError::from)?)
}

/// The generated screen: the lowered document inside the app's own
/// [`REGION`].
///
/// # Errors
///
/// As [`lower`].
pub fn page(tasks: &Tasks, viewer: Viewer) -> AutumnResult<View> {
    Ok(region(
        region_key()?,
        lower(document()?, tasks, viewer, &Draft::default())?,
    ))
}

/// The key of [`REGION`].
///
/// # Errors
///
/// A `500` if the constant is not a key, which the tests rule out.
pub fn region_key() -> AutumnResult<Key> {
    Key::new(REGION).map_err(internal)
}

/// The effect that puts the focus in the form's input.
///
/// # Errors
///
/// A `500` if a constant is not a key, which the tests rule out.
pub fn focus_title() -> AutumnResult<Effect> {
    Ok(Effect::Focus {
        form: Key::new(FORM).map_err(internal)?,
        input: Key::new(TITLE).map_err(internal)?,
    })
}

fn internal(err: impl std::fmt::Display) -> AutumnError {
    AutumnError::internal_server_error_msg(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use autumn_view::Action;
    use autumn_view::constela::{check, codes};
    use autumn_view::headless::Screen;
    use autumn_view::html::{HtmlOptions, render};
    use autumn_web::reexports::http::StatusCode;

    fn seed_page(viewer: Viewer) -> View {
        page(&Tasks::seed(), viewer).expect("the generated page lowers")
    }

    #[test]
    fn the_generated_page_lowers_portably() {
        let view = seed_page(Viewer::Editor);
        assert!(view.is_portable());
        assert_eq!(view.check(), Ok(()));
        let empty = page(&Tasks::new(), Viewer::Editor).expect("lowers");
        Screen::new(empty)
            .expect("valid")
            .assert_visible("Nothing is left to do.");
    }

    #[test]
    fn the_generated_page_passes_check() {
        let actions = allowlist().expect("offers");
        let tasks = Tasks::seed();
        let lowering = lowering(&actions, &tasks).expect("lowering");
        assert_eq!(check(document().expect("parses"), &lowering), Ok(()));
    }

    #[test]
    fn the_generated_page_shows_every_task_headless() {
        let screen = Screen::new(seed_page(Viewer::Editor)).expect("valid");
        screen.assert_visible("Tasks (generated)");
        screen.assert_visible("3 of 4 open");
        for task in Tasks::seed().all() {
            screen.assert_visible(&task.title);
        }
        screen.assert_visible("Mark “Write the ADR” not done");
        screen.assert_visible("Mark “Draw it natively” done");
    }

    #[test]
    fn a_generated_button_decodes_to_toggle() {
        let screen = Screen::new(seed_page(Viewer::Editor)).expect("valid");
        let action = screen.click("Mark “Build the headless renderer” done");
        assert_eq!(action, TaskAction::Toggle(2).to_ref());
        assert_eq!(
            actions().expect("offers").decode(&action),
            Ok(TaskAction::Toggle(2))
        );
        let clear = screen.click("Clear done");
        assert_eq!(clear, TaskAction::ClearDone.to_ref());
    }

    #[test]
    fn the_figures_and_the_table_show_the_store() {
        let tasks = Tasks::seed();
        let view = seed_page(Viewer::Editor);
        let (mut stats, mut rows, mut closed) = (Vec::new(), Vec::new(), 0);
        view.walk(&mut |node| match node {
            View::Stat { label, value } => stats.push((label.clone(), value.clone())),
            View::Table { rows: drawn, .. } => {
                rows.extend(drawn.iter().map(|row| row.cells.clone()));
            }
            View::Details { .. } => closed += 1,
            _ => {}
        });
        assert_eq!(
            stats,
            [
                ("Open".to_owned(), tasks.open_count().to_string()),
                ("Done".to_owned(), tasks.done_count().to_string()),
            ]
        );
        let expected: Vec<Vec<View>> = tasks
            .all()
            .iter()
            .map(|task| {
                let shown = if task.done {
                    autumn_view::muted("Done")
                } else {
                    autumn_view::strong("Open")
                };
                vec![autumn_view::text(&task.title), shown]
            })
            .collect();
        assert_eq!(rows, expected);
        assert_eq!(closed, 1);
    }

    #[test]
    fn the_form_sends_the_typed_title() {
        let mut screen = Screen::new(seed_page(Viewer::Editor)).expect("valid");
        screen.fill("New task", " Water the plants ");
        let action = screen.click("Add task");
        assert_eq!(
            actions().expect("offers").decode(&action),
            Ok(TaskAction::Add(" Water the plants ".into()))
        );
    }

    #[test]
    fn a_refused_title_comes_back_with_the_reason() {
        let draft = Draft::after(&TaskAction::Add(" ".into()));
        let fault = draft.error.expect("a blank title is refused");
        let view = lower(
            document().expect("parses"),
            &Tasks::seed(),
            Viewer::Editor,
            &draft,
        )
        .expect("lowers");
        let form = view.form(&Key::new(FORM).expect("key")).expect("the form");
        let mut shown = false;
        form.walk(&mut |node| {
            if let View::Input { value, error, .. } = node {
                shown = value == " " && error.as_deref() == Some(fault);
            }
        });
        assert!(shown, "{form:?}");
        assert_eq!(
            Draft::after(&TaskAction::Add("Read".into())),
            Draft::default()
        );
    }

    #[test]
    fn the_task_summary_host_is_the_apps_view() {
        let tasks = Tasks::seed();
        let lowered = lower(
            document().expect("parses"),
            &tasks,
            Viewer::Editor,
            &Draft::default(),
        )
        .expect("lowers");
        let mut found = false;
        lowered.walk(&mut |node| found |= *node == summary(&tasks));
        assert!(found, "{lowered:?}");
    }

    #[test]
    fn the_page_renders_through_autumn_ui_with_no_constela_attributes() {
        let html = render(
            &seed_page(Viewer::Editor),
            &HtmlOptions {
                action_path: GENERATED_ACTION_PATH,
            },
        )
        .expect("renders")
        .into_string();
        assert!(html.contains(r#"id="view-region-generated""#), "{html}");
        assert!(html.contains(r#"hx-post="/generated/action""#), "{html}");
        assert!(html.contains(r#"id="view-list-gen-tasks""#), "{html}");
        assert!(!html.contains("data-constela"), "{html}");
        assert!(!html.contains("data-view"), "{html}");
    }

    #[test]
    fn a_document_offering_delete_is_a_422_action_not_allowed() {
        // The same document, with a delete button beside each toggle.
        let mut source: Value = serde_json::from_str(SOURCE).expect("json");
        let row = &mut source["view"]["children"][4]["children"][0]["then"]["children"][0]["body"]
            ["children"][0]["children"];
        let delete = json!({
            "kind": "element", "tag": "button",
            "props": { "onClick": { "event": "click", "action": "delete",
                                    "payload": { "id": { "expr": "get", "base": { "expr": "var", "name": "task" }, "path": "id" } } } },
            "children": [{ "kind": "text", "value": { "expr": "lit", "value": "Delete" } }]
        });
        row.as_array_mut().expect("row children").push(delete);
        let document = Document::parse(&source.to_string(), &Limits::default()).expect("valid");

        let err = lower(&document, &Tasks::seed(), Viewer::Editor, &Draft::default())
            .expect_err("not offered");
        assert_eq!(err.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let actions = allowlist().expect("offers");
        let tasks = Tasks::seed();
        let lowering = lowering(&actions, &tasks).expect("lowering");
        let found = check(&document, &lowering).expect_err("check sees it");
        assert_eq!(found.code(), codes::ACTION_NOT_ALLOWED);
        assert!(
            found.diagnostics()[0]
                .path
                .ends_with(".props.onClick.action"),
            "{found}"
        );
    }

    #[test]
    fn read_only_buttons_are_disabled() {
        let view = seed_page(Viewer::ReadOnly);
        let mut buttons = 0;
        view.walk(&mut |node| {
            if let View::Button { disabled, .. } = node {
                buttons += 1;
                assert!(*disabled, "{node:?}");
            }
        });
        assert_eq!(buttons, 5, "four toggles and Clear done");
        assert!(Screen::new(view).expect("valid").controls().is_empty());
        let editor = Screen::new(seed_page(Viewer::Editor)).expect("valid");
        assert_eq!(editor.controls().len(), 6, "those and the form's submit");
    }

    #[test]
    fn only_the_offered_actions_reach_the_route() {
        let actions = actions().expect("offers");
        assert_eq!(
            actions.document_actions().collect::<Vec<_>>(),
            ["add", "clearDone", "toggle"]
        );
        assert!(!actions.permits(&TaskAction::Delete(1).to_ref()));
        assert_eq!(
            region_key().map(|k| k.to_string()).ok(),
            Some(REGION.to_owned())
        );
    }
}
