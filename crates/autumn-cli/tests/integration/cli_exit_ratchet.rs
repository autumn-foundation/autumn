//! A ratchet on the ways `autumn-cli` ends the process and reports errors.
//!
//! A command returns its failure to `main` (see `src/exit.rs`). It does not
//! call `std::process::exit` itself, and a module reports a typed error, not
//! a `Result<_, String>`. The counts below are the sites still left. Each one
//! can only fall: a count above its ceiling fails, and a count below it fails
//! until the ceiling is lowered in the same change.

use std::path::{Path, PathBuf};

/// `process::exit(` outside `src/exit.rs`.
const PROCESS_EXIT_CEILING: usize = 241;
/// `.or_exit()` calls: callers that still end the process on an error.
const OR_EXIT_CEILING: usize = 31;
/// `Result<_, String>` types.
const STRING_RESULT_CEILING: usize = 356;

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// Every `.rs` file under `dir`, with its path relative to `src/`.
fn rust_files(dir: &Path, out: &mut Vec<(String, String)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .expect("read src dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let rel = path
                .strip_prefix(src_dir())
                .expect("under src")
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&path).expect("read source");
            out.push((rel, text));
        }
    }
}

/// How many `Result<…>` types in `text` have `String` as their last
/// top-level type argument.
fn string_results(text: &str) -> usize {
    let mut count = 0;
    let mut rest = text;
    while let Some(at) = rest.find("Result<") {
        let after = &rest[at + "Result<".len()..];
        let mut depth = 1usize;
        let mut last_comma = None;
        let mut end = None;
        for (i, c) in after.char_indices() {
            match c {
                '<' | '(' | '[' => depth += 1,
                '>' | ')' | ']' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i);
                        break;
                    }
                }
                ',' if depth == 1 => last_comma = Some(i),
                ';' | '{' => break,
                _ => {}
            }
        }
        if let (Some(end), Some(comma)) = (end, last_comma)
            && after[comma + 1..end].trim() == "String"
        {
            count += 1;
        }
        rest = after;
    }
    count
}

struct Counts {
    process_exit: Vec<(String, usize)>,
    or_exit: Vec<(String, usize)>,
    string_result: Vec<(String, usize)>,
}

fn count() -> Counts {
    let mut files = Vec::new();
    rust_files(&src_dir(), &mut files);
    let mut counts = Counts {
        process_exit: Vec::new(),
        or_exit: Vec::new(),
        string_result: Vec::new(),
    };
    for (rel, text) in &files {
        let push = |list: &mut Vec<(String, usize)>, n: usize| {
            if n > 0 {
                list.push((rel.clone(), n));
            }
        };
        if rel != "exit.rs" {
            push(
                &mut counts.process_exit,
                text.matches("process::exit(").count(),
            );
            push(&mut counts.or_exit, text.matches(".or_exit()").count());
        }
        push(&mut counts.string_result, string_results(text));
    }
    counts
}

fn check(what: &str, found: &[(String, usize)], ceiling: usize, constant: &str) {
    let total: usize = found.iter().map(|(_, n)| n).sum();
    let mut by_file = found.to_vec();
    by_file.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let listing: Vec<String> = by_file
        .iter()
        .map(|(file, n)| format!("  {n:>4}  src/{file}"))
        .collect();
    assert!(
        total <= ceiling,
        "{total} {what} in crates/autumn-cli/src, over the ceiling of {ceiling}. \
         Return the error to `main` instead (see src/exit.rs).\n{}",
        listing.join("\n")
    );
    assert!(
        total == ceiling,
        "{total} {what} in crates/autumn-cli/src, under the ceiling of {ceiling}. \
         Lower {constant} in tests/integration/cli_exit_ratchet.rs to {total}."
    );
}

#[test]
fn process_exit_calls_do_not_grow() {
    check(
        "`process::exit(` calls",
        &count().process_exit,
        PROCESS_EXIT_CEILING,
        "PROCESS_EXIT_CEILING",
    );
}

#[test]
fn or_exit_calls_do_not_grow() {
    check(
        "`.or_exit()` calls",
        &count().or_exit,
        OR_EXIT_CEILING,
        "OR_EXIT_CEILING",
    );
}

#[test]
fn string_results_do_not_grow() {
    check(
        "`Result<_, String>` types",
        &count().string_result,
        STRING_RESULT_CEILING,
        "STRING_RESULT_CEILING",
    );
}

#[test]
fn string_results_counts_only_a_top_level_string_error() {
    assert_eq!(string_results("fn a() -> Result<(), String> {"), 1);
    assert_eq!(string_results("fn a() -> Result<Vec<u8>, String> {"), 1);
    assert_eq!(string_results("fn a() -> Result<(u8, String), Error> {"), 0);
    assert_eq!(string_results("fn a() -> Result<String, Error> {"), 0);
    assert_eq!(string_results("fn a() -> io::Result<String> {"), 0);
    assert_eq!(
        string_results("fn a() -> Result<HashMap<String, u8>, String> {"),
        1
    );
}
