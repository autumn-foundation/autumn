//! `autumn openapi export` — emit the app's `OpenAPI` document without booting it.
//!
//! Compiles the target binary (debug profile), runs it with
//! `AUTUMN_DUMP_OPENAPI=1`, and captures the generated `OpenAPI` 3.1 JSON from its
//! stdout — the same no-boot child-process protocol `autumn routes` uses. No
//! HTTP port is bound and no database is touched.
//!
//! The app builds that document through the exact pair the `/openapi.json` route
//! uses, so what this command writes is what the running server serves. That
//! makes the output directly consumable by the standard `OpenAPI` toolchain:
//!
//! ```text
//! autumn openapi export --out openapi.json
//! npx openapi-typescript openapi.json -o src/api.d.ts
//! ```
//!
//! `--check <path>` re-exports and compares against a committed copy, so a
//! contract change that was not reviewed fails CI instead of shipping.

use std::path::{Path, PathBuf};
use std::process::Command;

use autumn_web::openapi::{OpaqueSchema, OpenApiSpec, opaque_component_schemas};

use crate::exit::Exit;
use crate::routes::{
    AppBinaryError, CargoFeatures, CargoProfile, clear_other_dump_modes, compile_binary_with,
    find_binary_in_profile,
};

/// The env var selecting the app binary's OpenAPI-document dump mode.
pub const DUMP_ENV: &str = "AUTUMN_DUMP_OPENAPI";

/// Options controlling `autumn openapi export`.
pub struct ExportOptions<'a> {
    pub package: Option<&'a str>,
    /// Binary target name for packages that expose multiple bin targets.
    pub bin: Option<&'a str>,
    /// Write the document here instead of stdout.
    pub out: Option<&'a Path>,
    /// Compare against this committed document and fail on drift.
    pub check: Option<&'a Path>,
    /// Fail when any component schema degraded to the opaque placeholder.
    pub strict: bool,
    pub features: CargoFeatures,
    /// Build and run the release binary instead of the debug one.
    ///
    /// A route or schema behind `#[cfg(not(debug_assertions))]` exists only in
    /// the release build, so a debug-built export describes a contract the
    /// deployed binary does not serve — and `--check` would pass against it.
    /// Mirrors the profile flag the other manifest commands take.
    pub release: bool,
}

/// Why `autumn openapi export` failed.
#[derive(Debug, thiserror::Error)]
pub enum OpenApiError {
    /// The app could not be built or run, or its dump failed.
    #[error(transparent)]
    App(#[from] AppBinaryError),
    /// The app says it has no spec. The reason is the text after the marker.
    #[error("{}", unavailable_message(.0))]
    Unavailable(String),
    /// The app printed a document that is not an `OpenAPI` spec.
    #[error("\u{2717} Failed to parse the emitted OpenAPI document: {0}")]
    Parse(#[source] serde_json::Error),
    /// `--check` cannot read the committed document.
    #[error(
        "\u{2717} Cannot read {} for --check: {source}\n  Write it first: autumn openapi export \
         --out {}",
        path.display(),
        path.display()
    )]
    CheckRead {
        /// The committed document.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The committed document, or the export, is not JSON.
    #[error("\u{2717} {} is not valid JSON", .0.display())]
    CheckNotJson(PathBuf),
    /// The export differs from the committed document.
    #[error("{}", drift_message(path, changes))]
    Drift {
        /// The committed document.
        path: PathBuf,
        /// What changed, from [`describe_drift`].
        changes: Vec<String>,
    },
    /// The directory for `--out` cannot be created.
    #[error("\u{2717} Failed to create {}: {source}", path.display())]
    CreateDir {
        /// The directory.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The `--out` file cannot be written.
    #[error("\u{2717} Failed to write {}: {source}", path.display())]
    Write {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// `--strict`, and this many component schemas are opaque.
    #[error("\u{2717} --strict: {0} opaque component schema(s) in the exported spec")]
    Strict(usize),
}

impl From<OpenApiError> for Exit {
    fn from(error: OpenApiError) -> Self {
        match error {
            OpenApiError::App(app) => app.into(),
            other => Self::failure(other.to_string()),
        }
    }
}

/// The message for an app with no spec: the reason, then the remedy for
/// that cause only.
fn unavailable_message(reason: &str) -> String {
    let remedy = if reason == autumn_web::openapi::OPENAPI_UNAVAILABLE_FEATURE {
        "  Enable it in the app's Cargo.toml:\n      autumn-web = { version = \"..\", features = \
         [\"openapi\"] }"
    } else {
        "  Configure it in main():\n      .openapi(OpenApiConfig::new(\"My API\", \"1.0.0\"))"
    };
    format!("\u{2717} No OpenAPI spec to export: {reason}.\n\n{remedy}")
}

/// The message for a committed document that is out of date.
fn drift_message(path: &Path, changes: &[String]) -> String {
    let mut out = format!(
        "\u{2717} {} is out of date \u{2014} the API contract changed.",
        path.display()
    );
    for line in changes {
        out.push_str("\n    ");
        out.push_str(line);
    }
    out.push_str("\n\n  Regenerate and review the diff: autumn openapi export --out ");
    out.push_str(&path.display().to_string());
    out
}

/// Run `autumn openapi export`.
///
/// # Errors
///
/// An [`OpenApiError`] when the app has no spec, the export fails, or a
/// check fails.
pub fn run(opts: &ExportOptions<'_>) -> Result<(), OpenApiError> {
    eprintln!("\u{1F342} autumn openapi export\n");

    let spec_json = dump_spec(opts)?;
    export(opts, &spec_json)
}

/// Report on, write or check the exported document.
fn export(opts: &ExportOptions<'_>, spec_json: &str) -> Result<(), OpenApiError> {
    // Parse for the quality report only — the bytes written out are the child's
    // verbatim, so `--check` compares exactly what a previous run committed.
    let spec = serde_json::from_str::<OpenApiSpec>(spec_json).map_err(OpenApiError::Parse)?;
    let report = opaque_component_schemas(&spec);
    report_opaque_schemas(&report);

    match (opts.check, opts.out) {
        (Some(path), _) => run_check(path, spec_json, &report, opts.strict),
        (None, Some(path)) => {
            write_spec(path, spec_json)?;
            eprintln!("\u{2713} OpenAPI spec written \u{2192} {}", path.display());
            check_strict(&report, opts.strict)
        }
        (None, None) => {
            print!("{spec_json}");
            check_strict(&report, opts.strict)
        }
    }
}

/// Build the app and read its `OpenAPI` dump, failing with an actionable
/// message when the binary has no spec to give.
fn dump_spec(opts: &ExportOptions<'_>) -> Result<String, OpenApiError> {
    // Build and locate under the SAME profile: a command that builds then runs
    // must agree with itself about which binary it means.
    let profile = CargoProfile::from_release(opts.release);
    compile_binary_with(opts.package, opts.bin, &opts.features, &profile)?;
    let binary = find_binary_in_profile(opts.package, opts.bin, &profile)?;
    read_dump(&binary)
}

/// Run `binary` in the `OpenAPI` dump mode and return what it printed.
fn read_dump(binary: &Path) -> Result<String, OpenApiError> {
    // `AppBuilder::run` checks `AUTUMN_BUILD_STATIC` and `AUTUMN_DUMP_ROUTES` before the OpenAPI
    // mode, so clear them: if inherited, the child would print something else (#2370).
    let mut command = Command::new(binary);
    command.env(DUMP_ENV, "1");
    clear_other_dump_modes(&mut command, DUMP_ENV);
    let output = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|source| AppBinaryError::Spawn {
            binary: binary.to_path_buf(),
            source,
        })?;

    // stderr is captured to scan for the unavailable marker; every other line is forwarded so
    // config or telemetry warnings stay visible when the export fails.
    let stderr = String::from_utf8_lossy(&output.stderr);
    for line in stderr
        .lines()
        .filter(|l| !l.contains(autumn_web::openapi::OPENAPI_UNAVAILABLE_MARKER))
    {
        eprintln!("{line}");
    }

    // The app reports "I have no spec" on a marker rather than by failing to
    // print JSON, so the two causes get distinct, fixable advice instead of a
    // parse error on empty stdout.
    if let Some(reason) = unavailable_reason(&stderr) {
        return Err(OpenApiError::Unavailable(reason.to_owned()));
    }

    if !output.status.success() {
        return Err(AppBinaryError::DumpFailed {
            status: output.status,
            what: "the OpenAPI spec".to_owned(),
        }
        .into());
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The reason text following the unavailable marker, if the child emitted it.
pub fn unavailable_reason(stderr: &str) -> Option<&str> {
    stderr.lines().find_map(|line| {
        line.split_once(autumn_web::openapi::OPENAPI_UNAVAILABLE_MARKER)
            .map(|(_, reason)| reason.trim())
    })
}

/// Print the opaque-component report to stderr (never stdout, which may be
/// carrying the document itself).
fn report_opaque_schemas(report: &[OpaqueSchema]) {
    if report.is_empty() {
        return;
    }
    eprintln!(
        "\u{26A0} {} component schema(s) have no field-level type and export as an \
         opaque object:",
        report.len()
    );
    for entry in report {
        if entry.referenced_by.is_empty() {
            eprintln!("    {}", entry.schema);
        } else {
            eprintln!(
                "    {} \u{2190} {}",
                entry.schema,
                entry.referenced_by.join(", ")
            );
        }
    }
    eprintln!(
        "\n  A client generated from this spec sees `unknown` (TypeScript) or \
         `serde_json::Value` (Rust)\n  for each of them. Add \
         `#[derive(OpenApiSchema)]` to the type, or register a hand-written\n  \
         schema with `OpenApiConfig::register_schema`.\n"
    );
}

/// Compare a freshly exported document against a committed one.
fn run_check(
    path: &Path,
    spec_json: &str,
    report: &[OpaqueSchema],
    strict: bool,
) -> Result<(), OpenApiError> {
    let committed = std::fs::read_to_string(path).map_err(|source| OpenApiError::CheckRead {
        path: path.to_path_buf(),
        source,
    })?;

    // Compare parsed values, not bytes: a committed file that differs only in
    // trailing newline or indentation is not a contract change, and failing CI
    // over one would train people to ignore this gate.
    let (Ok(lhs), Ok(rhs)) = (
        serde_json::from_str::<serde_json::Value>(&committed),
        serde_json::from_str::<serde_json::Value>(spec_json),
    ) else {
        return Err(OpenApiError::CheckNotJson(path.to_path_buf()));
    };

    if lhs == rhs {
        eprintln!("\u{2713} {} is up to date", path.display());
        return check_strict(report, strict);
    }

    Err(OpenApiError::Drift {
        path: path.to_path_buf(),
        changes: describe_drift(&lhs, &rhs),
    })
}

/// A short, human-readable summary of how two spec documents differ.
///
/// Deliberately operation-level rather than a full JSON diff: "which endpoints
/// appeared, vanished or changed shape" is the question a reviewer is actually
/// asking, and the file diff is one command away for the rest.
pub fn describe_drift(committed: &serde_json::Value, current: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();

    let ops = |doc: &serde_json::Value| -> std::collections::BTreeMap<String, serde_json::Value> {
        let mut map = std::collections::BTreeMap::new();
        if let Some(paths) = doc.get("paths").and_then(serde_json::Value::as_object) {
            for (path, item) in paths {
                if let Some(methods) = item.as_object() {
                    for (method, operation) in methods {
                        map.insert(
                            format!("{} {path}", method.to_uppercase()),
                            operation.clone(),
                        );
                    }
                }
            }
        }
        map
    };

    let before = ops(committed);
    let after = ops(current);

    for key in after.keys().filter(|k| !before.contains_key(*k)) {
        out.push(format!("+ {key}"));
    }
    for key in before.keys().filter(|k| !after.contains_key(*k)) {
        out.push(format!("- {key}"));
    }
    for (key, value) in &before {
        if after.get(key).is_some_and(|current| current != value) {
            out.push(format!("~ {key}"));
        }
    }

    // Operations can be identical while the schemas they `$ref` changed, so say
    // so rather than reporting "out of date" with an empty explanation.
    if out.is_empty() {
        out.push("component schemas or document metadata changed".to_owned());
    }
    out
}

fn write_spec(path: &Path, spec_json: &str) -> Result<(), OpenApiError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|source| OpenApiError::CreateDir {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    std::fs::write(path, spec_json).map_err(|source| OpenApiError::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// Fail when `--strict` was passed and the spec has opaque components.
const fn check_strict(report: &[OpaqueSchema], strict: bool) -> Result<(), OpenApiError> {
    if strict && !report.is_empty() {
        return Err(OpenApiError::Strict(report.len()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn a_dump_that_fails_or_cannot_start_keeps_the_app_error() {
        let missing = read_dump(Path::new("/nonexistent/app")).expect_err("no binary");
        assert!(matches!(
            missing,
            OpenApiError::App(AppBinaryError::Spawn { .. })
        ));
        let failed = read_dump(Path::new("false")).expect_err("exit 1");
        let exit = Exit::from(failed);
        assert_eq!(exit.code(), 1);
        assert_eq!(
            exit.message(),
            Some(
                "\u{2717} Binary exited with status exit status: 1 while dumping the OpenAPI spec"
            )
        );
        assert_eq!(read_dump(Path::new("true")).expect("exit 0"), "");
    }

    #[test]
    fn an_unavailable_spec_names_the_remedy_for_its_cause() {
        let feature =
            OpenApiError::Unavailable(autumn_web::openapi::OPENAPI_UNAVAILABLE_FEATURE.to_owned())
                .to_string();
        assert!(feature.ends_with("features = [\"openapi\"] }"), "{feature}");
        assert!(!feature.contains("Configure it"));
        let config = OpenApiError::Unavailable("no config".to_owned()).to_string();
        assert!(config.starts_with("\u{2717} No OpenAPI spec to export: no config.\n\n"));
        assert!(config.ends_with(".openapi(OpenApiConfig::new(\"My API\", \"1.0.0\"))"));
    }

    #[test]
    fn drift_lists_each_change_then_the_fix() {
        let message = OpenApiError::Drift {
            path: PathBuf::from("openapi.json"),
            changes: vec!["+ GET /a".to_owned(), "- GET /b".to_owned()],
        }
        .to_string();
        assert_eq!(
            message,
            "\u{2717} openapi.json is out of date \u{2014} the API contract changed.\n    + GET \
             /a\n    - GET /b\n\n  Regenerate and review the diff: autumn openapi export --out \
             openapi.json"
        );
    }

    #[test]
    fn strict_fails_only_with_opaque_components() {
        let opaque = OpaqueSchema {
            schema: "Blob".to_owned(),
            referenced_by: Vec::new(),
        };
        assert!(check_strict(&[], true).is_ok());
        assert!(check_strict(std::slice::from_ref(&opaque), false).is_ok());
        assert!(matches!(
            check_strict(&[opaque], true),
            Err(OpenApiError::Strict(1))
        ));
    }

    #[test]
    fn reads_the_reason_after_the_marker() {
        let stderr = format!(
            "some unrelated log\n{}this app never called `.openapi(..)`\n",
            autumn_web::openapi::OPENAPI_UNAVAILABLE_MARKER
        );
        assert_eq!(
            unavailable_reason(&stderr),
            Some("this app never called `.openapi(..)`")
        );
    }

    #[test]
    fn no_marker_means_available() {
        assert_eq!(unavailable_reason("just a warning\n"), None);
    }

    fn doc(paths: &serde_json::Value) -> serde_json::Value {
        json!({ "openapi": "3.1.0", "paths": paths })
    }

    #[test]
    fn reports_added_and_removed_operations() {
        let before = doc(&json!({ "/a": { "get": { "operationId": "a" } } }));
        let after = doc(&json!({ "/b": { "post": { "operationId": "b" } } }));
        let drift = describe_drift(&before, &after);
        assert!(drift.contains(&"+ POST /b".to_owned()), "{drift:?}");
        assert!(drift.contains(&"- GET /a".to_owned()), "{drift:?}");
    }

    #[test]
    fn reports_a_changed_operation() {
        let before = doc(&json!({ "/a": { "get": { "operationId": "a" } } }));
        let after = doc(&json!({ "/a": { "get": { "operationId": "a", "deprecated": true } } }));
        assert_eq!(describe_drift(&before, &after), vec!["~ GET /a".to_owned()]);
    }

    #[test]
    fn falls_back_to_a_generic_note_when_only_components_moved() {
        let before = doc(&json!({ "/a": { "get": { "operationId": "a" } } }));
        let after = doc(&json!({ "/a": { "get": { "operationId": "a" } } }));
        // Same operations: the caller only reaches this when the documents
        // differ elsewhere, and an empty explanation would be useless.
        assert_eq!(
            describe_drift(&before, &after),
            vec!["component schemas or document metadata changed".to_owned()]
        );
    }
}
