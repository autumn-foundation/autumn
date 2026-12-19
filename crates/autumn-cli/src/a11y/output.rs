//! Report output and the `run_in` entry points.

use crate::routes::CargoFeatures;
use std::path::Path;

use super::report::{A11yVerifyOptions, OutputFormat, Report, RouteConformance};
use super::scanner::scan_project_with;

// ── Output ─────────────────────────────────────────────────────────────────

pub(super) const PRIMITIVE_NOTE: &str = "Note: code using the typed autumn_web::a11y primitives is proven \
accessible at compile time and is intentionally not re-scanned. This pass \
targets raw html! markup that bypasses those primitives.";

/// [`run_in_with`], with the default features of each crate only.
#[cfg(test)]
#[must_use]
pub fn run_in(root: &Path, opts: A11yVerifyOptions) -> i32 {
    run_in_with(root, opts, &CargoFeatures::default())
}

/// Verify `root`, print a report, and return the process exit code (non-zero
/// when findings meet the failure threshold). The `autumn a11y verify` command
/// calls this with the resolved project path and `std::process::exit`s on it.
/// `features` are read as on in addition to each crate's default features.
#[must_use]
pub fn run_in_with(root: &Path, opts: A11yVerifyOptions, features: &CargoFeatures) -> i32 {
    // An unreadable scan root fails rather than passing empty, so a CI path typo
    // cannot silently disable the check.
    let scan = match scan_project_with(root, features) {
        Ok(scan) => scan,
        Err(err) => {
            eprintln!("error: cannot read scan path '{}': {err}", root.display());
            return 1;
        }
    };
    for name in &scan.unknown_features {
        eprintln!("warning: feature '{name}' is declared by no scanned crate");
    }
    let report = Report::from_scan(scan);
    match opts.format {
        OutputFormat::Json => print_json(&report),
        OutputFormat::Text => print_text(&report, opts.strict),
    }
    report.exit_code(opts.strict)
}

pub(super) fn print_json(report: &Report) {
    match serde_json::to_string_pretty(report) {
        Ok(json) => println!("{json}"),
        Err(err) => eprintln!("autumn a11y verify: failed to serialize report: {err}"),
    }
}

pub(super) fn print_text(report: &Report, strict: bool) {
    print!("{}", format_text(report, strict));
}

/// Render the human-readable report.
pub(super) fn format_text(report: &Report, strict: bool) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "autumn a11y verify");
    let _ = writeln!(
        out,
        "  scanned {} html! block(s) across {} .rs file(s)",
        report.html_blocks, report.files_scanned
    );
    let _ = writeln!(
        out,
        "  {} route(s) discovered, {} carrying findings",
        report.summary.routes, report.summary.routes_failing
    );
    let _ = writeln!(out, "  {PRIMITIVE_NOTE}");

    if report.findings.is_empty() {
        let _ = writeln!(
            out,
            "\nResult: PASS — no accessibility violations in raw html! markup."
        );
        return out;
    }

    let _ = writeln!(out, "\n  findings:");
    for f in &report.findings {
        let _ = writeln!(
            out,
            "    {}:{}: <{}> [WCAG {}] {} — {}",
            f.file, f.line, f.element, f.wcag, f.severity, f.message
        );
        if !f.routes.is_empty() {
            let _ = writeln!(out, "        routes: {}", f.routes.join(", "));
        }
        let _ = writeln!(out, "        hint: {}", f.hint);
    }

    let failing: Vec<&RouteConformance> = report.routes.iter().filter(|r| r.findings > 0).collect();
    if !failing.is_empty() {
        let _ = writeln!(out, "\n  failing routes:");
        for route in failing {
            let _ = writeln!(
                out,
                "    {} {} ({}) — {} finding(s)",
                route.method, route.path, route.handler, route.findings
            );
        }
    }

    let _ = writeln!(out, "\n  WCAG success criteria breached:");
    for criterion in &report.wcag {
        let _ = writeln!(
            out,
            "    WCAG {} — {} finding(s) [{}]",
            criterion.criterion,
            criterion.findings,
            criterion.rules.join(", ")
        );
    }

    let _ = writeln!(
        out,
        "\n  summary: {} Critical, {} Serious, {} Moderate ({} total, {} not reached by any route)",
        report.summary.critical,
        report.summary.serious,
        report.summary.moderate,
        report.summary.total,
        report.summary.unrouted,
    );
    if report.exit_code(strict) == 0 {
        let _ = writeln!(
            out,
            "Result: PASS with findings — below the failure threshold."
        );
    } else {
        let _ = writeln!(
            out,
            "Result: FAIL — fix the accessibility violations above (or use the typed primitives)."
        );
    }
    out
}
