//! The `[deploy]` section.

use serde::Deserialize;

use super::defaults::{
    default_deploy_keep_releases, default_deploy_profile, default_deploy_readiness_timeout_secs,
    default_deploy_ssh_port, default_deploy_user,
};
use super::roles::RoleName;

/// Opt-in TLS termination at the deploy-managed reverse proxy (`[deploy.tls]`
/// table, issue #1969).
///
/// Absent/disabled by default, so a deploy without this table is byte-for-byte
/// the historical HTTP-only behavior. When `enabled = true`, `autumn deploy`
/// wires the public `host` into kamal-proxy (`--host`/`--tls`) so the proxy
/// terminates TLS on 443 with an automatic Let's Encrypt certificate.
///
/// TLS terminates at the PROXY only — the app itself keeps serving plain HTTP on
/// its private loopback port, and its readiness/health probes are unaffected. Do
/// NOT also enable in-process `[server.tls]`/ACME on a deploy-managed app.
///
/// # `autumn.toml` example
///
/// ```toml
/// [deploy.tls]
/// enabled = true
/// host = "app.example.com"
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DeployTlsConfig {
    /// Whether the deploy-managed proxy terminates TLS on 443. Default: `false`
    /// (HTTP-only, unchanged behavior).
    #[serde(default)]
    pub enabled: bool,

    /// Public hostname the certificate is issued for (the DNS name pointing at
    /// the server). Required when `enabled = true`; enforced at resolve time by
    /// the CLI's `ResolvedDeployConfig::resolve`.
    #[serde(default)]
    pub host: Option<String>,
}

/// The post-cutover bake (`[deploy.bake]`, issue #3069).
///
/// After each host cuts over, `autumn deploy up` samples the new release's
/// `/actuator/metrics` for `duration_secs`. It rolls the host back when the
/// 5xx ratio or the latency is above the limit. The bake is off by default.
///
/// ```toml
/// [deploy.bake]
/// duration_secs = 300      # 0 turns the bake off (default: 0)
/// interval_secs = 10       # time between samples (default: 10)
/// min_requests = 20        # fewest responses for a verdict (default: 20)
/// max_error_rate = 0.01    # default: from [[slo]], else 0.05
/// max_p99_ms = 500         # default: from [[slo]], else no latency check
/// ```
///
/// When `max_error_rate` is not set, the limit comes from the `[[slo]]`
/// availability objectives with no `route`: the error ratio that burns the
/// budget at 14.4×. When `max_p99_ms` is not set, it comes from the `[[slo]]`
/// latency objectives with no `route`.
#[derive(Debug, Clone, Deserialize)]
pub struct DeployBakeConfig {
    /// Bake time in seconds after each host cuts over. `0` turns the bake
    /// off. Default: `0`.
    #[serde(default)]
    pub duration_secs: u64,
    /// Seconds between metric samples. Default: `10`.
    #[serde(default = "default_deploy_bake_interval_secs")]
    pub interval_secs: u64,
    /// The fewest new responses before the bake gives a verdict. Thin
    /// traffic never causes a rollback. Default: `20`.
    #[serde(default = "default_deploy_bake_min_requests")]
    pub min_requests: u64,
    /// The highest 5xx ratio, from `0.0` to `1.0`.
    #[serde(default)]
    pub max_error_rate: Option<f64>,
    /// The highest p99 latency, in milliseconds.
    #[serde(default)]
    pub max_p99_ms: Option<u64>,
}

pub(super) const fn default_deploy_bake_interval_secs() -> u64 {
    10
}

pub(super) const fn default_deploy_bake_min_requests() -> u64 {
    20
}

impl Default for DeployBakeConfig {
    fn default() -> Self {
        Self {
            duration_secs: 0,
            interval_secs: default_deploy_bake_interval_secs(),
            min_requests: default_deploy_bake_min_requests(),
            max_error_rate: None,
            max_p99_ms: None,
        }
    }
}

/// Push-button VPS deploy settings (`[deploy]` section, issue #1607).
///
/// Describes the SSH-reachable target server and the remote install layout for
/// `autumn deploy`'s zero-downtime rollout. Everything except `host` has a
/// sensible default, and `app_name`/`app_dir`/`service_name` are resolved from
/// the project's package name at deploy time (not during deserialization) so an
/// unset value stays `None` here.
///
/// # `autumn.toml` example
///
/// ```toml
/// [deploy]
/// host = "203.0.113.10"      # required at deploy time; SSH-reachable address
/// # hosts = ["10.0.0.1", "10.0.0.2"]  # fleet alternative to `host` (#1621);
/// #                                   # mutually exclusive with it, and the
/// #                                   # order is the rollout order
/// user = "deploy"            # SSH user (default: "root")
/// ssh_port = 22              # SSH port (default: 22)
/// app_name = "myapp"         # default: the crate's package name
/// app_dir = "/srv/myapp"     # default: /srv/autumn/{app_name}
/// service_name = "myapp"     # systemd unit name; default: {app_name}
/// readiness_timeout_secs = 60 # readiness window before rollback (default: 60)
/// keep_releases = 3          # releases retained on the host (default: 3)
/// profile = "prod"           # profile the deployed app runs under (default: "prod")
/// install_proxy = true       # install the reverse proxy on a bare host (default: true)
/// ```
#[derive(Debug, Clone, Deserialize)]
pub struct DeployConfig {
    /// SSH-reachable address (hostname or IP) of the target server.
    ///
    /// Use an IPv6 address without brackets (a zone such as `%eth0` is
    /// permitted), or a host name or IPv4 address. A name uses only ASCII
    /// letters, digits, `.`, `_` and `-`, and starts with a letter or digit.
    /// `autumn deploy` refuses other values. This rule also applies to
    /// [`hosts`](Self::hosts) and group hosts.
    ///
    /// Required when a deploy actually runs (`autumn deploy`), but `None` is
    /// valid at rest so a bare `[deploy]` table parses. Enforced by
    /// [`validate`](Self::validate).
    #[serde(default)]
    pub host: Option<String>,

    /// SSH-reachable addresses of the target fleet, in rollout order (#1621).
    ///
    /// Mutually exclusive with [`host`](Self::host): a single-entry `hosts` list
    /// is byte-for-byte the historical single-server deploy, and the order of the
    /// list **is** the rollout order (a documented operator contract, not an
    /// implementation detail — the fleet driver never sorts or regroups it).
    /// Empty by default, so every pre-#1621 `[deploy]` table is unchanged.
    ///
    /// `[deploy.tls] host` stays fleet-singular: it is the PUBLIC DNS name the
    /// certificate is issued for, semantically distinct from these SSH targets.
    ///
    /// Blank entries and duplicates (compared after trimming) are rejected, as is
    /// setting this alongside `host`. The enforcing seam is the CLI's
    /// `ResolvedFleet::resolve` — the only validation a deploy actually calls;
    /// [`validate`](Self::validate) mirrors the same rules so the two never
    /// disagree about what a valid `[deploy]` table looks like.
    #[serde(default)]
    pub hosts: Vec<String>,

    /// SSH user to connect as. Default: `"root"`.
    ///
    /// Use 1 to 64 ASCII letters, digits, `_`, `.`, `-` or `@`. Start with a
    /// letter, a digit or `_`. `autumn deploy` refuses other values.
    #[serde(default = "default_deploy_user")]
    pub user: String,

    /// SSH port on the target host. Default: `22`.
    #[serde(default = "default_deploy_ssh_port")]
    pub ssh_port: u16,

    /// Application name used to derive remote paths and the service unit.
    /// Resolved to the project's package name when unset (at deploy time, not
    /// during deserialization).
    ///
    /// Use 1 to 128 ASCII letters, digits, `_`, `.` or `-`. Start with a
    /// letter, a digit or `_`. `autumn deploy` refuses other values. This check
    /// also applies to a value from the package name or the directory name.
    #[serde(default)]
    pub app_name: Option<String>,

    /// Remote install directory. Resolved to `/srv/autumn/{app_name}` when
    /// unset (at deploy time).
    ///
    /// Use an absolute path of 1 to 1024 ASCII letters, digits, `/`, `_`, `.`,
    /// `-`, `+`, `@` or `:`. `autumn deploy` refuses other values.
    #[serde(default)]
    pub app_dir: Option<String>,

    /// systemd unit name. Resolved to `{app_name}` when unset (at deploy time).
    ///
    /// The rules for [`app_name`](Self::app_name) apply. `autumn deploy`
    /// refuses other values.
    #[serde(default)]
    pub service_name: Option<String>,

    /// Bounded readiness window, in seconds, the new release has to report
    /// `/ready` before the deploy rolls back. Default: `60`.
    #[serde(default = "default_deploy_readiness_timeout_secs")]
    pub readiness_timeout_secs: u64,

    /// Number of prior releases retained on the host for rollback. Default: `3`.
    #[serde(default = "default_deploy_keep_releases")]
    pub keep_releases: u32,

    /// The profile the deployed app runs under (written into the host env file
    /// as `AUTUMN_ENV`). Defaults to the production profile (`"prod"`) so a
    /// deploy never silently runs the `dev` profile; set to e.g. `"staging"`
    /// for non-prod targets.
    ///
    /// The rules for [`app_name`](Self::app_name) apply. `autumn deploy`
    /// refuses other values.
    #[serde(default = "default_deploy_profile")]
    pub profile: String,

    /// Opt-in TLS termination at the deploy-managed reverse proxy
    /// (`[deploy.tls]`). Disabled by default — an absent table is byte-for-byte
    /// the historical HTTP-only behavior. See [`DeployTlsConfig`].
    #[serde(default)]
    pub tls: DeployTlsConfig,

    /// Whether `autumn deploy` may PREPARE the target host by installing the
    /// reverse-proxy binary when the host has none. Default: `true` (issue #1607,
    /// AC-1 — the documented target-host precondition is at most a stock Ubuntu
    /// LTS with SSH access, so the command performs the remaining host preparation
    /// itself).
    ///
    /// Probe-gated and idempotent: a host that already has a working proxy binary
    /// is never touched, and a binary that responds but whose CLI surface has
    /// drifted is never replaced (that stays a hard, actionable refusal).
    ///
    /// Set to `false` when you provision the proxy yourself — a pinned internal
    /// build, your own package, or a host you do not want a container runtime
    /// installed on. A missing binary is then an actionable deploy failure instead
    /// of something the deploy fixes.
    #[serde(default = "default_deploy_install_proxy")]
    pub install_proxy: bool,

    /// The post-cutover bake (`[deploy.bake]`, issue #3069). Off by default.
    /// See [`DeployBakeConfig`].
    #[serde(default)]
    pub bake: DeployBakeConfig,

    /// Host groups, each with one role (`[[deploy.groups]]`). The env file of
    /// each host sets `AUTUMN_ROLE` to the role of its group. The rollout
    /// order is the group order, then the host order. Not allowed together
    /// with [`host`](Self::host) or [`hosts`](Self::hosts). Empty: every host
    /// runs the role in `autumn.toml`. See [`DeployGroup`].
    #[serde(default)]
    pub groups: Vec<DeployGroup>,
}

/// One `[[deploy.groups]]` entry: a role and the hosts that run it.
///
/// ```toml
/// [[deploy.groups]]
/// role = "web"
/// hosts = ["10.0.0.1", "10.0.0.2"]
///
/// [[deploy.groups]]
/// role = "worker"
/// hosts = ["10.0.0.3"]
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployGroup {
    /// A built-in role or a `[roles.<name>]` preset.
    pub role: String,
    /// SSH-reachable addresses, in rollout order.
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// One host of a `[[deploy.groups]]` fleet and the role it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployGroupHost {
    /// The trimmed SSH address.
    pub host: String,
    /// The canonical role name. A built-in alias becomes its built-in name.
    pub role: String,
}

/// Default for [`DeployConfig::install_proxy`]: prepare the host (issue #1607).
pub(super) const fn default_deploy_install_proxy() -> bool {
    true
}

impl Default for DeployConfig {
    fn default() -> Self {
        Self {
            host: None,
            hosts: Vec::new(),
            user: default_deploy_user(),
            ssh_port: default_deploy_ssh_port(),
            app_name: None,
            app_dir: None,
            service_name: None,
            readiness_timeout_secs: default_deploy_readiness_timeout_secs(),
            keep_releases: default_deploy_keep_releases(),
            profile: default_deploy_profile(),
            tls: DeployTlsConfig::default(),
            install_proxy: default_deploy_install_proxy(),
            bake: DeployBakeConfig::default(),
            groups: Vec::new(),
        }
    }
}

impl DeployConfig {
    /// The hosts of `[[deploy.groups]]` and their roles, in rollout order.
    /// Empty when no group is set.
    ///
    /// This checks the shape only. The CLI checks that each role is declared.
    ///
    /// # Errors
    ///
    /// Returns a message when groups are set with `host` or `hosts`, when a
    /// group has a blank or invalid role, no hosts or a blank host, or when a
    /// host is in more than one group or twice in one group.
    pub fn group_hosts(&self) -> Result<Vec<DeployGroupHost>, String> {
        if self.groups.is_empty() {
            return Ok(Vec::new());
        }
        let host_set = self.host.as_deref().is_some_and(|h| !h.trim().is_empty());
        if host_set || !self.hosts.is_empty() {
            return Err(
                "[[deploy.groups]] is mutually exclusive with [deploy] host and [deploy] \
                 hosts: put every host in a group"
                    .to_owned(),
            );
        }
        let mut out: Vec<DeployGroupHost> = Vec::new();
        for (index, group) in self.groups.iter().enumerate() {
            if group.role.trim().is_empty() {
                return Err(format!("[[deploy.groups]] entry {index}: role is blank"));
            }
            let role: RoleName = group
                .role
                .parse()
                .map_err(|e| format!("[[deploy.groups]] entry {index}: invalid role: {e}"))?;
            if group.hosts.is_empty() {
                return Err(format!(
                    "[[deploy.groups]] entry {index} (role {role}) lists no hosts"
                ));
            }
            for (host_index, host) in group.hosts.iter().enumerate() {
                let host = host.trim();
                if host.is_empty() {
                    return Err(format!(
                        "[[deploy.groups]] entry {index}: host {host_index} is blank"
                    ));
                }
                if out.iter().any(|seen| seen.host == host) {
                    return Err(format!(
                        "[[deploy.groups]] lists `{host}` more than once: a host runs one \
                         role, so put it in one group"
                    ));
                }
                out.push(DeployGroupHost {
                    host: host.to_owned(),
                    role: role.as_str().to_owned(),
                });
            }
        }
        Ok(out)
    }

    /// Validate the `[deploy]` section for a context that actually runs a deploy.
    ///
    /// A bare `[deploy]` table is valid at rest, but a deploy needs a target:
    /// this rejects a missing or blank `host` with an actionable message so the
    /// operator knows exactly which key to set.
    ///
    /// Since #1621 it also mirrors the fleet rules the CLI's
    /// `ResolvedFleet::resolve` enforces — `host`/`hosts` mutual exclusion, no
    /// blank entry, no duplicate entry — in the same order, so the two surfaces
    /// never disagree about what a valid `[deploy]` table looks like.
    ///
    /// **This method has no production call site** (it is not reached from
    /// [`AutumnConfig::validate`](super::AutumnConfig::validate)); the CLI's
    /// resolve step is the enforcing seam.
    /// Keep the rules here in sync anyway: a future wiring must not change
    /// behavior.
    ///
    /// # Errors
    ///
    /// Returns a message when `host` and `hosts` are both set, when a `hosts`
    /// entry is blank or duplicated, when neither key provides a target, or
    /// when [`group_hosts`](Self::group_hosts) refuses the groups.
    pub fn validate(&self) -> Result<(), String> {
        if !self.groups.is_empty() {
            return self.group_hosts().map(|_| ());
        }
        let host = self
            .host
            .as_deref()
            .map(str::trim)
            .filter(|host| !host.is_empty());

        // Both set leaves the rollout order ambiguous, so name both keys and let the operator pick.
        if host.is_some() && !self.hosts.is_empty() {
            return Err(
                "[deploy] host and [deploy] hosts are mutually exclusive: keep the \
                 single-server `[deploy] host = \"<address>\"` or the fleet list \
                 `[deploy] hosts = [\"<address>\", …]` in autumn.toml, not both (#1621)"
                    .to_owned(),
            );
        }

        // A blank entry would resolve to a hostless SSH target mid-rollout.
        for (index, entry) in self.hosts.iter().enumerate() {
            if entry.trim().is_empty() {
                return Err(format!(
                    "[deploy] hosts entry {index} is blank: every fleet entry must be an \
                     SSH-reachable hostname or IP (#1621)"
                ));
            }
        }

        // A duplicate deploys the same server twice: the second pass sees its own new release as
        // live and corrupts the previous-release chain rollback needs. Compared after trimming; DNS
        // aliases are not detected.
        let mut seen: Vec<&str> = Vec::with_capacity(self.hosts.len());
        for entry in &self.hosts {
            let trimmed = entry.trim();
            if seen.contains(&trimmed) {
                return Err(format!(
                    "[deploy] hosts lists `{trimmed}` more than once: each fleet host must \
                     appear exactly once (#1621)"
                ));
            }
            seen.push(trimmed);
        }

        if host.is_none() && self.hosts.is_empty() {
            return Err(
                "[deploy] requires a target host: set `[deploy] host = \"<address>\"` in \
                      autumn.toml to the SSH-reachable hostname or IP of your server, or \
                      `[deploy] hosts = [\"<address>\", …]` for a fleet (#1621)"
                    .to_owned(),
            );
        }

        Ok(())
    }
}
