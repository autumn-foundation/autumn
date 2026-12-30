//! A task list written once as an autumn-view tree.
//!
//! [`page`] describes the screen and [`handle`] runs an action against the
//! store. Neither knows its target: the web server renders the tree as HTML,
//! the headless tests read it with `autumn_view::headless::Screen`, and the
//! native client draws it from JSON. This crate depends on the autumn-view
//! core alone, so it builds without the web stack.
//!
//! ```
//! use autumn_view::Action;
//! use autumn_view::headless::Screen;
//! use view_tasks::{TaskAction, Tasks, Viewer, handle, page};
//!
//! let mut tasks = Tasks::seed();
//! let mut screen = Screen::new(page(&tasks, Viewer::Editor))?;
//! let action = TaskAction::from_ref(&screen.click("Delete “Write the ADR”"))?;
//! screen.apply(&handle(&mut tasks, Viewer::Editor, action)?)?;
//! screen.assert_absent("Write the ADR");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]

use std::fmt;

use autumn_view::{
    Action, ActionError, ActionOutcome, ActionRef, Effect, Item, Key, Level, Space, Variant, View,
    button, card, empty, form, heading, input, item, list, muted, region, row, stack, submit, text,
};

/// The region that shows how many tasks are open.
pub const SUMMARY: &str = "summary";

/// The region that shows the tasks, or the empty state.
pub const TASK_LIST: &str = "task-list";

/// The region that holds the "Clear done" button. It is a region so an action
/// can enable or disable the button as tasks are done and undone.
pub const CLEAR_DONE: &str = "clear-done";

/// The region that holds the form for a new task, and the form's own key.
pub const NEW_TASK: &str = "new-task";

/// The new-task form's one input. [`TaskAction::Add`] reads it.
pub const TITLE: &str = "title";

/// The region that holds the "Import tasks" button, or says that an import
/// runs.
pub const IMPORT: &str = "import";

/// The most characters a new task's title may have.
pub const MAX_TITLE_CHARS: usize = 120;

/// The tasks an import brings, a stand-in for a slow service.
pub const IMPORTED: [&str; 2] = ["Read the GPUI book", "Port one real screen"];

/// The list of tasks inside [`TASK_LIST`].
pub const TASKS: &str = "tasks";

/// One task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    /// Its id, unique in its [`Tasks`].
    pub id: u32,
    /// What to do.
    pub title: String,
    /// Whether it is done.
    pub done: bool,
}

/// The task store: the tasks in order, and the id the next task gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tasks {
    tasks: Vec<Task>,
    next_id: u32,
}

impl Default for Tasks {
    fn default() -> Self {
        Self::new()
    }
}

impl Tasks {
    /// A store with no tasks. The first task gets id 1.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            tasks: Vec::new(),
            next_id: 1,
        }
    }

    /// A store with these tasks, in order, numbered from 1.
    #[must_use]
    pub fn with<S: Into<String>>(tasks: impl IntoIterator<Item = (S, bool)>) -> Self {
        let mut store = Self::new();
        for (title, done) in tasks {
            let id = store.add(title);
            if done {
                store.set_done(id, true);
            }
        }
        store
    }

    /// Four tasks, one of them done.
    #[must_use]
    pub fn seed() -> Self {
        Self::with([
            ("Write the ADR", true),
            ("Build the headless renderer", false),
            ("Render through autumn-ui", false),
            ("Draw it natively", false),
        ])
    }

    /// Add an open task. Returns its id.
    pub fn add(&mut self, title: impl Into<String>) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.tasks.push(Task {
            id,
            title: title.into(),
            done: false,
        });
        id
    }

    /// Every task, in order.
    #[must_use]
    pub fn all(&self) -> &[Task] {
        &self.tasks
    }

    /// How many tasks are not done.
    #[must_use]
    pub fn open_count(&self) -> usize {
        self.tasks.iter().filter(|t| !t.done).count()
    }

    /// How many tasks are done.
    #[must_use]
    pub fn done_count(&self) -> usize {
        self.tasks.len() - self.open_count()
    }

    fn set_done(&mut self, id: u32, done: bool) -> bool {
        self.tasks
            .iter_mut()
            .find(|t| t.id == id)
            .map(|t| t.done = done)
            .is_some()
    }

    fn toggle(&mut self, id: u32) -> Result<(), TaskError> {
        let task = self
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or(TaskError::NotFound(id))?;
        task.done = !task.done;
        Ok(())
    }

    fn delete(&mut self, id: u32) -> Result<(), TaskError> {
        let at = self
            .tasks
            .iter()
            .position(|t| t.id == id)
            .ok_or(TaskError::NotFound(id))?;
        self.tasks.remove(at);
        Ok(())
    }

    /// Add each of [`IMPORTED`] that is not on the list yet. A client may run
    /// an action twice, so a second import adds nothing.
    fn import(&mut self) {
        for title in IMPORTED {
            if !self.tasks.iter().any(|t| t.title == title) {
                self.add(title);
            }
        }
    }

    fn clear_done(&mut self) {
        self.tasks.retain(|t| !t.done);
    }
}

/// Who is looking at the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Viewer {
    /// Can toggle, delete and clear tasks.
    Editor,
    /// Can read the list only.
    ReadOnly,
}

/// What a button or a form on the screen asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskAction {
    /// Mark a task done, or not done.
    Toggle(u32),
    /// Delete a task.
    Delete(u32),
    /// Delete every done task.
    ClearDone,
    /// Add a task with the title the user typed.
    Add(String),
    /// Start an import. It answers at once, and stops there.
    Import,
    /// The rest of an import: the slow part, which the client runs once it
    /// shows that the import is under way.
    FinishImport,
}

impl TaskAction {
    /// The name of [`TaskAction::Toggle`] on the wire.
    pub const TOGGLE: &'static str = "task.toggle";
    /// The name of [`TaskAction::Delete`] on the wire.
    pub const DELETE: &'static str = "task.delete";
    /// The name of [`TaskAction::ClearDone`] on the wire.
    pub const CLEAR_DONE: &'static str = "task.clear-done";
    /// The name of [`TaskAction::Add`] on the wire.
    pub const ADD: &'static str = "task.add";
    /// The name of [`TaskAction::Import`] on the wire.
    pub const IMPORT: &'static str = "task.import";
    /// The name of [`TaskAction::FinishImport`] on the wire.
    pub const FINISH_IMPORT: &'static str = "task.finish-import";
}

impl Action for TaskAction {
    fn to_ref(&self) -> ActionRef {
        match self {
            Self::Toggle(id) => encode(Self::TOGGLE, Some(("id", &id.to_string()))),
            Self::Delete(id) => encode(Self::DELETE, Some(("id", &id.to_string()))),
            Self::ClearDone => encode(Self::CLEAR_DONE, None),
            Self::Add(title) => encode(Self::ADD, Some((TITLE, title))),
            Self::Import => encode(Self::IMPORT, None),
            Self::FinishImport => encode(Self::FINISH_IMPORT, None),
        }
    }

    fn from_ref(action: &ActionRef) -> Result<Self, ActionError> {
        match action.name() {
            Self::TOGGLE => Ok(Self::Toggle(ActionError::parse_field(action, "id")?)),
            Self::DELETE => Ok(Self::Delete(ActionError::parse_field(action, "id")?)),
            Self::CLEAR_DONE => Ok(Self::ClearDone),
            Self::ADD => Ok(Self::Add(ActionError::parse_field(action, TITLE)?)),
            Self::IMPORT => Ok(Self::Import),
            Self::FINISH_IMPORT => Ok(Self::FinishImport),
            _ => Err(ActionError::unknown(action)),
        }
    }
}

/// Encode an action with a constant name and at most one field.
///
/// # Panics
///
/// When a title is over `autumn_view::action::MAX_VALUE_LEN` bytes. The app
/// never encodes one: the form sends the title as its own input, and a
/// decoded title is within the limit. The names are constants that satisfy
/// `ActionRef`'s rules, and an id is decimal digits. `Action::to_ref` cannot
/// return an error, so this is the one place the example panics on a broken
/// invariant.
fn encode(name: &'static str, field: Option<(&'static str, &str)>) -> ActionRef {
    let action = ActionRef::new(name);
    let action = match field {
        Some((field, value)) => action.and_then(|a| a.with(field, value)),
        None => action,
    };
    action.unwrap_or_else(|err| unreachable!("action {name} does not encode: {err}"))
}

/// A key from a constant name or a task id.
///
/// # Panics
///
/// Never in practice: the names are constants in the key alphabet, and an id
/// is decimal digits. Every fixture renders in the tests. `page` returns a
/// `View`, not a `Result`, so this is the other place the example panics on a
/// broken invariant.
fn key(name: &str) -> Key {
    Key::new(name).unwrap_or_else(|err| unreachable!("key {name:?} is invalid: {err}"))
}

/// Why an action was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskError {
    /// The viewer may only read the list.
    ReadOnly,
    /// No task has this id.
    NotFound(u32),
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReadOnly => f.write_str("this viewer may not change tasks"),
            Self::NotFound(id) => write!(f, "no task has id {id}"),
        }
    }
}

impl std::error::Error for TaskError {}

/// The whole screen.
///
/// A title, the open count, and a card of tasks. An editor gets a form to add
/// a task, a button per task to toggle it and one to delete it, a "Clear
/// done" button that is disabled when nothing is done, and an "Import tasks"
/// button. A read-only viewer gets the text alone.
#[must_use]
pub fn page(tasks: &Tasks, viewer: Viewer) -> View {
    let mut today = card()
        .title("Today")
        .child(region(key(TASK_LIST), task_list(tasks, viewer)));
    if viewer == Viewer::Editor {
        today = today
            .footer(region(key(CLEAR_DONE), clear_done(tasks)))
            .footer(region(key(IMPORT), import_button()));
    }
    let mut children = vec![
        heading(Level::H1, "Tasks"),
        region(key(SUMMARY), summary(tasks)),
    ];
    if viewer == Viewer::Editor {
        children.push(region(key(NEW_TASK), new_task("", None)));
    }
    children.push(today.into());
    stack(Space::Lg, children)
}

/// What the [`NEW_TASK`] region shows: the form, with the title typed so far
/// and why it was refused.
#[must_use]
pub fn new_task(title: &str, error: Option<&str>) -> View {
    let mut field = input(key(TITLE), "New task").value(title);
    if let Some(error) = error {
        field = field.error(error);
    }
    form(
        key(NEW_TASK),
        // The input adds the title, so the action itself has no field.
        encode(TaskAction::ADD, None),
        row(Space::Sm, [field.into(), submit("Add task").into()]),
    )
}

/// What the [`IMPORT`] region shows when no import runs.
#[must_use]
pub fn import_button() -> View {
    button("Import tasks", TaskAction::Import.to_ref())
        .variant(Variant::Secondary)
        .into()
}

/// What the [`SUMMARY`] region shows.
#[must_use]
pub fn summary(tasks: &Tasks) -> View {
    muted(format!(
        "{} of {} open",
        tasks.open_count(),
        tasks.all().len()
    ))
}

/// What the [`TASK_LIST`] region shows: the tasks, or an empty state.
#[must_use]
pub fn task_list(tasks: &Tasks, viewer: Viewer) -> View {
    if tasks.all().is_empty() {
        return empty("No tasks", "Nothing is left to do.");
    }
    list(
        key(TASKS),
        tasks.all().iter().map(|task| task_item(task, viewer)),
    )
}

/// What the [`CLEAR_DONE`] region shows.
#[must_use]
pub fn clear_done(tasks: &Tasks) -> View {
    button("Clear done", TaskAction::ClearDone.to_ref())
        .variant(Variant::Secondary)
        .disabled(tasks.done_count() == 0)
        .into()
}

fn task_item(task: &Task, viewer: Viewer) -> Item {
    let title = if task.done {
        muted(task.title.clone())
    } else {
        text(task.title.clone())
    };
    let mut children = vec![title];
    if viewer == Viewer::Editor {
        // Each label names its task, so a screen reader and a test can tell
        // the buttons of one row from those of the next.
        let toggle = if task.done {
            format!("Mark “{}” not done", task.title)
        } else {
            format!("Mark “{}” done", task.title)
        };
        children.push(
            button(toggle, TaskAction::Toggle(task.id).to_ref())
                .variant(Variant::Ghost)
                .into(),
        );
        children.push(
            button(
                format!("Delete “{}”", task.title),
                TaskAction::Delete(task.id).to_ref(),
            )
            .variant(Variant::Destructive)
            .into(),
        );
    }
    item(key(&task.id.to_string()), row(Space::Sm, children))
}

/// Why a title is refused, if it is.
#[must_use]
pub fn title_fault(title: &str) -> Option<&'static str> {
    if autumn_view::is_blank(title) {
        Some("Enter what to do.")
    } else if title.chars().count() > MAX_TITLE_CHARS {
        Some("Use at most 120 characters.")
    } else {
        None
    }
}

/// Run an action.
///
/// A change to the tasks replaces [`SUMMARY`], [`TASK_LIST`] and
/// [`CLEAR_DONE`], since every one can change the count, the list and
/// whether anything is done. [`TaskAction::Add`] also replaces [`NEW_TASK`]:
/// with an empty form, or, for a title it refuses, with the title and the
/// reason and nothing else changed. Both put the focus back in the input.
///
/// [`TaskAction::Import`] changes no task. It shows that an import is under
/// way in [`IMPORT`] and leaves [`TaskAction::FinishImport`] pending.
///
/// # Errors
///
/// [`TaskError::ReadOnly`] for a read-only viewer, before anything changes.
/// [`TaskError::NotFound`] when no task has the action's id.
pub fn handle(
    tasks: &mut Tasks,
    viewer: Viewer,
    action: TaskAction,
) -> Result<ActionOutcome, TaskError> {
    if viewer == Viewer::ReadOnly {
        return Err(TaskError::ReadOnly);
    }
    let focus_title = || Effect::Focus {
        form: key(NEW_TASK),
        input: key(TITLE),
    };
    let mut outcome = ActionOutcome::new();
    match action {
        TaskAction::Toggle(id) => tasks.toggle(id)?,
        TaskAction::Delete(id) => tasks.delete(id)?,
        TaskAction::ClearDone => tasks.clear_done(),
        TaskAction::Add(title) => {
            if let Some(fault) = title_fault(&title) {
                return Ok(outcome
                    .replace(key(NEW_TASK), new_task(&title, Some(fault)))
                    .effect(focus_title()));
            }
            tasks.add(title.trim());
            outcome = outcome
                .replace(key(NEW_TASK), new_task("", None))
                .effect(focus_title());
        }
        TaskAction::Import => {
            return Ok(outcome
                .replace(key(IMPORT), muted("Importing…"))
                .load(TaskAction::FinishImport.to_ref()));
        }
        TaskAction::FinishImport => {
            tasks.import();
            outcome = outcome.replace(key(IMPORT), import_button());
        }
    }
    Ok(outcome
        .replace(key(SUMMARY), summary(tasks))
        .replace(key(TASK_LIST), task_list(tasks, viewer))
        .replace(key(CLEAR_DONE), clear_done(tasks)))
}

/// Named states of the screen, for tests, previews and a native client.
pub mod fixtures {
    use super::{Tasks, Viewer};

    /// Every fixture name, in order.
    pub const NAMES: [&str; 4] = ["some", "empty", "all-done", "read-only"];

    /// Every fixture: its name, its tasks and its viewer.
    #[must_use]
    pub fn all() -> Vec<(&'static str, Tasks, Viewer)> {
        NAMES
            .iter()
            .filter_map(|name| get(name).map(|(tasks, viewer)| (*name, tasks, viewer)))
            .collect()
    }

    /// The fixture named `name`.
    #[must_use]
    pub fn get(name: &str) -> Option<(Tasks, Viewer)> {
        match name {
            "some" => Some((Tasks::seed(), Viewer::Editor)),
            "empty" => Some((Tasks::new(), Viewer::Editor)),
            "all-done" => Some((
                Tasks::with([("Write the ADR", true), ("Ship the spike", true)]),
                Viewer::Editor,
            )),
            "read-only" => Some((Tasks::seed(), Viewer::ReadOnly)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_round_trip() {
        for action in [
            TaskAction::Toggle(1),
            TaskAction::Delete(u32::MAX),
            TaskAction::ClearDone,
            TaskAction::Add("Water “the” plants".into()),
            TaskAction::Import,
            TaskAction::FinishImport,
        ] {
            assert_eq!(TaskAction::from_ref(&action.to_ref()), Ok(action));
        }
    }

    #[test]
    fn the_length_message_names_the_limit() {
        let long = "x".repeat(MAX_TITLE_CHARS + 1);
        let fault = title_fault(&long).expect("too long");
        assert!(fault.contains(&MAX_TITLE_CHARS.to_string()), "{fault}");
        assert_eq!(title_fault(&long[1..]), None);
    }

    #[test]
    fn seed_has_four_tasks_one_done() {
        let tasks = Tasks::seed();
        assert_eq!(tasks.all().len(), 4);
        assert_eq!(tasks.done_count(), 1);
        let ids: Vec<u32> = tasks.all().iter().map(|t| t.id).collect();
        assert_eq!(ids, [1, 2, 3, 4]);
    }

    #[test]
    fn ids_are_not_reused_after_a_delete() {
        let mut tasks = Tasks::seed();
        assert_eq!(tasks.delete(4), Ok(()));
        assert_eq!(tasks.add("Again"), 5);
    }

    #[test]
    fn every_fixture_is_listed_and_unknown_names_are_not() {
        assert_eq!(fixtures::all().len(), fixtures::NAMES.len());
        assert_eq!(fixtures::get("nope"), None);
    }
}
