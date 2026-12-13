//! Process roles, capabilities and role presets.

use std::collections::BTreeMap;

use serde::Deserialize;
use std::sync::Arc;
use thiserror::Error;

use super::jobs::JobConfig;

/// Process role: which slice of the framework runtime this replica runs.
///
/// The same binary can be deployed under different roles so a fleet can scale
/// its HTTP tier independently of its background-work tier. The role is chosen
/// by config (`role = "..."`) or the `AUTUMN_ROLE` env var only — application
/// code never changes. The default, [`Combined`](ProcessRole::Combined),
/// preserves today's single-process behavior exactly.
///
/// - [`Combined`](ProcessRole::Combined): serves HTTP **and** runs job workers
///   + the cron scheduler (default).
/// - [`Web`](ProcessRole::Web): serves HTTP and can still **enqueue** jobs, but
///   runs no `#[job]` worker loops and no `#[scheduled]`/cron scheduler.
/// - [`Worker`](ProcessRole::Worker): runs job workers + the cron scheduler and
///   does **not** serve user routes, but still binds the HTTP listener to serve
///   only the liveness/readiness probes and the actuator (so orchestrators can
///   supervise it and `/actuator/jobs` works).
///
/// `role` in TOML and `AUTUMN_ROLE` use one parser, [`FromStr`](std::str::FromStr). An unknown
/// value is an error on both paths (#3541).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProcessRole {
    /// Serve HTTP and run background workers + scheduler (default; unchanged
    /// single-process behavior).
    #[default]
    Combined,
    /// Serve HTTP (and enqueue jobs) only — no worker loops, no scheduler.
    Web,
    /// Run workers + scheduler only — probe/actuator HTTP only, no user routes.
    Worker,
}

/// Each accepted spelling and its role. The order is the error order.
pub(super) const PROCESS_ROLE_SPELLINGS: [(&str, ProcessRole); 10] = [
    ("combined", ProcessRole::Combined),
    ("all", ProcessRole::Combined),
    ("web_and_worker", ProcessRole::Combined),
    ("server_and_worker", ProcessRole::Combined),
    ("web", ProcessRole::Web),
    ("server", ProcessRole::Web),
    ("http", ProcessRole::Web),
    ("worker", ProcessRole::Worker),
    ("jobs", ProcessRole::Worker),
    ("worker_only", ProcessRole::Worker),
];

/// The spellings of [`PROCESS_ROLE_SPELLINGS`], in the same order.
pub(super) const PROCESS_ROLE_NAMES: [&str; PROCESS_ROLE_SPELLINGS.len()] = {
    let mut names = [""; PROCESS_ROLE_SPELLINGS.len()];
    let mut i = 0;
    while i < PROCESS_ROLE_SPELLINGS.len() {
        names[i] = PROCESS_ROLE_SPELLINGS[i].0;
        i += 1;
    }
    names
};

/// A `role` or `AUTUMN_ROLE` value that names no [`ProcessRole`].
///
/// The message names the value and lists the accepted spellings.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "unknown process role {value:?} (accepted: {})",
    ProcessRole::ACCEPTED_VALUES.join(", ")
)]
pub struct ParseProcessRoleError {
    value: String,
}

impl ParseProcessRoleError {
    /// The value as given, before trim.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }
}

impl std::str::FromStr for ProcessRole {
    type Err = ParseProcessRoleError;

    /// Parse a role. Case-insensitive. Leading and trailing spaces are
    /// ignored.
    ///
    /// # Errors
    ///
    /// Returns [`ParseProcessRoleError`] when the value is not in
    /// [`ProcessRole::ACCEPTED_VALUES`]. A blank value is an error.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let wanted = value.trim().to_ascii_lowercase();
        PROCESS_ROLE_SPELLINGS
            .iter()
            .find(|(spelling, _)| *spelling == wanted)
            .map(|(_, role)| *role)
            .ok_or_else(|| ParseProcessRoleError {
                value: value.to_owned(),
            })
    }
}

/// The `Deserialize` visitor for [`ProcessRole`]. A string or a unit enum
/// variant goes through [`FromStr`](std::str::FromStr).
pub(super) struct ProcessRoleVisitor;

impl<'de> serde::de::Visitor<'de> for ProcessRoleVisitor {
    type Value = ProcessRole;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a process role string")
    }

    /// For a format that gives an enum as a plain string.
    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<ProcessRole, E> {
        value.parse().map_err(E::custom)
    }

    fn visit_enum<A>(self, data: A) -> Result<ProcessRole, A::Error>
    where
        A: serde::de::EnumAccess<'de>,
    {
        use serde::de::{Error as _, VariantAccess as _};
        let (name, variant): (String, _) = data.variant()?;
        variant.unit_variant()?;
        name.parse().map_err(A::Error::custom)
    }
}

impl<'de> Deserialize<'de> for ProcessRole {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        /// Canonical names. The schema walker probes with the first one.
        const VARIANTS: &[&str] = &["combined", "web", "worker"];

        // `deserialize_enum`, not `deserialize_str`: the strict-config schema
        // walker gives a real variant name only through this path.
        deserializer.deserialize_enum("ProcessRole", VARIANTS, ProcessRoleVisitor)
    }
}

impl ProcessRole {
    /// Every spelling [`FromStr`](std::str::FromStr) accepts, in error order.
    pub const ACCEPTED_VALUES: &'static [&'static str] = &PROCESS_ROLE_NAMES;

    /// Parse a role value. Returns `None` for an unknown or blank value.
    ///
    /// Use [`FromStr`](std::str::FromStr) to get the error, or
    /// [`parse_env_override`](Self::parse_env_override) for `AUTUMN_ROLE`.
    #[must_use]
    pub fn from_env_value(value: &str) -> Option<Self> {
        value.parse().ok()
    }

    /// Parse an `AUTUMN_ROLE` value.
    ///
    /// A blank value is unset: `Ok(None)`, and the configured role stays.
    ///
    /// # Errors
    ///
    /// Returns [`ParseProcessRoleError`] for a value that names no role.
    pub fn parse_env_override(value: &str) -> Result<Option<Self>, ParseProcessRoleError> {
        if value.trim().is_empty() {
            return Ok(None);
        }
        value.parse().map(Some)
    }

    /// Stable lowercase identifier for the role (round-trips `from_env_value`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Combined => "combined",
            Self::Web => "web",
            Self::Worker => "worker",
        }
    }

    /// Whether this role serves user HTTP routes ([`Combined`](Self::Combined)
    /// or [`Web`](Self::Web)).
    #[must_use]
    pub const fn serves_http(self) -> bool {
        matches!(self, Self::Combined | Self::Web)
    }

    /// Whether this role runs background work
    /// ([`Combined`](Self::Combined) or [`Worker`](Self::Worker)).
    ///
    /// Kept for compatibility. To gate one subsystem, read its field in
    /// [`capabilities`](Self::capabilities) or call [`runs`](Self::runs).
    #[must_use]
    pub const fn runs_workers(self) -> bool {
        matches!(self, Self::Combined | Self::Worker)
    }

    /// The subsystems this role runs.
    ///
    /// `combined` runs all of them. `web` only serves HTTP. `worker` runs all
    /// of them except HTTP.
    #[must_use]
    pub const fn capabilities(self) -> RoleCapabilities {
        let http = self.serves_http();
        let background = self.runs_workers();
        RoleCapabilities {
            serves_http: http,
            job_workers: background,
            scheduler: background,
            outbox_relay: background,
            commit_hooks: background,
            fleet_relay: background,
            restore_check: background,
            retention: background,
            maintenance: background,
        }
    }

    /// Whether this role runs `capability`.
    #[must_use]
    pub const fn runs(self, capability: Capability) -> bool {
        self.capabilities().runs(capability)
    }
}

/// One subsystem that a process can run. See [`RoleCapabilities`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Capability {
    /// Serve user HTTP routes.
    ServesHttp,
    /// Run the `#[job]` worker loops.
    JobWorkers,
    /// Run the `#[scheduled]` tasks of the app and its plugins.
    Scheduler,
    /// Run the outbox relay.
    OutboxRelay,
    /// Drain durable commit hooks on the app pool and on each shard.
    CommitHooks,
    /// Let the `SQLite` fleet sweeper open closed databases, relay their
    /// outbox and run backfills.
    FleetRelay,
    /// Run the fleet replication restore check.
    RestoreCheck,
    /// Run the retention sweeps: `#[repository(..., retention(...))]` and
    /// `[retention]`.
    Retention,
    /// Run housekeeping background tasks of plugins and apps: reapers,
    /// cleanup loops. See [`crate::background`].
    Maintenance,
}

impl Capability {
    /// Every capability, in [`RoleCapabilities`] field order. A slice, so
    /// that a new capability does not change its type.
    pub const ALL: &'static [Self] = &[
        Self::ServesHttp,
        Self::JobWorkers,
        Self::Scheduler,
        Self::OutboxRelay,
        Self::CommitHooks,
        Self::FleetRelay,
        Self::RestoreCheck,
        Self::Retention,
        Self::Maintenance,
    ];

    /// The stable `snake_case` name. It is also the [`RoleCapabilities`] field
    /// name and the serialized name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ServesHttp => "serves_http",
            Self::JobWorkers => "job_workers",
            Self::Scheduler => "scheduler",
            Self::OutboxRelay => "outbox_relay",
            Self::CommitHooks => "commit_hooks",
            Self::FleetRelay => "fleet_relay",
            Self::RestoreCheck => "restore_check",
            Self::Retention => "retention",
            Self::Maintenance => "maintenance",
        }
    }
}

impl std::fmt::Display for Capability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The subsystems that one process runs. The process resolves this set once
/// at boot. Each framework subsystem reads its own field.
///
/// Read it with [`AppState::capabilities`](crate::AppState::capabilities).
/// [`ProcessRole::capabilities`] gives the set of a built-in role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[non_exhaustive]
#[allow(
    clippy::struct_excessive_bools,
    reason = "one independent switch for each subsystem"
)]
pub struct RoleCapabilities {
    /// See [`Capability::ServesHttp`].
    pub serves_http: bool,
    /// See [`Capability::JobWorkers`].
    pub job_workers: bool,
    /// See [`Capability::Scheduler`].
    pub scheduler: bool,
    /// See [`Capability::OutboxRelay`].
    pub outbox_relay: bool,
    /// See [`Capability::CommitHooks`].
    pub commit_hooks: bool,
    /// See [`Capability::FleetRelay`].
    pub fleet_relay: bool,
    /// See [`Capability::RestoreCheck`].
    pub restore_check: bool,
    /// See [`Capability::Retention`].
    pub retention: bool,
    /// See [`Capability::Maintenance`].
    pub maintenance: bool,
}

impl RoleCapabilities {
    /// Whether this set includes `capability`.
    #[must_use]
    pub const fn runs(self, capability: Capability) -> bool {
        match capability {
            Capability::ServesHttp => self.serves_http,
            Capability::JobWorkers => self.job_workers,
            Capability::Scheduler => self.scheduler,
            Capability::OutboxRelay => self.outbox_relay,
            Capability::CommitHooks => self.commit_hooks,
            Capability::FleetRelay => self.fleet_relay,
            Capability::RestoreCheck => self.restore_check,
            Capability::Retention => self.retention,
            Capability::Maintenance => self.maintenance,
        }
    }

    /// The capabilities in this set, in [`Capability::ALL`] order.
    pub fn enabled(self) -> impl Iterator<Item = Capability> {
        Capability::ALL
            .iter()
            .copied()
            .filter(move |capability| self.runs(*capability))
    }
}

/// The longest role name. It fits a Kubernetes label value.
pub(super) const ROLE_NAME_MAX_LEN: usize = 63;

/// The grammar of a role name, for error messages.
pub(super) const ROLE_NAME_RULE: &str = "a role name starts with a lowercase letter, has only a-z, 0-9, \
                              '_' and '-', and has at most 63 characters";

/// The grammar of a plugin capability name, for error messages.
pub(super) const CAPABILITY_NAME_RULE: &str = "a plugin capability name is `<plugin>.<name>`: it starts with a \
                                    lowercase letter, has at least one '.', has only a-z, 0-9, \
                                    '_', '-' and '.', and has at most 63 characters";

/// Whether `name` is a valid plugin capability name (#3545). The `.` keeps
/// it apart from every built-in [`Capability`] name, now and later.
pub fn is_valid_capability_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= ROLE_NAME_MAX_LEN
        && name.contains('.')
        && !name.ends_with('.')
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '.'))
}

/// Whether `name` is a valid `[roles.<name>]` name. The name is also a
/// metric label value and a `replica_id` prefix, so the grammar is narrow.
pub(super) fn is_valid_role_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= ROLE_NAME_MAX_LEN
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// The `role` value: a built-in [`ProcessRole`] or the name of a
/// `[roles.<name>]` preset (#3543).
///
/// Parsing ignores case and leading and trailing spaces. A built-in spelling
/// (see [`ProcessRole::ACCEPTED_VALUES`]) gives that built-in role. Any other
/// value must be a valid role name. The loader then checks that the preset is
/// declared. See
/// [`AutumnConfig::resolve_role`](super::AutumnConfig::resolve_role).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RoleName(RoleNameRepr);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RoleNameRepr {
    Builtin(ProcessRole),
    Preset(Box<str>),
}

impl Default for RoleNameRepr {
    fn default() -> Self {
        Self::Builtin(ProcessRole::default())
    }
}

/// A `role` or `AUTUMN_ROLE` value that is not a built-in role and not a valid
/// role name.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "invalid process role {value:?}: use a built-in role ({}) or a [roles.<name>] name; {}",
    ProcessRole::ACCEPTED_VALUES.join(", "),
    ROLE_NAME_RULE
)]
pub struct RoleNameError {
    value: String,
}

impl RoleNameError {
    /// The value as given, before trim.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }
}

impl RoleName {
    /// The canonical name: the built-in name, or the lowercase preset name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            RoleNameRepr::Builtin(role) => role.as_str(),
            RoleNameRepr::Preset(name) => name,
        }
    }

    /// The built-in role this value names, or `None` for a preset name.
    #[must_use]
    pub const fn builtin(&self) -> Option<ProcessRole> {
        match &self.0 {
            RoleNameRepr::Builtin(role) => Some(*role),
            RoleNameRepr::Preset(_) => None,
        }
    }

    /// Parse an `AUTUMN_ROLE` value. A blank value is unset: `Ok(None)`.
    ///
    /// # Errors
    ///
    /// Returns [`RoleNameError`] for a value that is not a built-in role and
    /// not a valid role name.
    pub fn parse_env_override(value: &str) -> Result<Option<Self>, RoleNameError> {
        if value.trim().is_empty() {
            return Ok(None);
        }
        value.parse().map(Some)
    }
}

impl std::str::FromStr for RoleName {
    type Err = RoleNameError;

    /// Parse a role value. Case-insensitive. Leading and trailing spaces are
    /// ignored.
    ///
    /// # Errors
    ///
    /// Returns [`RoleNameError`] for a blank value, or for a value that is not
    /// a built-in role and not a valid role name.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        if let Ok(role) = value.parse::<ProcessRole>() {
            return Ok(Self(RoleNameRepr::Builtin(role)));
        }
        let name = value.trim().to_ascii_lowercase();
        if is_valid_role_name(&name) {
            Ok(Self(RoleNameRepr::Preset(name.into_boxed_str())))
        } else {
            Err(RoleNameError {
                value: value.to_owned(),
            })
        }
    }
}

impl From<ProcessRole> for RoleName {
    fn from(role: ProcessRole) -> Self {
        Self(RoleNameRepr::Builtin(role))
    }
}

/// `true` only when this value names that built-in role.
impl PartialEq<ProcessRole> for RoleName {
    fn eq(&self, other: &ProcessRole) -> bool {
        self.builtin() == Some(*other)
    }
}

impl PartialEq<RoleName> for ProcessRole {
    fn eq(&self, other: &RoleName) -> bool {
        other == self
    }
}

impl std::fmt::Display for RoleName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The `Deserialize` visitor for [`RoleName`]. A string or a unit enum
/// variant goes through [`FromStr`](std::str::FromStr).
pub(super) struct RoleNameVisitor;

impl<'de> serde::de::Visitor<'de> for RoleNameVisitor {
    type Value = RoleName;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a process role string")
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<RoleName, E> {
        value.parse().map_err(E::custom)
    }

    fn visit_enum<A>(self, data: A) -> Result<RoleName, A::Error>
    where
        A: serde::de::EnumAccess<'de>,
    {
        use serde::de::{Error as _, VariantAccess as _};
        let (name, variant): (String, _) = data.variant()?;
        variant.unit_variant()?;
        name.parse().map_err(A::Error::custom)
    }
}

impl<'de> Deserialize<'de> for RoleName {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        /// Canonical names. The schema walker probes with the first one.
        const VARIANTS: &[&str] = &["combined", "web", "worker"];
        // `deserialize_enum`, as for `ProcessRole`: the strict-config schema
        // walker gives a real variant name only through this path.
        deserializer.deserialize_enum("RoleName", VARIANTS, RoleNameVisitor)
    }
}

/// One `[roles.<name>]` preset (#3543): a built-in base plus role-shaped
/// overrides.
///
/// ```toml
/// [roles.critical]
/// base = "worker"      # combined | web | worker
/// pin = ["critical"]   # replaces jobs.pin; [] = no job workers
/// workers = 8          # replaces jobs.workers
/// scheduler = false    # unset = the base default
/// ```
///
/// A preset over an HTTP base can also set `mount = ["marketing"]`: the route
/// groups it serves (#3544). Unset: every group.
///
/// The base is the safety contract. An override can only turn a capability
/// off. `serves_http` is not a key: the base decides it. Unknown keys fail the
/// load, so a preset cannot set other config.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct RolePreset {
    /// The built-in role this preset narrows.
    pub base: ProcessRole,
    /// Queues this role drains. Unset: `jobs.pin`. Empty: no job workers.
    #[serde(default)]
    pub pin: Option<Vec<String>>,
    /// Concurrent worker loops. Unset: `jobs.workers`.
    #[serde(default)]
    pub workers: Option<usize>,
    /// Override for [`Capability::JobWorkers`].
    #[serde(default)]
    pub job_workers: Option<bool>,
    /// Override for [`Capability::Scheduler`].
    #[serde(default)]
    pub scheduler: Option<bool>,
    /// Override for [`Capability::OutboxRelay`].
    #[serde(default)]
    pub outbox_relay: Option<bool>,
    /// Override for [`Capability::CommitHooks`].
    #[serde(default)]
    pub commit_hooks: Option<bool>,
    /// Override for [`Capability::FleetRelay`].
    #[serde(default)]
    pub fleet_relay: Option<bool>,
    /// Override for [`Capability::RestoreCheck`].
    #[serde(default)]
    pub restore_check: Option<bool>,
    /// Override for [`Capability::Retention`].
    #[serde(default)]
    pub retention: Option<bool>,
    /// Override for [`Capability::Maintenance`].
    #[serde(default)]
    pub maintenance: Option<bool>,
    /// Values for plugin capabilities (#3545), by name. A plugin declares
    /// each one. See [`crate::background::PluginCapability`].
    #[serde(default)]
    pub capabilities: BTreeMap<String, bool>,
    /// The route groups this role serves (#3544). Unset: every group.
    /// Framework routes (probes, actuator, assets) are always served.
    #[serde(default)]
    pub mount: Option<Vec<String>>,
}

/// An invalid `[roles.<name>]` preset, or a `role` that names no role.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum RoleError {
    /// The preset name breaks the role name grammar.
    #[error("[roles.{name}]: invalid role name {name:?}; {}", ROLE_NAME_RULE)]
    InvalidName {
        /// The declared name.
        name: String,
    },
    /// The preset name is a built-in role spelling.
    #[error(
        "[roles.{name}]: {name:?} is a reserved built-in role name; pick another name and set \
         base = \"{name}\" if you want that base"
    )]
    Reserved {
        /// The declared name.
        name: String,
    },
    /// An override turns on a capability that the base does not run.
    #[error(
        "[roles.{name}]: {capability} = true is not allowed on base \"{}\", which does not \
         run it; a preset can only turn a capability off, so use base = \"combined\" or \
         \"worker\"",
        .base.as_str()
    )]
    AboveBase {
        /// The declared name.
        name: String,
        /// The capability.
        capability: Capability,
        /// The base.
        base: ProcessRole,
    },
    /// `pin` names queues, but the role runs no job workers.
    #[error("[roles.{name}]: pin names queues, but this role runs no job workers")]
    PinWithoutJobWorkers {
        /// The declared name.
        name: String,
    },
    /// `pin = []` and `job_workers = true` contradict each other.
    #[error("[roles.{name}]: pin = [] means no job workers, but job_workers = true; remove one")]
    EmptyPinWithJobWorkers {
        /// The declared name.
        name: String,
    },
    /// `pin` has a blank queue name.
    #[error("[roles.{name}]: pin has a blank queue name")]
    BlankPin {
        /// The declared name.
        name: String,
    },
    /// `workers = 0`.
    #[error(
        "[roles.{name}]: workers must be 1 or more; to run no job workers, set \
         job_workers = false"
    )]
    ZeroWorkers {
        /// The declared name.
        name: String,
    },
    /// `workers` is set, but the role runs no job workers.
    #[error("[roles.{name}]: workers is set, but this role runs no job workers")]
    WorkersWithoutJobWorkers {
        /// The declared name.
        name: String,
    },
    /// `mount` is set, but the base serves no HTTP.
    #[error(
        "[roles.{name}]: mount names route groups, but base \"{}\" serves no routes; \
         remove mount or use base = \"web\" or \"combined\"",
        .base.as_str()
    )]
    MountWithoutHttp {
        /// The declared name.
        name: String,
        /// The base.
        base: ProcessRole,
    },
    /// `mount = []`.
    #[error(
        "[roles.{name}]: mount = [] serves no route group; name at least one group, or \
         remove mount to serve every group"
    )]
    EmptyMount {
        /// The declared name.
        name: String,
    },
    /// `mount` has a blank group name.
    #[error("[roles.{name}]: mount has a blank route group name")]
    BlankMount {
        /// The declared name.
        name: String,
    },
    /// A `capabilities` key names a built-in capability.
    #[error(
        "[roles.{name}]: capabilities has the built-in capability {capability:?}; set it with \
         the top-level key `{capability} = ...`"
    )]
    BuiltinInCapabilities {
        /// The declared name.
        name: String,
        /// The key.
        capability: String,
    },
    /// A `capabilities` key is not a valid plugin capability name.
    #[error(
        "[roles.{name}]: capabilities has an invalid key {capability:?}; {}",
        CAPABILITY_NAME_RULE
    )]
    InvalidCapabilityName {
        /// The declared name.
        name: String,
        /// The key.
        capability: String,
    },
    /// `role` names no built-in role and no declared preset.
    #[error("{builtin}, and no [roles.{name}] is declared ({})", declared_roles_text(.declared))]
    Undeclared {
        /// The canonical name.
        name: String,
        /// The built-in parse error, with the accepted spellings.
        builtin: ParseProcessRoleError,
        /// The declared preset names.
        declared: Vec<String>,
    },
}

pub(super) fn declared_roles_text(declared: &[String]) -> String {
    if declared.is_empty() {
        "no roles are declared".to_owned()
    } else {
        format!("declared roles: {}", declared.join(", "))
    }
}

impl RolePreset {
    /// A preset over `base` with no overrides.
    #[must_use]
    pub const fn new(base: ProcessRole) -> Self {
        Self {
            base,
            pin: None,
            workers: None,
            job_workers: None,
            scheduler: None,
            outbox_relay: None,
            commit_hooks: None,
            fleet_relay: None,
            restore_check: None,
            retention: None,
            maintenance: None,
            capabilities: BTreeMap::new(),
            mount: None,
        }
    }

    /// Whether this preset serves the routes of `group`: the base serves
    /// HTTP, and `mount` is unset or names `group`.
    #[must_use]
    pub fn mounts_group(&self, group: &str) -> bool {
        mount_admits(self.base.serves_http(), self.mount.as_deref(), group)
    }

    /// The override for `capability`, if the preset sets one.
    pub(super) const fn override_for(&self, capability: Capability) -> Option<bool> {
        match capability {
            Capability::ServesHttp => None,
            Capability::JobWorkers => self.job_workers,
            Capability::Scheduler => self.scheduler,
            Capability::OutboxRelay => self.outbox_relay,
            Capability::CommitHooks => self.commit_hooks,
            Capability::FleetRelay => self.fleet_relay,
            Capability::RestoreCheck => self.restore_check,
            Capability::Retention => self.retention,
            Capability::Maintenance => self.maintenance,
        }
    }

    /// The capability set: the base set, with each override applied, and no
    /// job workers for `pin = []`. A capability the base does not run stays
    /// off.
    #[must_use]
    pub fn capabilities(&self) -> RoleCapabilities {
        let base = self.base.capabilities();
        let on = |capability: Capability| {
            base.runs(capability) && self.override_for(capability).unwrap_or(true)
        };
        RoleCapabilities {
            serves_http: base.serves_http,
            job_workers: on(Capability::JobWorkers)
                && !self.pin.as_ref().is_some_and(Vec::is_empty),
            scheduler: on(Capability::Scheduler),
            outbox_relay: on(Capability::OutboxRelay),
            commit_hooks: on(Capability::CommitHooks),
            fleet_relay: on(Capability::FleetRelay),
            restore_check: on(Capability::RestoreCheck),
            retention: on(Capability::Retention),
            maintenance: on(Capability::Maintenance),
        }
    }

    /// Check this preset, declared as `[roles.<name>]`.
    ///
    /// # Errors
    ///
    /// Returns [`RoleError`] for a bad or reserved name, an override above
    /// the base, or a `pin` / `workers` value that contradicts the
    /// capabilities.
    pub fn validate(&self, name: &str) -> Result<(), RoleError> {
        let named = || name.to_owned();
        if name.parse::<ProcessRole>().is_ok() {
            return Err(RoleError::Reserved { name: named() });
        }
        if !is_valid_role_name(name) {
            return Err(RoleError::InvalidName { name: named() });
        }
        let base = self.base.capabilities();
        if let Some(&capability) = Capability::ALL
            .iter()
            .find(|&&c| self.override_for(c) == Some(true) && !base.runs(c))
        {
            return Err(RoleError::AboveBase {
                name: named(),
                capability,
                base: self.base,
            });
        }
        let job_workers = self.capabilities().job_workers;
        match self.pin.as_deref() {
            Some([]) if self.job_workers == Some(true) => {
                return Err(RoleError::EmptyPinWithJobWorkers { name: named() });
            }
            Some(pin) if pin.iter().any(|q| q.trim().is_empty()) => {
                return Err(RoleError::BlankPin { name: named() });
            }
            Some([_, ..]) if !job_workers => {
                return Err(RoleError::PinWithoutJobWorkers { name: named() });
            }
            _ => {}
        }
        match self.workers {
            Some(0) => return Err(RoleError::ZeroWorkers { name: named() }),
            Some(_) if !job_workers => {
                return Err(RoleError::WorkersWithoutJobWorkers { name: named() });
            }
            _ => {}
        }
        if let Some(capability) = self.capabilities.keys().find(|key| {
            Capability::ALL
                .iter()
                .any(|c| c.as_str() == key.trim().to_ascii_lowercase())
        }) {
            return Err(RoleError::BuiltinInCapabilities {
                name: named(),
                capability: capability.clone(),
            });
        }
        if let Some(capability) = self
            .capabilities
            .keys()
            .find(|key| !is_valid_capability_name(key))
        {
            return Err(RoleError::InvalidCapabilityName {
                name: named(),
                capability: capability.clone(),
            });
        }
        match self.mount.as_deref() {
            Some(_) if !self.base.serves_http() => Err(RoleError::MountWithoutHttp {
                name: named(),
                base: self.base,
            }),
            Some([]) => Err(RoleError::EmptyMount { name: named() }),
            Some(groups) if groups.iter().any(|g| g.trim().is_empty()) => {
                Err(RoleError::BlankMount { name: named() })
            }
            _ => Ok(()),
        }
    }
}

/// The resolved role of this process: its name, its built-in base and its
/// capability set (#3543).
///
/// Read it with [`AppState::role`](crate::AppState::role). A built-in role has
/// its own name and carries no preset data, so it costs no allocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Role {
    base: ProcessRole,
    pub(super) capabilities: RoleCapabilities,
    preset: Option<Arc<PresetRole>>,
}

/// The preset part of a [`Role`].
#[derive(Debug, PartialEq, Eq)]
pub(super) struct PresetRole {
    name: Box<str>,
    pin: Option<Vec<String>>,
    workers: Option<usize>,
    mount: Option<Vec<String>>,
    capabilities: BTreeMap<String, bool>,
}

/// Whether a role with `serves_http` and `mount` serves the routes of
/// `group`. Unset `mount` admits every group.
pub(super) fn mount_admits(serves_http: bool, mount: Option<&[String]>, group: &str) -> bool {
    serves_http && mount.is_none_or(|groups| groups.iter().any(|g| g == group))
}

impl Role {
    /// The role name: the preset name, or the built-in name.
    #[must_use]
    pub fn name(&self) -> &str {
        self.preset
            .as_ref()
            .map_or_else(|| self.base.as_str(), |preset| &preset.name)
    }

    /// The built-in role this role is based on. The framework applies the
    /// safety checks of the base.
    #[must_use]
    pub const fn base(&self) -> ProcessRole {
        self.base
    }

    /// The subsystems this process runs.
    #[must_use]
    pub const fn capabilities(&self) -> RoleCapabilities {
        self.capabilities
    }

    /// Whether this role runs `capability`.
    #[must_use]
    pub const fn runs(&self, capability: Capability) -> bool {
        self.capabilities.runs(capability)
    }

    /// Whether this role comes from a `[roles.<name>]` preset.
    #[must_use]
    pub const fn is_preset(&self) -> bool {
        self.preset.is_some()
    }

    /// Whether this process serves user HTTP routes. The base decides.
    #[must_use]
    pub const fn serves_http(&self) -> bool {
        self.capabilities.serves_http
    }

    /// The role that the split-role checks use: the durable jobs backend and
    /// the file-backed `SQLite` database.
    ///
    /// This is the base, but a `combined` preset that runs no job workers
    /// gives [`ProcessRole::Web`]. It enqueues jobs and does not drain them,
    /// so another process must share its queue.
    #[must_use]
    pub const fn guard_base(&self) -> ProcessRole {
        match self.base {
            ProcessRole::Combined if !self.capabilities.job_workers => ProcessRole::Web,
            base => base,
        }
    }

    /// Whether the base runs background work. Kept for compatibility. To gate
    /// one subsystem, read [`capabilities`](Self::capabilities).
    #[must_use]
    pub const fn runs_workers(&self) -> bool {
        self.base.runs_workers()
    }

    /// The queues the preset pins, or `None` to use `jobs.pin`.
    #[must_use]
    pub fn pin(&self) -> Option<&[String]> {
        self.preset
            .as_ref()
            .and_then(|preset| preset.pin.as_deref())
    }

    /// The worker loop count the preset sets, or `None` to use `jobs.workers`.
    #[must_use]
    pub fn workers(&self) -> Option<usize> {
        self.preset.as_ref().and_then(|preset| preset.workers)
    }

    /// The route groups the preset mounts, or `None` for every group (#3544).
    #[must_use]
    pub fn mount(&self) -> Option<&[String]> {
        self.preset
            .as_ref()
            .and_then(|preset| preset.mount.as_deref())
    }

    /// Whether this role serves the routes of `group`. A role that serves no
    /// HTTP serves no group. Framework routes do not have a group: every role
    /// that serves HTTP serves them.
    #[must_use]
    pub fn mounts_group(&self, group: &str) -> bool {
        mount_admits(self.serves_http(), self.mount(), group)
    }

    /// The value the preset sets for the plugin capability `name`, if any
    /// (#3545).
    #[must_use]
    pub fn plugin_capability_override(&self, name: &str) -> Option<bool> {
        self.preset
            .as_ref()
            .and_then(|preset| preset.capabilities.get(name).copied())
    }

    /// The plugin capability values the preset sets, by name (#3545).
    pub fn plugin_capabilities(&self) -> impl Iterator<Item = (&str, bool)> {
        self.preset
            .iter()
            .flat_map(|preset| preset.capabilities.iter())
            .map(|(name, value)| (name.as_str(), *value))
    }

    /// Whether this role runs the plugin capability `capability` (#3545).
    ///
    /// A value from `[roles.<name>] capabilities` wins. A role cannot turn on
    /// a plugin capability that its base does not run. With no value, the
    /// role runs it when it runs the parent.
    #[must_use]
    pub fn runs_plugin(&self, capability: crate::background::PluginCapability) -> bool {
        let parent = capability.parent();
        self.plugin_capability_override(capability.name())
            .map_or_else(
                || self.runs(parent),
                |value| value && self.base.runs(parent),
            )
    }

    /// Whether this role runs `capability`, built-in or plugin (#3545).
    #[must_use]
    pub fn runs_background(&self, capability: crate::background::BackgroundCapability) -> bool {
        match capability {
            crate::background::BackgroundCapability::Builtin(capability) => self.runs(capability),
            crate::background::BackgroundCapability::Plugin(capability) => {
                self.runs_plugin(capability)
            }
        }
    }

    /// `jobs` with the preset `pin` and `workers` applied. A role without
    /// them borrows `jobs` as it is.
    #[must_use]
    pub fn jobs_config<'a>(&self, jobs: &'a JobConfig) -> std::borrow::Cow<'a, JobConfig> {
        let (pin, workers) = (self.pin(), self.workers());
        if pin.is_none() && workers.is_none() {
            return std::borrow::Cow::Borrowed(jobs);
        }
        let mut jobs = jobs.clone();
        if let Some(pin) = pin {
            jobs.pin = pin.to_vec();
        }
        if let Some(workers) = workers {
            jobs.workers = workers;
        }
        std::borrow::Cow::Owned(jobs)
    }

    /// Resolve a `[roles.<name>]` preset. The caller validates it first.
    pub(super) fn from_preset(name: &str, preset: &RolePreset) -> Self {
        let capabilities = preset.capabilities();
        Self {
            base: preset.base,
            capabilities,
            preset: Some(Arc::new(PresetRole {
                name: name.into(),
                pin: preset.pin.clone().filter(|pin| !pin.is_empty()),
                workers: preset.workers,
                mount: preset.mount.clone(),
                capabilities: preset.capabilities.clone(),
            })),
        }
    }
}

impl From<ProcessRole> for Role {
    fn from(base: ProcessRole) -> Self {
        Self {
            base,
            capabilities: base.capabilities(),
            preset: None,
        }
    }
}

/// `true` only for that built-in role. A preset is not equal to its base:
/// compare [`Role::base`] for that.
impl PartialEq<ProcessRole> for Role {
    fn eq(&self, other: &ProcessRole) -> bool {
        self.preset.is_none() && self.base == *other
    }
}

impl PartialEq<Role> for ProcessRole {
    fn eq(&self, other: &Role) -> bool {
        other == self
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Check every `[roles.<name>]` preset.
///
/// # Errors
///
/// Returns the first [`RoleError`], in name order.
pub fn validate_role_presets(roles: &BTreeMap<String, RolePreset>) -> Result<(), RoleError> {
    roles
        .iter()
        .try_for_each(|(name, preset)| preset.validate(name))
}

/// Resolve `name` against the declared presets.
///
/// # Errors
///
/// Returns [`RoleError::Undeclared`] for a preset name with no
/// `[roles.<name>]`, or the [`RolePreset::validate`] error of the preset.
pub fn resolve_role(
    name: &RoleName,
    roles: &BTreeMap<String, RolePreset>,
) -> Result<Role, RoleError> {
    if let Some(base) = name.builtin() {
        return Ok(Role::from(base));
    }
    let wanted = name.as_str();
    let Some(preset) = roles.get(wanted) else {
        return Err(RoleError::Undeclared {
            name: wanted.to_owned(),
            builtin: ParseProcessRoleError {
                value: wanted.to_owned(),
            },
            declared: roles.keys().cloned().collect(),
        });
    };
    preset.validate(wanted)?;
    Ok(Role::from_preset(wanted, preset))
}
