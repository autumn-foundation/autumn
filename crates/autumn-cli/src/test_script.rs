//! Executable scripts for unit tests that run them.

use std::path::Path;
use std::process::Command;

/// Writes `body` to `path` and makes it executable.
///
/// A child process does the write. If a test wrote the file itself, another
/// test thread could start a process while the file is open for writing. That
/// process holds a copy of the open file until it calls `exec`, and Linux
/// refuses to run a file that is open for writing (`Text file busy`).
///
/// # Panics
///
/// When the file cannot be written.
pub fn write_executable(path: &Path, body: &str) {
    let status = Command::new("sh")
        .args(["-c", r#"printf %s "$2" > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .arg(body)
        .status()
        .expect("run sh");
    assert!(status.success(), "write {}", path.display());
}

#[test]
fn a_new_script_runs_while_other_threads_start_processes() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir().expect("tempdir");
    let done = AtomicBool::new(false);
    let failures: Vec<String> = std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    let _ = Command::new("true").status();
                }
            });
        }
        let failures = (0..200)
            .filter_map(|n| {
                let script = dir.path().join(format!("script-{n}.sh"));
                write_executable(&script, "#!/bin/sh\nexit 0\n");
                Command::new(&script).status().err().map(|e| e.to_string())
            })
            .collect();
        done.store(true, Ordering::Relaxed);
        failures
    });
    assert_eq!(failures, Vec::<String>::new());
}
