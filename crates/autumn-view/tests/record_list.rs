//! What a list of records needs: rows a user picks, columns a user sorts by,
//! and a question the client asks before the rest of an action runs.

use autumn_view::headless::Screen;
use autumn_view::html::{FormError, HtmlOptions, action_from_form, outcome_fragments, render};
use autumn_view::wire::{Limits, decode_outcome, decode_view, encode};
use autumn_view::{
    ActionOutcome, ActionRef, Column, Key, Order, Pending, Space, View, ViewError, choice, details,
    form, pick_table, picks, region, select, stack, submit, table, table_row, text,
};

fn k(text: &str) -> Key {
    Key::new(text).expect("key")
}

fn act(name: &str) -> ActionRef {
    ActionRef::new(name).expect("action")
}

fn html(view: &View) -> String {
    render(view, &HtmlOptions::default())
        .expect("renders")
        .into_string()
}

fn people() -> View {
    let person = |id: &str, name: &str| {
        table_row(k(id), [text(name), text("reader")]).pick(format!("Select {name}"))
    };
    pick_table(
        k("people"),
        picks(k("ids"), "Select all rows"),
        [
            Column::new("Name").sort("/people?sort=name&dir=desc", Some(Order::Ascending)),
            Column::new("Role").sort("/people?sort=role", None),
        ],
        [
            person("1", "Ada"),
            person("2", "Ben"),
            // A row nobody can pick, such as a record with no id.
            table_row(k("none"), [text("Cy"), text("owner")]),
        ],
        "No people.",
    )
}

fn bulk(inside: View) -> View {
    let options = [choice("delete", "Delete selected"), choice("mute", "Mute")];
    let action = select(k("action"), "With selected", options).into();
    form(
        k("bulk"),
        act("people.bulk"),
        stack(Space::Sm, [inside, action, submit("Apply").into()]),
    )
}

#[test]
fn a_form_sends_the_keys_of_the_picked_rows_as_one_field() {
    let mut view = bulk(people());
    let sent = |view: &View| view.submission().expect("a form").expect("encodes");
    // No row picked: no field, as for a checkbox.
    assert_eq!(sent(&view).get("ids"), None);
    assert_eq!(sent(&view).picked("ids").count(), 0);

    assert!(view.pick(&k("bulk"), &k("ids"), &k("2"), true));
    assert!(view.pick(&k("bulk"), &k("ids"), &k("1"), true));
    // In the order of the rows.
    assert_eq!(sent(&view).get("ids"), Some("1 2"));
    assert_eq!(sent(&view).picked("ids").collect::<Vec<_>>(), ["1", "2"]);

    assert!(view.pick(&k("bulk"), &k("ids"), &k("1"), false));
    assert_eq!(sent(&view).picked("ids").collect::<Vec<_>>(), ["2"]);

    for (form, field, row) in [
        ("other", "ids", "1"),
        ("bulk", "other", "1"),
        ("bulk", "ids", "none"),
        ("bulk", "ids", "9"),
    ] {
        assert!(!view.pick(&k(form), &k(field), &k(row), true), "{row}");
    }
}

#[test]
fn a_tree_with_bad_picks_or_sorts_is_refused() {
    assert_eq!(bulk(people()).check(), Ok(()));
    assert_eq!(
        people().check(),
        Err(ViewError::OutsideForm("Select all rows".to_owned()))
    );
    assert_eq!(
        bulk(details(k("more"), "More", people())).check(),
        Err(ViewError::InputInDetails("Select all rows".to_owned()))
    );
    // The field of the picked rows is one of the form's fields.
    assert_eq!(
        bulk(stack(
            Space::Sm,
            [people(), autumn_view::input(k("ids"), "Ids").into()]
        ))
        .check(),
        Err(ViewError::DuplicateInput {
            form: k("bulk"),
            input: k("ids")
        })
    );
    let of = |all: &str, row| pick_table(k("t"), picks(k("ids"), all), ["A"], [row], "None.");
    let line = || table_row(k("1"), [text("x")]);
    assert_eq!(bulk(of(" ", line())).check(), Err(ViewError::Unlabelled));
    assert_eq!(
        bulk(of("All", line().pick(""))).check(),
        Err(ViewError::Unlabelled)
    );
    // A row to pick in a table that sends no field.
    assert_eq!(
        table(k("t"), ["A"], [line().pick("Select x")], "None.").check(),
        Err(ViewError::PickUnsent {
            table: k("t"),
            row: k("1")
        })
    );
    let sorted = table(
        k("t"),
        [Column::new("A").sort("https://evil.test/", None)],
        [line()],
        "None.",
    );
    assert_eq!(
        sorted.check(),
        Err(ViewError::ExternalHref("https://evil.test/".to_owned()))
    );
}

#[test]
fn picks_that_cannot_all_be_sent_are_refused() {
    let rows = |count: usize| {
        let long = "r".repeat(50);
        let rows = (0..count)
            .map(|i| table_row(k(&format!("{long}{i:05}")), [text("x")]).pick("Select x"));
        bulk(pick_table(
            k("t"),
            picks(k("ids"), "All"),
            ["A"],
            rows,
            "None.",
        ))
    };
    // Each row takes 56 bytes with its space, and a field holds 48 KiB.
    let mut most = rows(877);
    assert_eq!(most.check(), Ok(()));
    assert!(most.pick_all(&k("bulk"), &k("ids"), true));
    assert_eq!(
        most.submission()
            .expect("a form")
            .expect("encodes")
            .picked("ids")
            .count(),
        877
    );
    assert_eq!(rows(880).check(), Err(ViewError::InputTooLong(k("ids"))));
}

#[test]
fn the_page_has_a_checkbox_for_each_row_and_one_for_all() {
    let mut view = bulk(people());
    assert!(view.pick(&k("bulk"), &k("ids"), &k("2"), true));
    let page = html(&view);
    for part in [
        r#"<input type="checkbox" class="autumn-view-pick-all" aria-label="Select all rows">"#,
        r#"<input type="checkbox" name="p.ids" value="1" aria-label="Select Ada">"#,
        r#"<input type="checkbox" name="p.ids" value="2" aria-label="Select Ben" checked>"#,
        r#"<th scope="col" aria-sort="ascending"><a href="/people?sort=name&amp;dir=desc">Name<span aria-hidden="true"> ▲</span></a></th>"#,
        r#"<th scope="col" aria-sort="none"><a href="/people?sort=role">Role</a></th>"#,
        r#"<td class="autumn-view-pick"></td><td>Cy</td>"#,
    ] {
        assert!(page.contains(part), "{part}\n{page}");
    }
    assert!(view.pick_all(&k("bulk"), &k("ids"), true));
    assert!(html(&view).contains(r#"aria-label="Select all rows" checked>"#));

    let none = pick_table(k("t"), picks(k("ids"), "All"), ["A", "B"], [], "None.");
    let page = html(&bulk(none));
    assert!(page.contains(r#"<td colspan="3">"#), "{page}");
}

#[test]
fn a_posted_form_gives_the_action_a_native_client_builds() {
    let mut view = bulk(people());
    assert!(view.pick_all(&k("bulk"), &k("ids"), true));
    let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
    let posted = action_from_form([
        pair("p.ids", "1"),
        pair("p.ids", "2"),
        pair("f.action", "delete"),
        pair("_action", "people.bulk"),
    ]);
    assert_eq!(
        posted,
        Ok(view.submission().expect("a form").expect("encodes"))
    );

    // A key has no space, so one value is never read as two rows.
    for bad in ["1 2", "", "a_b"] {
        let posted = action_from_form([pair("_action", "x"), pair("p.ids", bad)]);
        assert!(matches!(posted, Err(FormError::Invalid(_))), "{bad:?}");
    }
    for twice in [
        [pair("p.ids", "1"), pair("p.ids", "1"), pair("_action", "x")],
        [pair("p.ids", "1"), pair("f.ids", "2"), pair("_action", "x")],
        [pair("f.ids", "2"), pair("p.ids", "1"), pair("_action", "x")],
    ] {
        let posted = action_from_form(twice);
        assert!(matches!(posted, Err(FormError::Repeated(_))), "{posted:?}");
    }
}

#[test]
fn picks_sorts_and_a_question_cross_the_network() {
    let mut view = bulk(people());
    assert!(view.pick(&k("bulk"), &k("ids"), &k("1"), true));
    let json = encode(&view).expect("encodes");
    assert_eq!(
        decode_view(&json, &Limits::default()).expect("decodes"),
        view
    );

    // A plain table reads as it did before columns could sort.
    let plain = table(k("t"), ["A"], [table_row(k("1"), [text("x")])], "None.");
    let json = encode(&plain).expect("encodes");
    assert!(json.contains(r#""columns":["A"]"#), "{json}");
    assert!(!json.contains("pick"), "{json}");
    assert_eq!(
        decode_view(&json, &Limits::default()).expect("decodes"),
        plain
    );

    let asks = ask();
    let json = encode(&asks).expect("encodes");
    assert!(json.contains(r#""kind":"confirm""#), "{json}");
    assert_eq!(
        decode_outcome(&json, &Limits::default()).expect("decodes"),
        asks
    );
}

fn rest() -> ActionRef {
    act("people.apply").with("ids", "1 2").expect("a field")
}

fn ask() -> ActionOutcome {
    ActionOutcome::new()
        .replace(k("note"), stack(Space::Xs, []))
        .confirm("Delete 2 people?", rest())
}

#[test]
fn a_question_stops_an_action_until_the_user_says_yes() {
    let page = || stack(Space::Md, [bulk(people()), region(k("note"), text("old"))]);
    let mut screen = Screen::new(page()).expect("valid");
    screen.pick("Select Ada", true);
    screen.pick("Select Ben", true);
    assert_eq!(
        screen.click("Apply").picked("ids").collect::<Vec<_>>(),
        ["1", "2"]
    );
    screen.apply(&ask()).expect("applies");
    assert_eq!(screen.asks(), Some("Delete 2 people?"));
    // The form was not replaced, so the picks are still there.
    assert_eq!(screen.click("Apply").picked("ids").count(), 2);

    let mut no = screen.clone();
    no.decline();
    assert_eq!(no.pending(), None);

    assert_eq!(screen.resume(), rest());
    assert_eq!(screen.asks(), None);
}

#[test]
fn a_question_needs_words_and_a_region_to_carry_it() {
    assert_eq!(ask().check(), Ok(()));
    let blank = ActionOutcome::new()
        .replace(k("note"), text("x"))
        .confirm(" ", rest());
    assert_eq!(blank.check(), Err(ViewError::BlankMessage));
    let unseen = ActionOutcome::new().confirm("Sure?", rest());
    assert_eq!(unseen.check(), Err(ViewError::PendingUnseen));
}

#[test]
fn the_page_asks_before_it_posts_the_rest() {
    let asks = outcome_fragments(&ask(), &HtmlOptions::default())
        .expect("renders")
        .into_string();
    assert!(asks.contains(r#"hx-confirm="Delete 2 people?""#), "{asks}");
    assert!(asks.contains(r#"hx-trigger="load""#), "{asks}");
    assert!(asks.contains("people.apply"), "{asks}");
    // A copy of the page would ask again when the user comes back to it.
    assert!(asks.contains(r#"hx-history="false""#), "{asks}");

    let Some(Pending::Confirm { resume, .. }) = ask().pending else {
        panic!("a question");
    };
    let loads = ActionOutcome::new()
        .replace(k("note"), text("…"))
        .load(resume);
    let loads = outcome_fragments(&loads, &HtmlOptions::default())
        .expect("renders")
        .into_string();
    assert!(!loads.contains("hx-confirm"), "{loads}");
}

#[test]
fn a_test_reads_where_a_sorted_column_leads() {
    let screen = Screen::new(bulk(people())).expect("valid");
    assert_eq!(screen.href("Name"), "/people?sort=name&dir=desc");
    screen.assert_visible("Role");
    assert!(
        screen.outline().contains("Ascending"),
        "{}",
        screen.outline()
    );
}
