//! `autumn routes usage` through the real binary: the log on standard input,
//! the routes from a build of a fixture app.

use std::io::Write as _;
use std::process::{Command, Stdio};

const FIXTURE_MAIN: &str = r##"fn main() {
    assert_eq!(std::env::var("AUTUMN_DUMP_ROUTES").as_deref(), Ok("1"));
    println!(r#"[
        {{"method":"GET","path":"/posts/{{slug}}","handler":"show","source":"user","middleware":[]}},
        {{"method":"GET","path":"/about","handler":"about","source":"user","middleware":[]}}
    ]"#);
}
"##;

const LOG: &str = r#"{"timestamp":"2026-12-25T10:00:00Z","target":"autumn::access","fields":{"method":"GET","route":"/posts/{id}","status":200,"duration_ms":1}}
{"timestamp":"2026-12-25T10:00:01Z","target":"autumn::access","fields":{"method":"GET","route":"/feed.xml","status":200,"duration_ms":1}}
"#;

#[test]
fn a_requested_route_the_build_lacks_exits_2_until_it_is_ignored() {
    let root = tempfile::tempdir().expect("tempdir");
    let app = root.path().join("app");
    std::fs::create_dir_all(app.join("src")).expect("mkdir src");
    std::fs::write(
        app.join("Cargo.toml"),
        "[package]\nname = \"routes_usage_fixture\"\nversion = \"0.0.0\"\n\
         edition = \"2021\"\n\n[workspace]\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(app.join("src/main.rs"), FIXTURE_MAIN).expect("write main.rs");

    for (ignore, code) in [(&[][..], 2), (&["--ignore", "/feed.xml"][..], 0)] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_autumn"))
            .args(["routes", "usage", "--log", "-"])
            .args(ignore)
            .current_dir(&app)
            // An empty `CARGO_HOME` stops a user config from adding a triple
            // or a target directory the binary lookup would not expect.
            .env("CARGO_HOME", root.path().join("cargo-home"))
            .env("CARGO_TARGET_DIR", app.join("target"))
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run autumn");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(LOG.as_bytes())
            .expect("write the log");
        let output = child.wait_with_output().expect("autumn's output");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(code), "{stdout}\n{stderr}");
        assert!(stdout.contains("No request in this log (1):"), "{stdout}");
        assert_eq!(
            stdout.contains("Requested, but not in this build (1):"),
            code == 2,
            "{stdout}"
        );
    }
}
