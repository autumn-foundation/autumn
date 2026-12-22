//! Options, findings and the report.

use crate::check::Severity;
use serde::Serialize;

use super::route_graph::{RouteGraph, roll_up_wcag};
use super::scanner::Scan;

/// Output format for `autumn a11y verify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// Human-readable text (default).
    Text,
    /// Machine-readable JSON conformance manifest.
    Json,
}

/// Options parsed from CLI flags.
#[derive(Debug, Clone, Copy)]
pub struct A11yVerifyOptions {
    pub format: OutputFormat,
    /// Lower the failure threshold so any finding (Moderate and above) fails.
    /// The current ruleset only emits Serious findings, so a clean run stays
    /// green either way; the flag is honored for forward compatibility and CI
    /// consistency with `autumn i18n check` / `autumn check --a11y`.
    pub strict: bool,
}

/// An accessibility rule in the raw-`html!` catalog. Each maps to a runtime
/// [`autumn check --a11y`](crate::check) rule id and a WCAG success criterion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Rule {
    /// `<img>` with no `alt` attribute.
    ImageAlt,
    /// Form control with no associated label or accessible name.
    Label,
    /// `<button>` with no accessible name.
    ButtonName,
    /// `<a href>` with no accessible name.
    LinkName,
}

impl Rule {
    /// axe-core-style rule id, shared with the runtime lint in [`crate::check`].
    pub(super) const fn rule_id(self) -> &'static str {
        match self {
            Self::ImageAlt => "image-alt",
            Self::Label => "label",
            Self::ButtonName => "button-name",
            Self::LinkName => "link-name",
        }
    }

    /// The WCAG 2.1 success criterion (or criteria) this rule enforces.
    pub(super) const fn wcag(self) -> &'static str {
        match self {
            Self::ImageAlt => "1.1.1",
            Self::Label => "1.3.1 / 3.3.2 / 4.1.2",
            Self::ButtonName => "4.1.2",
            Self::LinkName => "2.4.4 / 4.1.2",
        }
    }

    /// Human-readable description of the violation.
    pub(super) const fn message(self) -> &'static str {
        match self {
            Self::ImageAlt => "raw <img> has no alt attribute",
            Self::Label => {
                "raw form control has no associated <label for=…>, aria-label, or aria-labelledby"
            }
            Self::ButtonName => {
                "raw <button> has no text content and no aria-label/aria-labelledby"
            }
            Self::LinkName => "raw <a href> has no link text and no aria-label/aria-labelledby",
        }
    }

    /// The typed primitive that discharges this obligation at compile time.
    pub(super) const fn hint(self) -> &'static str {
        match self {
            Self::ImageAlt => "use autumn_web::a11y::Img::new(src, alt) / Img::decorative(src)",
            Self::Label => "use autumn_web::a11y::TextField::new(..).label(..)",
            Self::ButtonName => {
                "use autumn_web::a11y::Button::new(name) / Button::icon(icon, name)"
            }
            Self::LinkName => "use autumn_web::a11y::Link::new(href, text) / Link::icon(..)",
        }
    }
}

/// A single accessibility finding, keyed to a WCAG success criterion.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Finding {
    /// Source file, relative to the project root.
    pub file: String,
    /// 1-based line number of the offending element.
    pub line: usize,
    /// The HTML element that triggered the finding (e.g. `img`, `button`).
    pub element: String,
    /// axe-core-style rule id, shared with `autumn check --a11y`.
    pub rule_id: &'static str,
    /// WCAG 2.1 success criterion (or criteria).
    pub wcag: &'static str,
    /// Violation severity.
    #[serde(serialize_with = "serialize_severity")]
    pub severity: Severity,
    /// Human-readable description of what is wrong.
    pub message: &'static str,
    /// The typed primitive that fixes it at compile time.
    pub hint: &'static str,
    /// Routes that statically reach this markup, as `"METHOD /path"`. Empty
    /// when no route handler reaches it (a partial nothing renders, or a call
    /// chain the scan could not resolve). Always serialized, empty included:
    /// an unattributed finding is the one a reader most needs to notice.
    pub routes: Vec<String>,
    /// 0-based column of the element, for attribution only.
    #[serde(skip)]
    pub(super) column: usize,
}

pub(super) fn serialize_severity<S>(severity: &Severity, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&severity.to_string())
}

/// Aggregate counts by severity, plus route coverage.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
pub struct Summary {
    pub critical: usize,
    pub serious: usize,
    pub moderate: usize,
    pub total: usize,
    /// Routes declared in the scanned source. A handler carrying two route
    /// attributes declares two.
    pub routes: usize,
    /// Routes carrying at least one finding.
    pub routes_failing: usize,
    /// Findings no route statically reaches.
    pub unrouted: usize,
}

/// Per-route conformance, one entry per declared route handler.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RouteConformance {
    /// HTTP method from the route attribute (`GET`, `POST`, …).
    pub method: String,
    /// Path **as declared** on the handler. Mount-time prefixes (a `scope`, a
    /// nested router) are applied at runtime and are not resolved here.
    pub path: String,
    /// Handler function name.
    pub handler: String,
    /// Source file, relative to the project root.
    pub file: String,
    /// 1-based line of the handler.
    pub line: usize,
    /// Findings in markup this route statically reaches.
    pub findings: usize,
    /// `"pass"` when the route reaches no finding, else `"fail"`.
    pub status: &'static str,
}

/// Findings rolled up by WCAG success criterion — the conformance view.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WcagCriterion {
    /// WCAG 2.1 success criterion, e.g. `"1.1.1"`.
    pub criterion: String,
    /// Rule ids that breached it, sorted.
    pub rules: Vec<&'static str>,
    /// Findings breaching it.
    pub findings: usize,
}

/// The full result of a verify run — the JSON conformance manifest.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Report {
    /// Number of `.rs` files scanned.
    pub files_scanned: usize,
    /// Number of `html!` blocks discovered and analyzed.
    pub html_blocks: usize,
    /// Declared routes with their conformance status, sorted by path.
    pub routes: Vec<RouteConformance>,
    /// Findings, sorted by file then line.
    pub findings: Vec<Finding>,
    /// Findings rolled up by WCAG success criterion, sorted by criterion.
    pub wcag: Vec<WcagCriterion>,
    pub summary: Summary,
}

impl Report {
    /// Build a report from a completed scan, sorting findings deterministically.
    pub(super) fn from_scan(mut scan: Scan) -> Self {
        scan.findings
            .sort_by(|a, b| (a.file.as_str(), a.line).cmp(&(b.file.as_str(), b.line)));
        let graph = RouteGraph::build(&scan.fns);
        let reaching: Vec<Vec<usize>> = scan
            .findings
            .iter()
            .map(|f| graph.routes_reaching(&f.file, (f.line, f.column)))
            .collect();
        for (finding, hit) in scan.findings.iter_mut().zip(&reaching) {
            finding.routes = graph.display_keys(hit);
        }
        let routes = graph.conformance(&reaching);

        let mut summary = Summary::default();
        for finding in &scan.findings {
            match finding.severity {
                Severity::Critical => summary.critical += 1,
                Severity::Serious => summary.serious += 1,
                Severity::Moderate => summary.moderate += 1,
            }
            if finding.routes.is_empty() {
                summary.unrouted += 1;
            }
        }
        summary.total = scan.findings.len();
        summary.routes = routes.len();
        summary.routes_failing = routes.iter().filter(|r| r.findings > 0).count();

        Self {
            files_scanned: scan.files_scanned,
            html_blocks: scan.html_blocks,
            routes,
            wcag: roll_up_wcag(&scan.findings),
            findings: scan.findings,
            summary,
        }
    }

    /// Process exit code. Non-zero when any finding meets the failure
    /// threshold — Serious by default, lowered to Moderate under `--strict`.
    #[must_use]
    pub fn exit_code(&self, strict: bool) -> i32 {
        let threshold = if strict {
            Severity::Moderate
        } else {
            Severity::Serious
        };
        i32::from(self.findings.iter().any(|f| f.severity >= threshold))
    }
}
