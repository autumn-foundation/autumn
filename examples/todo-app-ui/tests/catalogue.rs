//! Every fixture loads under the default policy, with its files, styles and
//! mock routes.

#[test]
fn every_fixture_passes_the_catalogue_check() {
    let static_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../todo-app/static");
    if let Err(problems) = autumn_ui::check::catalogue(&todo_app_ui::catalogue(), static_dir) {
        panic!("{}", autumn_ui::check::report(&problems));
    }
}
