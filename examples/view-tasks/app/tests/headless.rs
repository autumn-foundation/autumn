//! The task list, driven with no browser and no window.

use autumn_view::headless::Screen;
use autumn_view::{Action, ActionError, ActionRef, Effect, Key};
use view_tasks::{
    CLEAR_DONE, IMPORT, IMPORTED, NEW_TASK, SUMMARY, TASK_LIST, TITLE, TaskAction, TaskError,
    Tasks, Viewer, fixtures, handle, page,
};

fn key(name: &str) -> Key {
    Key::new(name).expect("test key")
}

fn screen(tasks: &Tasks, viewer: Viewer) -> Screen {
    Screen::new(page(tasks, viewer)).expect("the page passes its checks")
}

/// Click `label`, decode the action as a server would, run it, and apply the
/// outcome to the screen.
fn press(screen: &mut Screen, tasks: &mut Tasks, label: &str) {
    let action = TaskAction::from_ref(&screen.click(label)).expect("a page action decodes");
    let outcome = handle(tasks, Viewer::Editor, action).expect("the action runs");
    screen.apply(&outcome).expect("the outcome applies");
    assert_eq!(
        screen.view(),
        &page(tasks, Viewer::Editor),
        "the patched screen equals a fresh render"
    );
}

#[test]
fn readonly_users_cannot_delete_tasks() {
    let screen = screen(&Tasks::seed(), Viewer::ReadOnly);
    screen.assert_visible("Build the headless renderer");
    screen.assert_absent("Delete");
    screen.assert_absent("Clear done");
    assert!(screen.controls().is_empty(), "{}", screen.outline());
}

#[test]
fn toggle_updates_the_summary_and_the_list() {
    let mut tasks = Tasks::seed();
    let mut screen = screen(&tasks, Viewer::Editor);
    screen.assert_visible("3 of 4 open");

    press(&mut screen, &mut tasks, "Mark “Draw it natively” done");
    screen.assert_visible("2 of 4 open");
    screen.assert_visible("Mark “Draw it natively” not done");
    screen.assert_absent("Mark “Draw it natively” done");

    press(&mut screen, &mut tasks, "Mark “Write the ADR” not done");
    screen.assert_visible("3 of 4 open");
}

#[test]
fn deleting_the_last_task_shows_the_empty_state() {
    let mut tasks = Tasks::with([("Only one", false)]);
    let mut screen = screen(&tasks, Viewer::Editor);
    screen.assert_absent("No tasks");

    press(&mut screen, &mut tasks, "Delete “Only one”");
    screen.assert_visible("No tasks");
    screen.assert_visible("0 of 0 open");
    screen.assert_absent("Only one");
}

#[test]
fn clear_done_removes_done_tasks_and_disables_itself() {
    let mut tasks = Tasks::seed();
    let mut screen = screen(&tasks, Viewer::Editor);
    screen.assert_visible("Write the ADR");

    press(&mut screen, &mut tasks, "Clear done");
    screen.assert_absent("Write the ADR");
    screen.assert_visible("3 of 3 open");
    assert!(
        !screen.controls().iter().any(|c| c.label == "Clear done"),
        "nothing is done, so the button is disabled:\n{}",
        screen.outline()
    );
}

#[test]
fn finishing_a_task_enables_clear_done() {
    let mut tasks = Tasks::with([("A", false)]);
    let mut screen = screen(&tasks, Viewer::Editor);
    assert!(!screen.controls().iter().any(|c| c.label == "Clear done"));

    press(&mut screen, &mut tasks, "Mark “A” done");
    press(&mut screen, &mut tasks, "Clear done");
    screen.assert_visible("No tasks");
}

#[test]
#[should_panic(expected = "no enabled button labelled \"Clear done\"")]
fn a_disabled_clear_done_button_is_not_clickable() {
    let (tasks, viewer) = fixtures::get("empty").expect("fixture");
    let _ = screen(&tasks, viewer).click("Clear done");
}

#[test]
fn unknown_names_and_bad_ids_are_refused() {
    let unknown = ActionRef::new("task.rename").expect("valid name");
    assert_eq!(
        TaskAction::from_ref(&unknown),
        Err(ActionError::Unknown {
            name: "task.rename".into()
        })
    );

    let bad = ActionRef::new(TaskAction::DELETE)
        .and_then(|a| a.with("id", "-1"))
        .expect("valid ref");
    assert_eq!(
        TaskAction::from_ref(&bad),
        Err(ActionError::BadField {
            name: TaskAction::DELETE.into(),
            field: "id".into()
        })
    );

    let missing = ActionRef::new(TaskAction::TOGGLE).expect("valid ref");
    assert_eq!(
        TaskAction::from_ref(&missing),
        Err(ActionError::MissingField {
            name: TaskAction::TOGGLE.into(),
            field: "id".into()
        })
    );
}

#[test]
fn every_fixture_passes_its_checks_and_is_portable() {
    for (name, tasks, viewer) in fixtures::all() {
        let view = page(&tasks, viewer);
        assert_eq!(view.check(), Ok(()), "{name}");
        assert!(view.is_portable(), "{name} holds web-only markup");
        Screen::new(view).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn the_fixtures_show_their_states() {
    let show = |name: &str| {
        let (tasks, viewer) = fixtures::get(name).expect("fixture");
        screen(&tasks, viewer)
    };
    show("some").assert_visible("3 of 4 open");
    show("empty").assert_visible("No tasks");
    show("all-done").assert_visible("0 of 2 open");
    show("read-only").assert_absent("Mark");
}

#[test]
fn a_read_only_viewer_is_refused_and_nothing_changes() {
    let mut tasks = Tasks::seed();
    let before = tasks.clone();
    for action in [
        TaskAction::Toggle(1),
        TaskAction::Delete(1),
        TaskAction::ClearDone,
        TaskAction::Add("x".into()),
        TaskAction::Import,
        TaskAction::FinishImport,
    ] {
        assert_eq!(
            handle(&mut tasks, Viewer::ReadOnly, action),
            Err(TaskError::ReadOnly)
        );
    }
    assert_eq!(tasks, before);
}

#[test]
fn an_unknown_id_is_not_found_and_nothing_changes() {
    let mut tasks = Tasks::seed();
    let before = tasks.clone();
    assert_eq!(
        handle(&mut tasks, Viewer::Editor, TaskAction::Toggle(99)),
        Err(TaskError::NotFound(99))
    );
    assert_eq!(
        handle(&mut tasks, Viewer::Editor, TaskAction::Delete(99)),
        Err(TaskError::NotFound(99))
    );
    assert_eq!(tasks, before);
}

#[test]
fn every_success_replaces_the_same_regions() {
    let mut tasks = Tasks::seed();
    let outcome =
        handle(&mut tasks, Viewer::Editor, TaskAction::Toggle(2)).expect("the action runs");
    let keys: Vec<&str> = outcome.replaced.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, [SUMMARY, TASK_LIST, CLEAR_DONE]);
    assert!(outcome.effects.is_empty());
}

#[test]
fn the_full_loop_runs_on_a_screen() {
    let mut tasks = Tasks::seed();
    let mut screen = screen(&tasks, Viewer::Editor);

    // Every enabled button on the page decodes into an app action.
    for control in screen.controls() {
        TaskAction::from_ref(&control.action).unwrap_or_else(|e| panic!("{}: {e}", control.label));
    }

    press(
        &mut screen,
        &mut tasks,
        "Mark “Build the headless renderer” done",
    );
    press(&mut screen, &mut tasks, "Delete “Render through autumn-ui”");
    press(&mut screen, &mut tasks, "Clear done");

    screen.assert_visible("1 of 1 open");
    screen.assert_visible("Draw it natively");
    assert_eq!(
        screen.region(&key(SUMMARY)),
        Some(&view_tasks::summary(&tasks))
    );
    assert!(screen.effects().is_empty());
}

/// Submit the new-task form with `title`, run the action and apply it.
fn add(screen: &mut Screen, tasks: &mut Tasks, title: &str) {
    screen.fill("New task", title);
    let action = TaskAction::from_ref(&screen.click("Add task")).expect("the form decodes");
    let outcome = handle(tasks, Viewer::Editor, action).expect("the action runs");
    screen.apply(&outcome).expect("the outcome applies");
}

fn title_focus() -> Effect {
    Effect::Focus {
        form: key(NEW_TASK),
        input: key(TITLE),
    }
}

#[test]
fn a_typed_task_is_added_and_the_form_is_ready_for_the_next() {
    let mut tasks = Tasks::seed();
    let mut screen = screen(&tasks, Viewer::Editor);
    add(&mut screen, &mut tasks, "  Water the plants ");
    screen.assert_visible("4 of 5 open");
    screen.assert_visible("Delete “Water the plants”");
    assert_eq!(
        screen.view(),
        &page(&tasks, Viewer::Editor),
        "the patched screen equals a fresh render, with an empty form"
    );
    assert_eq!(screen.effects(), [title_focus()]);
}

#[test]
fn a_refused_title_keeps_its_text_and_says_why() {
    let long = "x".repeat(view_tasks::MAX_TITLE_CHARS + 1);
    for (title, reason) in [(" ", "Enter what to do."), (&long, "Use at most 120")] {
        let mut tasks = Tasks::seed();
        let before = tasks.clone();
        let mut screen = screen(&tasks, Viewer::Editor);
        add(&mut screen, &mut tasks, title);
        assert_eq!(tasks, before);
        screen.assert_visible(reason);
        assert_eq!(screen.click("Add task").get(TITLE), Some(title));
        assert_eq!(screen.effects(), [title_focus()]);

        // The corrected title goes through and the reason goes.
        add(&mut screen, &mut tasks, "Fine");
        screen.assert_absent(reason);
        screen.assert_visible("Delete “Fine”");
    }
}

#[test]
fn text_in_the_form_survives_an_action_on_the_list() {
    let mut tasks = Tasks::seed();
    let mut screen = screen(&tasks, Viewer::Editor);
    screen.fill("New task", "Half typed");
    let action = TaskAction::from_ref(&screen.click("Clear done")).expect("decodes");
    let outcome = handle(&mut tasks, Viewer::Editor, action).expect("runs");
    screen.apply(&outcome).expect("applies");
    screen.assert_visible("Half typed");
}

#[test]
fn an_import_shows_it_runs_then_carries_on() {
    let mut tasks = Tasks::seed();
    let mut screen = screen(&tasks, Viewer::Editor);
    let action = TaskAction::from_ref(&screen.click("Import tasks")).expect("decodes");
    let outcome = handle(&mut tasks, Viewer::Editor, action).expect("runs");
    screen.apply(&outcome).expect("applies");
    screen.assert_visible("Importing…");
    screen.assert_absent("Import tasks");
    assert_eq!(tasks, Tasks::seed(), "nothing is imported yet");

    let rest = TaskAction::from_ref(&screen.resume()).expect("the rest decodes");
    let outcome = handle(&mut tasks, Viewer::Editor, rest.clone()).expect("runs");
    screen.apply(&outcome).expect("applies");
    assert_eq!(screen.pending(), None, "the action is finished");
    assert_eq!(screen.view(), &page(&tasks, Viewer::Editor));
    for title in IMPORTED {
        screen.assert_visible(title);
    }
    assert!(outcome.replaced.iter().any(|r| r.key == key(IMPORT)));

    // A client that runs the rest twice imports nothing twice.
    let after = tasks.clone();
    handle(&mut tasks, Viewer::Editor, rest).expect("runs");
    assert_eq!(tasks, after);
}
