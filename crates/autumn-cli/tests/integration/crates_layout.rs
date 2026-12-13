//! The framework crates live in `crates/`. These tests keep them there.
//!
//! A crate directory that comes back at the repository root, or a script,
//! workflow or manifest that still names a crate by its old root path, fails
//! here. Git merges a branch that adds such a path without a conflict, so
//! nothing else catches it before CI runs the step that reads the path.

use std::path::{Path, PathBuf};

/// Each framework crate: its old directory at the root, and its directory now.
const CRATES: &[(&str, &str)] = &[
    ("autumn", "crates/autumn-web"),
    ("autumn-admin-plugin", "crates/autumn-admin-plugin"),
    ("autumn-billing", "crates/autumn-billing"),
    ("autumn-cache-redis", "crates/autumn-cache-redis"),
    ("autumn-cli", "crates/autumn-cli"),
    ("autumn-edge", "crates/autumn-edge"),
    ("autumn-macros", "crates/autumn-macros"),
    ("autumn-macros-model", "crates/autumn-macros-model"),
    (
        "autumn-macros-repository",
        "crates/autumn-macros-repository",
    ),
    ("autumn-macros-support", "crates/autumn-macros-support"),
    ("autumn-media-plugin", "crates/autumn-media-plugin"),
    ("autumn-plugin-reference", "crates/autumn-plugin-reference"),
    ("autumn-schema-core", "crates/autumn-schema-core"),
    ("autumn-search", "crates/autumn-search"),
    ("autumn-sketch", "crates/autumn-sketch"),
    ("autumn-storage-s3", "crates/autumn-storage-s3"),
];

/// Tooling that reads crate paths at run time. A stale path here breaks a
/// CI step, a gate or a coverage rule.
const SCANNED_DIRS: &[&str] = &[".github", "scripts", "xtask/src", "docs/perf"];
const SCANNED_FILES: &[&str] = &[
    "Cargo.toml",
    "codecov.yml",
    "deny.toml",
    "deny-sqlite.toml",
    ".gitattributes",
    "CLAUDE.md",
    "AGENTS.md",
    "CONTRIBUTING.md",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("autumn-cli lives in crates/ under the workspace root")
        .to_path_buf()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The names of the top-level entries of a crate directory.
fn entries(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// A byte that continues a path or a name, so a crate name right after it is
/// not the start of a root path (`crates/autumn-cli/`, `target/autumn/`).
const fn continues_path(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'@' | b'~' | b'$' | b'%')
}

/// Every place in `line` where `old/<entry>` starts a path and `<entry>` is
/// a real top-level entry of the crate now in `new`.
fn stale_uses(line: &str, old: &str, entries: &[String]) -> Vec<String> {
    let bytes = line.as_bytes();
    let needle = format!("{old}/");
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(off) = line[from..].find(&needle) {
        let start = from + off;
        from = start + needle.len();
        let mut lead = start;
        if lead >= 2 && &bytes[lead - 2..lead] == b"./" {
            lead -= 2;
        }
        if lead > 0 && continues_path(bytes[lead - 1]) {
            continue;
        }
        if names_a_git_revision(&line[..lead]) {
            continue;
        }
        let rest = &line[from..];
        let first: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .collect();
        let first = first.trim_end_matches('.');
        if !first.is_empty() && entries.iter().any(|e| e == first) {
            found.push(format!("{old}/{first}"));
        }
    }
    found
}

#[test]
fn no_framework_crate_lives_at_the_root() {
    let root = workspace_root();
    let back: Vec<&str> = CRATES
        .iter()
        .map(|(old, _)| *old)
        .filter(|old| root.join(old).join("Cargo.toml").exists())
        .collect();
    assert!(
        back.is_empty(),
        "framework crates belong in crates/, but these are at the root: {back:?}"
    );
}

#[test]
fn every_crate_in_crates_is_a_workspace_member() {
    let root = workspace_root();
    let manifest: toml::Value =
        toml::from_str(&read(&root.join("Cargo.toml"))).expect("parse Cargo.toml");
    let members: Vec<&str> = manifest["workspace"]["members"]
        .as_array()
        .expect("workspace.members")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    let mut missing = Vec::new();
    for name in entries(&root.join("crates")) {
        let dir = format!("crates/{name}");
        if root.join(&dir).join("Cargo.toml").exists() && !members.contains(&dir.as_str()) {
            missing.push(dir);
        }
    }
    for (_, new) in CRATES {
        assert!(members.contains(new), "{new} is not a workspace member");
    }
    assert!(missing.is_empty(), "not workspace members: {missing:?}");
}

#[test]
fn tooling_names_crates_by_their_crates_path() {
    let root = workspace_root();
    let crate_entries: Vec<(&str, &str, Vec<String>)> = CRATES
        .iter()
        .map(|(old, new)| (*old, *new, entries(&root.join(new))))
        .collect();

    let mut files = Vec::new();
    for dir in SCANNED_DIRS {
        files_under(&root.join(dir), &mut files);
    }
    files.extend(SCANNED_FILES.iter().map(|f| root.join(f)));
    // A Dockerfile anywhere copies crates by path from the repo root.
    let mut everything = Vec::new();
    for dir in ["benchmarks", "examples", "example-e2e", "deploy"] {
        files_under(&root.join(dir), &mut everything);
    }
    files.extend(everything.into_iter().filter(|f| {
        f.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("Dockerfile"))
    }));

    let mut stale = Vec::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let shown = file
            .strip_prefix(&root)
            .unwrap_or(&file)
            .display()
            .to_string();
        for (n, line) in text.lines().enumerate() {
            for (old, new, entries) in &crate_entries {
                for hit in stale_uses(line, old, entries)
                    .into_iter()
                    .chain(stale_workspace_uses(line, old))
                    .chain(stale_docker_copy(line, old))
                {
                    stale.push(format!("{shown}:{}: `{hit}` is now under `{new}/`", n + 1));
                }
            }
        }
    }
    assert!(
        stale.is_empty(),
        "these lines name a framework crate by its old root path:\n{}",
        stale.join("\n")
    );
}

/// Whether `before` ends in `<rev>:`, so the path after it is read from a
/// commit, as in `git show "$base:autumn/src/x.rs"`. A commit from before the
/// move still has the old layout.
fn names_a_git_revision(before: &str) -> bool {
    let Some(rev) = before.strip_suffix(':') else {
        return false;
    };
    let word = rev
        .rsplit(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '(' | '`'))
        .next()
        .unwrap_or("");
    word.starts_with('$') || (word.len() >= 7 && word.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Every place in `line` where a script builds `<old>` straight under the
/// checkout root, as in `$env:GITHUB_WORKSPACE\autumn`,
/// `${{ github.workspace }}/autumn` or `"$root/autumn/src"`.
fn stale_workspace_uses(line: &str, old: &str) -> Vec<String> {
    let mut roots = vec![
        "GITHUB_WORKSPACE".to_owned(),
        "github.workspace }}".to_owned(),
        "--show-toplevel)".to_owned(),
    ];
    for var in ["root", "ROOT", "repo_root", "REPO_ROOT"] {
        roots.push(format!("${var}"));
        roots.push(format!("${{{var}}}"));
    }
    let mut hits = Vec::new();
    for root in &roots {
        for sep in ['\\', '/'] {
            let needle = format!("{root}{sep}{old}");
            for (at, _) in line.match_indices(&needle) {
                let next = line.as_bytes().get(at + needle.len()).copied();
                if !next.is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
                    hits.push(needle.clone());
                }
            }
        }
    }
    hits
}

/// The source of a Dockerfile `COPY` or `ADD` line when it is `<old>`,
/// a crate directory copied from the build context root.
fn stale_docker_copy(line: &str, old: &str) -> Option<String> {
    let mut words = line.split_whitespace();
    let op = words.next()?;
    if !op.eq_ignore_ascii_case("COPY") && !op.eq_ignore_ascii_case("ADD") {
        return None;
    }
    let sources: Vec<&str> = words.filter(|w| !w.starts_with("--")).collect();
    let (_, sources) = sources.split_last()?;
    sources
        .iter()
        .map(|w| w.trim_start_matches("./").trim_end_matches('/'))
        .find(|w| *w == old)
        .map(|w| format!("COPY {w}"))
}

#[test]
fn stale_docker_copy_finds_a_root_crate_copy() {
    assert_eq!(
        stale_docker_copy("COPY autumn /workspace/autumn", "autumn"),
        Some("COPY autumn".to_owned())
    );
    assert_eq!(
        stale_docker_copy("COPY crates/autumn-web /w/crates/autumn-web", "autumn"),
        None
    );
    assert_eq!(
        stale_docker_copy("COPY benchmarks/runtime/autumn /w/autumn/", "autumn"),
        None
    );
    assert_eq!(
        stale_docker_copy("COPY --from=builder /app/autumn /autumn", "autumn"),
        None
    );
    assert_eq!(stale_docker_copy("RUN cp autumn x", "autumn"), None);
}

#[test]
fn stale_workspace_uses_finds_a_checkout_root_crate() {
    assert_eq!(
        stale_workspace_uses(r#"$w = "$env:GITHUB_WORKSPACE\autumn""#, "autumn"),
        [r"GITHUB_WORKSPACE\autumn"]
    );
    assert_eq!(
        stale_workspace_uses(r#"cd "$(git rev-parse --show-toplevel)/autumn""#, "autumn"),
        ["--show-toplevel)/autumn"]
    );
    assert_eq!(
        stale_workspace_uses("cd ${{ github.workspace }}/autumn-cli", "autumn-cli"),
        ["github.workspace }}/autumn-cli"]
    );
    assert_eq!(
        stale_workspace_uses(r#"M="$ROOT/autumn/migrations""#, "autumn"),
        ["$ROOT/autumn"]
    );
    assert!(stale_workspace_uses(r#""$root/$BENCH/autumn/migrations""#, "autumn").is_empty());
    assert!(stale_workspace_uses(r"$env:GITHUB_WORKSPACE\crates\autumn-web", "autumn").is_empty());
    assert!(stale_workspace_uses(r"$env:GITHUB_WORKSPACE\autumn-web", "autumn").is_empty());
}

#[test]
fn stale_uses_finds_a_root_path_and_skips_a_nested_one() {
    let entries = vec!["src".to_owned(), "Cargo.toml".to_owned()];
    assert_eq!(
        stale_uses("cd autumn/src && ls", "autumn", &entries),
        ["autumn/src"]
    );
    assert_eq!(
        stale_uses("see `./autumn/Cargo.toml`.", "autumn", &entries),
        ["autumn/Cargo.toml"]
    );
    assert!(stale_uses("crates/autumn/src", "autumn", &entries).is_empty());
    assert!(stale_uses("target/autumn/tailwindcss", "autumn", &entries).is_empty());
    assert!(stale_uses("autumn/reddit", "autumn", &entries).is_empty());
    assert!(stale_uses("$tmp/autumn", "autumn", &entries).is_empty());
    assert!(stale_uses(r#"git show "$base:autumn/src/x.rs""#, "autumn", &entries).is_empty());
    assert!(stale_uses("git show 1ac3175c:autumn/src/x.rs", "autumn", &entries).is_empty());
    assert_eq!(
        stale_uses(r#""autumn-web:autumn/Cargo.toml""#, "autumn", &entries),
        ["autumn/Cargo.toml"]
    );
}
