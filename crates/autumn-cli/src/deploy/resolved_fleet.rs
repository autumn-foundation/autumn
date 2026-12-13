//! Resolved fleet, deploy steps and preflight checks.

use autumn_web::config::DeployConfig;

use super::resolved::{ResolvedDeployConfig, deploy_host_list};
use super::types::{DEPLOY_HOST_MISSING_DETAIL, DEPLOY_HOST_MISSING_HINT};

/// An ordered fleet of deploy targets, each a fully-resolved
/// [`ResolvedDeployConfig`] (issue #1621, AC-1).
///
/// The elements differ **only** in `host` and its group `role`: the shared shape (the `app_name` →
/// `app_dir` → `service_name` chain, the TLS-requires-host rejection, profile
/// trimming) is resolved ONCE through [`ResolvedDeployConfig::resolve`] and then
/// cloned per host. That is what makes a one-entry `hosts` list byte-for-byte the
/// historical single-server deploy *by construction* rather than by review —
/// everything below `exec::SshTarget::from_resolved` keeps working unchanged.
///
/// The list is never empty and is always in declaration (rollout) order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFleet {
    /// The resolved targets, in rollout order. Guaranteed non-empty.
    pub hosts: Vec<ResolvedDeployConfig>,
}

impl ResolvedFleet {
    /// Resolve a [`DeployConfig`] into an ordered fleet against the project name.
    ///
    /// Validation runs first, in the documented order (mutual exclusion → blank
    /// entry → duplicate entry → no target at all), so a malformed fleet is
    /// refused before any host is touched.
    ///
    /// # Errors
    ///
    /// Returns a message when [`deploy_host_list`] rejects the host spelling(s),
    /// when neither `host` nor `hosts` configures a target, or when
    /// [`ResolvedDeployConfig::resolve`] rejects the shared shape (e.g.
    /// `[deploy.tls] enabled = true` with no `host`).
    // `deploy up` does not use this: it builds the fleet with [`Self::from_targets`], so a
    // config with no target fails in the preflight report (`ssh_reachability`) instead of
    // here. `status` and `maintenance` use this.
    pub fn resolve(cfg: &DeployConfig, project_name: &str) -> Result<Self, String> {
        let addresses = deploy_host_list(cfg)?;
        if addresses.is_empty() {
            // The shared strings, so `deploy check`, `doctor` and this report the case alike.
            return Err(format!(
                "{DEPLOY_HOST_MISSING_DETAIL}: {DEPLOY_HOST_MISSING_HINT}"
            ));
        }

        let shared = ResolvedDeployConfig::resolve(cfg, project_name)?;
        Ok(Self::from_targets(&shared, &addresses))
    }

    /// Build a fleet from an ALREADY-resolved shared config plus the ordered
    /// address list from [`deploy_host_list`].
    ///
    /// The elements differ only in `host` and `role`, so a one-entry list is byte-for-byte
    /// today's single-server deploy **by construction**. An empty or single-entry
    /// list keeps `shared` verbatim — including a `None` host — so a config with no
    /// target still flows into the normal preflight report rather than being
    /// special-cased here.
    ///
    /// Each host gets its `[[deploy.groups]]` role from
    /// [`ResolvedDeployConfig::group_roles`].
    #[must_use]
    pub fn from_targets(shared: &ResolvedDeployConfig, addresses: &[String]) -> Self {
        let role_of = |host: Option<&str>| {
            host.and_then(|host| {
                shared
                    .group_roles
                    .iter()
                    .find(|g| g.host == host)
                    .map(|g| g.role.clone())
            })
        };
        if addresses.len() <= 1 {
            let host = addresses.first().cloned().or_else(|| shared.host.clone());
            return Self {
                hosts: vec![ResolvedDeployConfig {
                    role: role_of(host.as_deref()),
                    host,
                    ..shared.clone()
                }],
            };
        }
        Self {
            hosts: addresses
                .iter()
                .map(|host| ResolvedDeployConfig {
                    host: Some(host.clone()),
                    role: role_of(Some(host)),
                    ..shared.clone()
                })
                .collect(),
        }
    }

    /// Whether this fleet is a single server — the shape every pre-#1621 config
    /// resolves to, and the one that must behave identically to today.
    ///
    /// This answers "how many hosts is this RUN targeting?", which is **not** the
    /// same question as "is this the byte-identical pre-#1621 single-host deploy?" —
    /// a three-host config narrowed by `--only` to one host is a one-host fleet but
    /// not a single-host deploy. Use [`is_single_host_deploy`] for the latter.
    #[must_use]
    pub const fn is_single(&self) -> bool {
        self.hosts.len() == 1
    }
}

/// Whether this run is the genuine pre-#1621 **single-host deploy**: the config
/// declares ONE host and `--only` has not narrowed anything (issue #1621, AC-1).
///
/// This is the one predicate every "does this run keep the pre-#1621 shape?"
/// decision asks, so those decisions can never drift apart. It is deliberately
/// stricter than [`ResolvedFleet::is_single`]: a three-host fleet narrowed to one
/// host resolves to a one-host `ResolvedFleet`, but it is NOT a single-host deploy —
/// the other two hosts exist and are on another release, so the run keeps the fleet
/// vocabulary, the state table, the compensation semantics, and — the reason this
/// was extracted — **host attribution on every message**. An unattributed refusal
/// during a `--only` repair is exactly the wrong output at exactly the wrong moment.
/// See [`FleetUpInput::configured_host_count`].
///
/// Asked at three sites: the rollout driver ([`run_up_with`]), the per-host probe
/// refusals ([`probe_host_for_up`]), and the preflight report
/// ([`collect_fleet_preflight`]). [`run_rollback`] deliberately still branches on
/// `is_single()` alone — that is a choice of which CODE PATH runs, not of how a
/// message is worded, and narrowing a rollback to one host genuinely is a
/// single-host rollback; it is tracked separately.
///
/// [`FleetUpInput::configured_host_count`]: super::up::FleetUpInput::configured_host_count
/// [`collect_fleet_preflight`]: super::preflight_run::collect_fleet_preflight
/// [`run_rollback`]: super::rollback::run_rollback
/// [`probe_host_for_up`]: super::up::probe_host_for_up
/// [`run_up_with`]: super::up_with::run_up_with
pub(super) const fn is_single_host_deploy(
    fleet: &ResolvedFleet,
    configured_host_count: usize,
) -> bool {
    fleet.is_single() && configured_host_count <= 1
}

/// A single ordered step in a deploy or rollback plan. Purely descriptive — a
/// plan is rendered, never executed, in this slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployStep {
    /// Short label (a few words) naming the step.
    pub label: &'static str,
    /// One-line description of what the step does.
    pub description: String,
}

impl DeployStep {
    pub(super) fn new(label: &'static str, description: impl Into<String>) -> Self {
        Self {
            label,
            description: description.into(),
        }
    }
}

/// Result of a single preflight grader. Shared by `autumn deploy check` and
/// `autumn doctor` so both surfaces grade identically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreflightCheck {
    /// Short stable identifier for the check.
    ///
    /// **Deliberately still `&'static str`.** It is the operator-visible key in
    /// `autumn doctor --json`, so it must not become host-specific; a fleet names
    /// the host in [`Self::scope`] instead. (Making it dynamic would need a
    /// `Cow`/`Box::leak` — an unbounded per-host-per-run leak clippy will not flag
    /// — and would change a published contract for no gain.)
    pub name: &'static str,
    /// Which fleet host this grader graded, when that is a meaningful question
    /// (issue #1621, plan §5.2).
    ///
    /// `Some(host)` only for a per-host grader in a fleet of MORE THAN ONE host;
    /// `None` for every project-wide grader and for every check in a single-host
    /// deploy — which is what keeps single-host output byte-identical to pre-#1621
    /// (AC-1). [`preflight_label`] is the single place it is rendered.
    ///
    /// [`preflight_label`]: super::preflight_run::preflight_label
    pub scope: Option<String>,
    /// Whether the check passed.
    pub passed: bool,
    /// Whether the check could not be verified here and is deliberately
    /// **deferred to the service's own runtime** (e.g. an env/interpolation
    /// indirected `[media.ffmpeg] bin` the deploy side must not guess). A
    /// deferred check is non-passing but **non-blocking** — it is surfaced as a
    /// warning and never aborts a deploy, distinct from an honest failure. See
    /// [`PreflightCheck::blocking`].
    pub deferred: bool,
    /// Human-readable detail (what was found).
    pub detail: String,
    /// One-line remediation hint shown on failure.
    pub hint: Option<&'static str>,
}

impl PreflightCheck {
    pub(super) fn pass(name: &'static str, detail: impl Into<String>) -> Self {
        Self {
            name,
            scope: None,
            passed: true,
            deferred: false,
            detail: detail.into(),
            hint: None,
        }
    }

    pub(super) fn fail(name: &'static str, detail: impl Into<String>, hint: &'static str) -> Self {
        Self {
            name,
            scope: None,
            passed: false,
            deferred: false,
            detail: detail.into(),
            hint: Some(hint),
        }
    }

    /// Attach the fleet host this check graded (issue #1621).
    ///
    /// Always called with `None` for a single-host fleet, so the rendered line is
    /// byte-identical to pre-#1621.
    #[must_use]
    pub(super) fn scoped(mut self, scope: Option<String>) -> Self {
        self.scope = scope;
        self
    }

    /// Whether this check must abort the deploy. A check blocks only when it
    /// genuinely failed — a **deferred** check (non-passing, but resolved in the
    /// service's own runtime environment) is surfaced as a warning and never
    /// blocks. This is the single predicate every preflight gate keys on so a
    /// deferred outcome can never silently pass *or* hard-fail a deploy.
    #[must_use]
    pub const fn blocking(&self) -> bool {
        !self.passed && !self.deferred
    }
}
