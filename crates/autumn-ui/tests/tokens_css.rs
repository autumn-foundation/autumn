//! `src/tokens.css` is generated from the table in `src/tokens/table.rs`.
//!
//! The file stays committed, so a designer reads CSS and `include_str!` needs
//! no build script. This test fails when the two differ. After a change to the
//! table, write the file again:
//!
//! ```sh
//! UPDATE_GOLDEN=1 cargo test -p autumn-ui --test tokens_css
//! ```

use std::path::Path;

use autumn_ui::tokens::{TOKENS_CSS, table};

/// The first line that differs, for a short failure message.
fn first_difference(committed: &str, generated: &str) -> String {
    let (mut old, mut new) = (committed.lines(), generated.lines());
    for number in 1.. {
        match (old.next(), new.next()) {
            (None, None) => break,
            (a, b) if a == b => {}
            (a, b) => {
                return format!(
                    "line {number}\n  tokens.css: {}\n  the table:  {}",
                    a.unwrap_or("(end of file)"),
                    b.unwrap_or("(end of file)")
                );
            }
        }
    }
    "the line ends or the final newline".to_owned()
}

#[test]
fn tokens_css_is_what_the_table_generates() {
    let generated = table::css();
    if std::env::var("UPDATE_GOLDEN").is_ok() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tokens.css");
        std::fs::write(&path, &generated).expect("write tokens.css");
        return;
    }
    assert!(
        TOKENS_CSS == generated,
        "tokens.css differs from the table at {}\n\
         tokens.css is generated. Change `crates/autumn-ui/src/tokens/table.rs`, then run \
         `UPDATE_GOLDEN=1 cargo test -p autumn-ui --test tokens_css` and review the diff.",
        first_difference(TOKENS_CSS, &generated)
    );
}

#[test]
fn first_difference_names_the_line() {
    assert!(first_difference("a\nb\n", "a\nc\n").starts_with("line 2\n"));
    assert!(first_difference("a\n", "a\nb\n").contains("tokens.css: (end of file)"));
    assert!(first_difference("a\n", "a").contains("final newline"));
}
