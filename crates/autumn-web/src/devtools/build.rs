//! The build relay: `autumn dev`'s compile results as `build` events.
//!
//! `autumn dev` writes its reload state to the file named by
//! `AUTUMN_DEV_RELOAD_STATE`: a version that rises on every build and, while
//! the last build failed, the compiler's errors. The live-reload client polls
//! the same file. The relay reads it for each event stream and sends a
//! `build` event when the version changes.

use std::path::Path;

use autumn_devtools_core::protocol::{BuildDiagnostic, BuildEvent};
use serde::Deserialize;

#[derive(Deserialize)]
struct ReloadState {
    #[serde(default)]
    version: u64,
    #[serde(default)]
    build_error: Option<BuildError>,
}

#[derive(Deserialize)]
struct BuildError {
    #[serde(default)]
    diagnostics: Vec<BuildDiagnostic>,
    #[serde(default)]
    stale: bool,
}

/// Parse the reload-state file's text. `None` when it is not reload state.
pub(super) fn parse(text: &str) -> Option<BuildEvent> {
    let state: ReloadState = serde_json::from_str(text).ok()?;
    Some(match state.build_error {
        Some(error) => BuildEvent {
            version: state.version,
            ok: false,
            stale: error.stale,
            diagnostics: error.diagnostics,
        },
        None => BuildEvent {
            version: state.version,
            ok: true,
            stale: false,
            diagnostics: Vec::new(),
        },
    })
}

/// Read and parse the reload-state file. `None` when it is missing or
/// unreadable, which happens while `autumn dev` rewrites it.
pub(super) async fn read(path: &Path) -> Option<BuildEvent> {
    let text = tokio::fs::read_to_string(path).await.ok()?;
    parse(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_green_build_has_no_diagnostics() {
        let event = parse(r#"{"version":3,"kind":"full"}"#).expect("parse");
        assert_eq!(event.version, 3);
        assert!(event.ok);
        assert!(event.diagnostics.is_empty());
    }

    #[test]
    fn a_failed_build_carries_its_diagnostics() {
        let event = parse(
            r#"{"version":4,"kind":"full","build_error":{"stale":true,"diagnostics":[
                {"code":"E0425","message":"cannot find value `x`","file":"src/main.rs",
                 "line":3,"column":5,"rendered":"error[E0425]: cannot find value `x`"}]}}"#,
        )
        .expect("parse");
        assert!(!event.ok);
        assert!(event.stale);
        assert_eq!(event.diagnostics.len(), 1);
        assert_eq!(event.diagnostics[0].code.as_deref(), Some("E0425"));
        assert_eq!(event.diagnostics[0].line, 3);
    }

    #[test]
    fn text_that_is_not_reload_state_is_ignored() {
        assert_eq!(parse("not json"), None);
        assert_eq!(parse("[1,2]"), None);
    }

    #[tokio::test]
    async fn a_missing_file_reads_as_none() {
        assert_eq!(
            read(Path::new("/nonexistent/autumn/live-reload.json")).await,
            None
        );
    }
}
