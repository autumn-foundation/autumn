//! The conflict handler in `docs/guide/cloud-native.md` is compiled by the
//! `repository_lock_version` compile-pass fixture. This test fails when the
//! guide's copy and the fixture's copy differ, so the handler a reader copies
//! is one the compiler has accepted.

use super::guide_text;

const GUIDE: &str = include_str!("../../../../docs/guide/cloud-native.md");
const FIXTURE: &str = include_str!("../compile-pass/repository_lock_version.rs");

/// The body of the first ```` ```rust ```` fence in `text` that contains
/// `needle`.
fn rust_fence_containing(text: &str, needle: &str) -> Option<String> {
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        if line.trim() != "```rust" {
            continue;
        }
        let body: Vec<&str> = lines.by_ref().take_while(|l| l.trim() != "```").collect();
        let body = body.join("\n");
        if body.contains(needle) {
            return Some(body);
        }
    }
    None
}

/// The fixture lines between `// guide:begin` and `// guide:end`, with the
/// module's indent removed.
fn fixture_copy() -> String {
    let lines: Vec<&str> = FIXTURE
        .lines()
        .skip_while(|l| l.trim() != "// guide:begin")
        .skip(1)
        .take_while(|l| l.trim() != "// guide:end")
        .collect();
    assert!(
        !lines.is_empty(),
        "the fixture has no guide:begin/guide:end block"
    );
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|l| l.get(indent..).unwrap_or("").trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_guide_conflict_handler_is_the_compiled_one() {
    let section = guide_text::section(GUIDE, "### Optimistic concurrency via `#[lock_version]`");
    let guide = rust_fence_containing(&section, "async fn update_article(")
        .expect("the optimistic concurrency section shows a conflict handler");
    let guide: Vec<&str> = guide.lines().map(str::trim_end).collect();
    assert_eq!(
        guide.join("\n"),
        fixture_copy(),
        "docs/guide/cloud-native.md's conflict handler differs from the one \
         tests/compile-pass/repository_lock_version.rs compiles; change both together"
    );
}
