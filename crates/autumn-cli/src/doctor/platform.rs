//! Platform support tier and daemon readiness checks.

use super::types::{CheckResult, CheckStatus};

// ─── Platform support tier (issue #1616) ─────────────────────────────────────

/// Report this platform's support tier, and on Windows the prerequisites and
/// WSL2-only journeys a developer would otherwise discover by hitting them.
///
/// Takes the OS family as a string so the Windows branch is exercised by tests
/// on every host — the branch that matters here is the one this CI never runs.
/// Both branches read [`crate::platform::POLICY`], so doctor cannot describe a
/// policy different from the one the commands enforce.
#[must_use]
pub fn check_platform_support_impl(os: &str) -> CheckResult {
    use crate::platform::{SupportTier, WINDOWS_PREREQUISITES, commands_in_tier};

    if os != "windows" {
        return CheckResult {
            name: "platform_support",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "{os}: every autumn journey runs natively on this platform"
            )),
            hint: None,
        };
    }

    let tier_one = commands_in_tier(SupportTier::Native).join(", ");
    let tier_two = commands_in_tier(SupportTier::Wsl2).join(", ");
    let prerequisites = WINDOWS_PREREQUISITES
        .iter()
        .map(|p| format!("{} needs {}", p.subject, p.requirement))
        .collect::<Vec<_>>()
        .join("; ");

    CheckResult {
        name: "platform_support",
        // Pass, not Warn: Windows is supported and nothing here is a defect. `--strict` fails on any
        // warning, so a warning would make `autumn doctor --strict` exit 1 on every Windows machine.
        status: CheckStatus::Pass,
        detail: Some(format!(
            "windows: Tier 1 (native) — {tier_one}. Tier 2 (WSL2), run these from a \
             WSL2 shell — {tier_two}. Prerequisites: {prerequisites}. Policy: \
             docs/guide/platform-support.md"
        )),
        // `format_check_line` prints a hint only on warn/fail, so the policy pointer is in `detail`.
        hint: None,
    }
}

// ─── Daemon and Windows-service readiness (issue #1639) ──────────────────────

/// What `autumn doctor` found about this project's daemon and, on Windows, its
/// registered service.
///
/// A plain data snapshot so [`check_daemon_service_impl`] is pure and the
/// Windows branch — the one this project's CI almost never runs — is exercised
/// by tests on every host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DaemonServiceReport {
    /// Whether this platform can register an OS service through `autumn`.
    pub service_capable: bool,
    /// The running daemon's pid and endpoint, when one is running.
    pub daemon: Option<(u32, String)>,
    /// The registered service's name and Service Control Manager state.
    pub service: Option<(String, String)>,
    /// Prerequisites the service journey needs that are not satisfied here.
    pub missing_prerequisites: Vec<String>,
}

/// Report whether a daemon or a registered service is running for this project,
/// and what the service journey still needs.
///
/// An operator's first question after `autumn serve install-service` is "is it
/// actually up?", and their first question when it is not is "what is missing?".
/// Answering both here means neither is discovered by reading the event log.
#[must_use]
pub fn check_daemon_service_impl(report: &DaemonServiceReport) -> CheckResult {
    let mut parts = Vec::new();
    match &report.daemon {
        Some((pid, endpoint)) => parts.push(format!("daemon running (pid {pid}) on {endpoint}")),
        None => parts.push("no daemon running for this project".to_owned()),
    }
    if report.service_capable {
        match &report.service {
            Some((name, state)) => parts.push(format!("service `{name}` is {state}")),
            None => parts.push(
                "no OS service registered (`autumn serve install-service` registers one)"
                    .to_owned(),
            ),
        }
    }
    if !report.missing_prerequisites.is_empty() {
        parts.push(format!(
            "for the service journey you would also need: {}",
            report.missing_prerequisites.join("; ")
        ));
    }
    CheckResult {
        name: "daemon_service",
        // Always Pass: no daemon, no registered service and a non-elevated shell (which cannot open
        // the Service Control Manager with `CREATE_SERVICE`) are all normal states. `--strict` fails
        // on any warning, so warning here would fail `autumn doctor --strict` on every unelevated
        // Windows shell. Missing prerequisites are still reported in `detail`.
        status: CheckStatus::Pass,
        detail: Some(parts.join(". ")),
        // `format_check_line` prints a hint only on warn/fail, so the pointer is in `detail`.
        hint: None,
    }
}

/// Gather [`DaemonServiceReport`] for the project in the current directory.
pub(super) fn resolve_daemon_service_report() -> DaemonServiceReport {
    let identity = crate::serve::project_identity_for(None);
    let daemon = crate::serve::running_daemon_summary(None);
    #[cfg(windows)]
    {
        DaemonServiceReport {
            service_capable: true,
            daemon,
            // A failed query reads as "no service": `doctor` only reports, unlike `serve restart`.
            service: crate::service::registered_service_state(&identity)
                .ok()
                .flatten(),
            missing_prerequisites: crate::service::missing_prerequisites(),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = identity;
        DaemonServiceReport {
            // Autumn registers OS services only on Windows; on Unix that is a systemd unit or
            // launchd plist autumn does not write.
            service_capable: false,
            daemon,
            service: None,
            missing_prerequisites: Vec::new(),
        }
    }
}
