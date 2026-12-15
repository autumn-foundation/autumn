//! The edge capsule must build only once in CI (issue #2244, follow-up to #2243).
//!
//! ci.yml's `edge-conformance` job builds the wasm32-wasip1 capsule in its own
//! "Build the edge capsule" step, then `examples/edge-greeting/tests/conformance.rs`
//! builds it again inside the conformance suite. The suite's own build points
//! `CARGO_TARGET_DIR` at `<workspace target dir>/edge-conformance` (see
//! `workspace_target_directory` and `build_capsule` there). If the CI step's
//! build does not land in that same subtree, cargo treats the suite's build as
//! a second, separate compile: wasted CI time and an ever-growing target
//! directory.
//!
//! This test pins the CI step's `CARGO_TARGET_DIR` so a future edit cannot
//! silently reintroduce the double build.
//!
//! The steps "autumn build emits the capsule" and "autumn build --embed emits
//! the capsule" build the capsule again on purpose. They test the CLI path
//! (AC-1 of #1790), not the suite.

use std::path::{Path, PathBuf};

/// The target-dir subtree both the CI step and `build_capsule()` must use.
/// `target/edge-conformance` from the repo root (the CI job's working
/// directory) is the same absolute path `workspace_target_directory(...)
/// .join("edge-conformance")` resolves to at test-run time.
const EDGE_CONFORMANCE_TARGET_DIR: &str = "target/edge-conformance";

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

/// Slices out the `edge-conformance:` job block: from its own job key up to
/// the next top-level (two-space-indented) job key. Keeps the assertion below
/// scoped to this job instead of matching a `CARGO_TARGET_DIR` set elsewhere
/// in the file for an unrelated job.
fn edge_conformance_job_block(ci: &str) -> &str {
    let start = ci
        .find("\n  edge-conformance:\n")
        .expect("ci.yml no longer has an `edge-conformance:` job");
    // Skip past this job's own header line before looking for the next one.
    let body_start = start + "\n  edge-conformance:\n".len();
    let rest = &ci[body_start..];
    let next_job_offset = rest
        .match_indices("\n  ")
        .find(|(at, _)| {
            let line = &rest[at + 1..];
            let line = &line[..line.find('\n').unwrap_or(line.len())];
            // A top-level job key: two-space indent, then a bare `name:` line
            // (not four-space-or-deeper step content).
            !line.starts_with("   ") && line.trim_end().ends_with(':') && !line.trim().is_empty()
        })
        .map(|(at, _)| at + 1);
    next_job_offset.map_or(rest, |at| &rest[..at])
}

/// The "Build the edge capsule" step's own text, up to the next `- name:`
/// step in the same job (or the end of the job block).
fn build_capsule_step_block(job: &str) -> &str {
    let start = job
        .find("- name: Build the edge capsule")
        .expect("edge-conformance job no longer has a \"Build the edge capsule\" step");
    let rest = &job[start..];
    rest[1..].find("- name:").map_or(rest, |at| &rest[..=at])
}

#[test]
fn build_edge_capsule_step_reuses_the_conformance_suites_target_dir() {
    let root = workspace_root();
    let ci = std::fs::read_to_string(root.join(".github/workflows/ci.yml"))
        .expect("read .github/workflows/ci.yml");
    // `.gitattributes` leaves ci.yml's own line-ending as `text=auto`, so a
    // Windows checkout normalizes it to CRLF — verified directly against the
    // real CI failure this caused: `edge_conformance_job_block`'s own search
    // for the job key is anchored on a LITERAL trailing `\n` immediately
    // after the colon (`"\n  edge-conformance:\n"`), which a `\r\n` line
    // ending never satisfies (the byte right after the colon is `\r`, not
    // `\n`), so the job block was never found at all on `windows-latest`
    // even though the job is right there in the file. Normalizing away every
    // `\r` up front makes every anchored search below line-ending-agnostic.
    let ci = ci.replace('\r', "");

    let job = edge_conformance_job_block(&ci);
    let build_step = build_capsule_step_block(job);

    let expected = format!("CARGO_TARGET_DIR: {EDGE_CONFORMANCE_TARGET_DIR}");
    assert!(
        build_step.contains(&expected),
        "the edge-conformance job's \"Build the edge capsule\" step no longer sets \
         `{expected}` — without it, the CI step's build and the conformance suite's own \
         `build_capsule()` compile the wasm32-wasip1 capsule twice, into two different \
         target-dir subtrees, wasting CI time.\n\
         step text was:\n{build_step}"
    );
}

/// Ties the CI-side target-dir suffix to the suite's own, so the two sides
/// cannot drift apart independently. Not full YAML/Rust parsing — just the
/// shared literal both sides key off.
#[test]
fn conformance_suite_uses_the_same_target_dir_suffix() {
    let root = workspace_root();
    let conformance =
        std::fs::read_to_string(root.join("examples/edge-greeting/tests/conformance.rs"))
            .expect("read examples/edge-greeting/tests/conformance.rs");

    assert!(
        conformance.contains("\"edge-conformance\""),
        "examples/edge-greeting/tests/conformance.rs's build_capsule()/\
         workspace_target_directory() no longer join(\"edge-conformance\") — update this test's \
         `EDGE_CONFORMANCE_TARGET_DIR` and ci.yml's `CARGO_TARGET_DIR` to match wherever it \
         builds now"
    );
}

/// The text of the named step in the `edge-conformance` job, up to the next
/// step.
fn edge_conformance_step(ci: &str, name: &str) -> String {
    let job = edge_conformance_job_block(ci);
    let step_start = job
        .find(&format!("- name: {name}\n"))
        .unwrap_or_else(|| panic!("edge-conformance job has no \"{name}\" step"));
    let step = &job[step_start..];
    step[1..]
        .find("- name:")
        .map_or(step, |at| &step[..=at])
        .to_owned()
}

fn ci_yml() -> String {
    std::fs::read_to_string(workspace_root().join(".github/workflows/ci.yml"))
        .expect("read .github/workflows/ci.yml")
        .replace('\r', "")
}

/// The source of `cargo xtask edge`, which runs the scripted steps of the
/// job.
fn edge_xtask() -> String {
    std::fs::read_to_string(workspace_root().join("xtask/src/edge.rs"))
        .expect("read xtask/src/edge.rs")
        .replace('\r', "")
}

fn assert_has(text: &str, needles: &[&str], what: &str) {
    for needle in needles {
        assert!(
            text.contains(needle),
            "{what} must contain `{needle}`:\n{text}"
        );
    }
}

/// AC-1 of #1790: one `autumn build` makes the capsule. The job must run the
/// real CLI on the example and check that the artifact exists.
#[test]
fn edge_conformance_job_runs_autumn_build_and_checks_the_artifact() {
    let step = edge_conformance_step(&ci_yml(), "autumn build emits the capsule");
    assert_has(&step, &["run: cargo xtask edge build\n"], "the step");
    assert_has(
        &edge_xtask(),
        &[
            r#"app: root.join("examples/edge-greeting"),"#,
            r#"let mut args = vec!["run", "-q", "-p", "autumn-cli", "--bin", "autumn", "--"];"#,
            r#"["build", "--debug", "--edge"]"#,
            r#".join("wasm32-wasip1/release/edge-capsule.wasm")"#,
            "check_capsule(&capsule)",
        ],
        "xtask/src/edge.rs",
    );
}

/// AC-1 of #1790 for an embed build. The step removes the artifact first, so
/// only the embed build can make it again.
#[test]
fn edge_conformance_job_runs_autumn_build_embed_and_checks_the_artifact() {
    let step = edge_conformance_step(&ci_yml(), "autumn build --embed emits the capsule");
    assert_has(&step, &["run: cargo xtask edge build-embed\n"], "the step");
    assert_has(
        &edge_xtask(),
        &[
            "let _ = std::fs::remove_file(&capsule);",
            r#"["build", "--debug", "--embed", "--edge"]"#,
            "check_capsule(&capsule)",
        ],
        "xtask/src/edge.rs",
    );
}
