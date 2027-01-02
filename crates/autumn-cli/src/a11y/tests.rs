mod call_shapes;
mod cfg_attr;
mod cfg_gates;
mod dynamic_limits;
mod hidden_and_names;
mod names;
mod route_attribution;
mod rules;
mod scope;
mod workspace_features;

use std::collections::BTreeSet;
use std::path::Path;
use std::str::FromStr as _;

use proc_macro2::TokenStream;

use crate::check::Severity;
use crate::routes::CargoFeatures;

use super::features::{declared_features, enabled_features, host_cfg};
use super::gates::gate_ends;
use super::output::{format_text, run_in, run_in_with};
use super::report::{A11yVerifyOptions, Finding, OutputFormat, Report};
use super::scanner::{Scan, scan_project, scan_project_with};
use super::source::{module_dir, scan_source, scan_source_with};

/// Scan a single `html!`-bearing source snippet and return its findings.
fn findings_for(src: &str) -> Vec<Finding> {
    let mut scan = Scan::default();
    scan_source(src, "view.rs", &mut scan);
    scan.findings
}

/// The set of rule ids flagged for a snippet.
fn rule_ids(src: &str) -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = findings_for(src).iter().map(|f| f.rule_id).collect();
    ids.sort_unstable();
    ids
}

fn wrap(markup: &str) -> String {
    format!("fn view() {{ let _ = html! {{ {markup} }}; }}")
}

/// `html_lazy!` writes the same markup as `html!`, into the block it is in.
#[test]
fn an_html_lazy_block_is_read_like_an_html_block() {
    let src = wrap("button {} ").replace("html!", "html_lazy!");
    assert_eq!(rule_ids(&src), ["button-name"]);
    let nested = wrap("div { (html_lazy! { button {} }) }");
    assert_eq!(rule_ids(&nested), ["button-name"]);
    assert!(rule_ids(&src.replace("{} ", "{ \"Save\" }")).is_empty());
}

// Helpers that more than one test module calls.

/// [`report_for`], with `cfg(feature = "…")` read against `features`.
fn report_with_features(files: &[(&str, &str)], features: &[&str]) -> Report {
    let features: BTreeSet<String> = features.iter().map(|f| (*f).to_owned()).collect();
    let mut scan = Scan::default();
    for (name, src) in files {
        scan_source_with(src, name, Some(&features), &mut scan);
        scan.files_scanned += 1;
    }
    Report::from_scan(scan)
}

/// The routes of the single finding, with `features` on.
fn routes_with_features(src: &str, features: &[&str]) -> Vec<String> {
    let report = report_with_features(&[("views.rs", src)], features);
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    report.findings[0].routes.clone()
}

const CFG_GATED: &str = r#"
        #[get("/a")]
        async fn a() -> Html {
            #[cfg(feature = "admin")]
            let side = sidebar();
            html! { span { "a" } }
        }

        fn sidebar() -> Html { html! { img src="/x.png"; } }
    "#;

#[test]
fn a_call_gated_on_an_off_feature_is_not_a_call_edge() {
    assert!(routes_with_features(CFG_GATED, &["db"]).is_empty());
}

/// A crate in a temp dir: a manifest with `default = ["db"]` and an
/// `admin` feature, and [`CFG_GATED`] as its only view.
fn cfg_crate() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [features]\ndefault = [\"db\"]\ndb = []\nadmin = []\n",
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/views.rs"), CFG_GATED).unwrap();
    dir
}

fn routes_in(root: &Path, features: &CargoFeatures) -> Vec<String> {
    let report = Report::from_scan(scan_project_with(root, features).unwrap());
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    report.findings[0].routes.clone()
}

/// Build a full report from one or more in-memory `(file, source)` pairs.
fn report_for(files: &[(&str, &str)]) -> Report {
    let mut scan = Scan::default();
    for (name, src) in files {
        scan_source(src, name, &mut scan);
        scan.files_scanned += 1;
    }
    Report::from_scan(scan)
}

/// The routes attributed to the single finding of a one-file report.
fn routes_of_only_finding(files: &[(&str, &str)]) -> Vec<String> {
    let report = report_for(files);
    assert_eq!(report.findings.len(), 1, "{:?}", report.findings);
    report.findings[0].routes.clone()
}

fn with_features(features: &[&str]) -> CargoFeatures {
    CargoFeatures {
        features: features.iter().map(|f| (*f).to_owned()).collect(),
        ..CargoFeatures::default()
    }
}
