//! Resolved deploy config and host checks.

use autumn_web::config::{DeployConfig, DeployGroupHost};

use super::exec;
use super::types::{DEPLOY_HOST_MISSING_DETAIL, DeployError};

/// A `[deploy]` section with all defaults resolved to concrete values.
///
/// `app_name`, `app_dir`, and `service_name` are resolved here (from the
/// project's package name) rather than during deserialization, matching the
/// documented "resolved at deploy time" behavior of [`DeployConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDeployConfig {
    /// SSH-reachable target host, if configured.
    pub host: Option<String>,
    /// SSH user.
    pub user: String,
    /// SSH port.
    pub ssh_port: u16,
    /// Resolved application name.
    pub app_name: String,
    /// Resolved remote install directory.
    pub app_dir: String,
    /// Resolved systemd unit name.
    pub service_name: String,
    /// Readiness window (seconds) before rollback.
    pub readiness_timeout_secs: u64,
    /// Prior releases retained on the host.
    pub keep_releases: u32,
    /// Profile the deployed app runs under (written to the host env file as
    /// `AUTUMN_ENV`). Defaults to the production profile (`"prod"`).
    pub profile: String,
    /// Whether the deploy-managed proxy terminates TLS on 443 (`[deploy.tls]
    /// enabled`). `false` (unchanged HTTP-only behavior) unless opted in.
    pub tls_enabled: bool,
    /// Public hostname the proxy's TLS certificate is issued for. `Some` ONLY
    /// when TLS is enabled and a non-blank host was configured; `None` when TLS
    /// is disabled.
    pub tls_host: Option<String>,
    /// Whether this deploy may install the reverse-proxy binary on a host that has
    /// none (`[deploy] install_proxy`, default `true`; issue #1607, AC-1).
    pub install_proxy: bool,
    /// Release-relative path of the `SQLite` data file, when the app is on the
    /// `SQLite` tier and its `[database]` URL names a RELATIVE file (issue
    /// #1909).
    ///
    /// A slot unit's `WorkingDirectory` is the release dir, so a relative
    /// `sqlite://./app.db` resolves INSIDE the release — a new release would
    /// start against an empty database and the old release's file would be
    /// pruned away with its directory. When this is `Some`, the deploy keeps the
    /// real file in [`Self::shared_data_dir`] and links each release at this
    /// path (see [`crate::deploy::exec::sqlite_data_link_op`]).
    ///
    /// [`SqliteDataPlacement::None`] for a Postgres app;
    /// [`SqliteDataPlacement::Persistent`] for a `SQLite` app whose URL is
    /// already an absolute path outside the releases dir, which is verified on
    /// the host but never relocated. Set by
    /// [`Self::with_sqlite_data_placement`]; [`Self::resolve`] leaves it
    /// `None`, since it grades `[deploy]` and never reads `[database]`.
    pub sqlite_data: SqliteDataPlacement,
    /// Basenames this deploy writes into the release dir (the app binary and the
    /// uploaded config manifests). A relative `SQLite` data file may not collide
    /// with one: the data link is created first, so `scp` would follow it and
    /// truncate the database (#2589 item 11).
    ///
    /// Empty on [`Self::resolve`], which grades `[deploy]` alone. The real deploy
    /// path fills it via [`Self::with_release_payloads`]; the refusal in
    /// [`classify_sqlite_data_file`] also applies a filesystem-independent rule,
    /// so an empty list never leaves the common names unguarded.
    ///
    /// [`classify_sqlite_data_file`]: super::sqlite_data::classify_sqlite_data_file
    pub release_payloads: Vec<String>,
    /// The role of this host, from `[[deploy.groups]]`. Its env file sets
    /// `AUTUMN_ROLE` to it. `None`: the role in `autumn.toml`.
    pub role: Option<String>,
    /// Every `[[deploy.groups]]` host and its role. Empty without groups.
    /// [`ResolvedFleet::from_targets`] reads it to set [`Self::role`].
    ///
    /// [`ResolvedFleet::from_targets`]: super::resolved_fleet::ResolvedFleet::from_targets
    pub group_roles: Vec<DeployGroupHost>,
}

/// What a deploy must do to keep the app's `SQLite` data file (issue #1909).
///
/// ONE value rather than two `Option` fields, so the two managed states cannot
/// both be set: they are decided by a single [`classify_sqlite_data_file`] call.
///
/// [`classify_sqlite_data_file`]: super::sqlite_data::classify_sqlite_data_file
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SqliteDataPlacement {
    /// Nothing for the deploy to manage: a Postgres app, or a refused config
    /// that preflight already failed.
    #[default]
    None,
    /// A release-relative file. The real file is kept in `shared/data` and each
    /// release is linked at the path the app resolves.
    Relative(String),
    /// An absolute, operator-managed file. There is nothing to relocate, but the
    /// deploy still VERIFIES on the host that it is not inside the releases
    /// directory: a symlinked `app_dir` is invisible to the local lexical check,
    /// which would grade a file under `releases/` durable while retention
    /// deletes it (#2589 item 13).
    Persistent(String),
}

/// Canonicalize a deploy profile string to the value the app's runtime resolver
/// would produce, so the preflight grade and the `AUTUMN_ENV` written to the
/// host env file agree on a single spelling.
///
/// Mirrors `autumn_web::config::normalize_profile_name` (the source of truth) so
/// non-canonical spellings can't slip past preflight and then be rejected at
/// host boot: trims whitespace; case-insensitively folds `production`/`prod` →
/// `"prod"` and `development`/`dev` → `"dev"`; preserves any other non-empty
/// value verbatim (custom profiles like `staging`/`QA`); and for a blank/empty
/// value falls back to the deploy default `"prod"` (matching
/// `autumn_web::config::default_deploy_profile`). Keep this in sync if the
/// runtime rules ever change.
// `pub(crate)` documents that `doctor` grades the signing secret through this. clippy
// flags it as redundant because `deploy` is a private module in a bin-only crate.
#[allow(clippy::redundant_pub_crate)]
pub fn canonicalize_deploy_profile(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "prod".to_owned();
    }

    if trimmed.eq_ignore_ascii_case("production") {
        return "prod".to_owned();
    }
    if trimmed.eq_ignore_ascii_case("development") {
        return "dev".to_owned();
    }
    if trimmed.eq_ignore_ascii_case("prod") {
        return "prod".to_owned();
    }
    if trimmed.eq_ignore_ascii_case("dev") {
        return "dev".to_owned();
    }

    trimmed.to_owned()
}

/// Trim a deploy profile string, preserving the operator's raw spelling.
///
/// This is what gets stored on [`ResolvedDeployConfig::profile`] and written to
/// `AUTUMN_ENV`, so the host's runtime override-file lookup
/// (`autumn_web::config::profile_override_file_lookup_names`) sees the exact
/// selector the operator wrote — e.g. `autumn-production.toml` is preferred over
/// `autumn-prod.toml` when the raw input was `production`. Alias folding here
/// would flip that precedence, so we deliberately do NOT fold: trims whitespace;
/// for a blank/empty value falls back to the deploy default `"prod"` (matching
/// `autumn_web::config::default_deploy_profile`); otherwise returns the trimmed
/// string verbatim (no alias folding, no case change). Grading normalizes
/// separately via [`canonicalize_deploy_profile`] at the grade site.
// `pub(crate)` documents that `doctor` derives the raw profile spelling through this
// rather than re-deriving the rule. clippy flags it as redundant (private module,
// bin-only crate).
#[allow(clippy::redundant_pub_crate)]
pub fn trimmed_deploy_profile(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "prod".to_owned();
    }
    trimmed.to_owned()
}

/// Maximum length of `[deploy] service_name`, `app_name` and `profile`.
/// systemd refuses a unit name longer than 255 bytes. A deploy adds a suffix of
/// at most `-migrate-<release id>.service`.
pub(super) const DEPLOY_NAME_MAX_LEN: usize = 128;

/// Maximum length of `[deploy] app_dir`.
pub(super) const DEPLOY_DIR_MAX_LEN: usize = 1024;

/// Whether `value` is 1 to `max_len` bytes, its first character passes
/// `first`, and each other character passes `rest`.
pub(super) fn is_safe_word(
    value: &str,
    max_len: usize,
    first: fn(char) -> bool,
    rest: fn(char) -> bool,
) -> bool {
    let mut chars = value.chars();
    value.len() <= max_len && chars.next().is_some_and(first) && chars.all(rest)
}

/// A character that is safe in a unit name, a file name and a shell word.
pub(super) const fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')
}

/// The first character of a name. It is not `-` (an option) or `.` (a dot
/// path such as `..`).
pub(super) const fn is_name_start(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// A character that is safe in a unit-file path and a shell word. Other
/// characters, for example `%`, `~`, `$`, `;`, whitespace and quotes, have a
/// meaning in a unit file or a shell.
pub(super) const fn is_dir_char(c: char) -> bool {
    is_name_char(c) || matches!(c, '/' | '+' | '@' | ':')
}

/// Check a `[deploy]` name: `service_name`, `app_name` or `profile`.
///
/// The name goes into unit names, unit files, remote paths and remote shell
/// lines.
pub(super) fn check_deploy_name(key: &str, value: &str, origin: &str) -> Result<(), String> {
    if is_safe_word(value, DEPLOY_NAME_MAX_LEN, is_name_start, is_name_char) {
        return Ok(());
    }
    Err(format!(
        "[deploy] {key} {value:?}{origin} is not safe in a unit name, a path or a shell \
         line: use 1 to {DEPLOY_NAME_MAX_LEN} ASCII letters, digits, `_`, `.` or `-`, and \
         start with a letter, a digit or `_`"
    ))
}

/// Check `[deploy] user`. It goes into the SSH target and the unit `User=`.
/// [`exec::SshUser`] holds the rule, so the deploy, doctor and SSH paths use
/// one check.
pub(super) fn check_deploy_user(value: &str) -> Result<(), String> {
    exec::SshUser::parse(value)
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Check `[deploy] app_dir`. It goes into remote paths and the unit file.
/// systemd needs an absolute `WorkingDirectory=`.
pub(super) fn check_deploy_dir(value: &str) -> Result<(), String> {
    if is_safe_word(value, DEPLOY_DIR_MAX_LEN, |c| c == '/', is_dir_char) {
        return Ok(());
    }
    Err(format!(
        "[deploy] app_dir {value:?} is not a safe path: use an absolute path of 1 to \
         {DEPLOY_DIR_MAX_LEN} ASCII letters, digits, `/`, `_`, `.`, `-`, `+`, `@` or `:`"
    ))
}

/// Check a deploy host. It goes into the `ssh` and `scp` argv, and a local
/// `ssh` config can put it into a shell line (`%h`). [`exec::SshHost`] holds
/// the rule, so the deploy, doctor and SSH paths use one check.
pub(super) fn check_deploy_host(value: &str) -> Result<(), String> {
    exec::SshHost::parse(value)
        .map(drop)
        .map_err(|e| e.to_string())
}

/// The names [`ResolvedDeployConfig::resolve`] derives from a [`DeployConfig`].
// `pub(crate)`: `doctor` uses it. See `trimmed_deploy_profile`.
#[allow(clippy::redundant_pub_crate)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeployNames {
    /// `[deploy] app_name`, else the project name.
    pub app_name: String,
    /// `[deploy] app_dir`, else `/srv/autumn/{app_name}`.
    pub app_dir: String,
    /// `[deploy] service_name`, else `app_name`.
    pub service_name: String,
    /// `[deploy] profile`, trimmed, else `prod`.
    pub profile: String,
}

/// Fill the `app_name` → `app_dir` → `service_name` default chain, then check
/// each value that goes into a remote command, a remote path or a unit file.
///
/// The check runs after the defaults, so a name from the package or the
/// directory gets the same check. `doctor` calls this too.
///
/// # Errors
///
/// Returns a message that names the first value that fails its check.
// `pub(crate)`: `doctor` uses it. See `trimmed_deploy_profile`.
#[allow(clippy::redundant_pub_crate)]
pub fn resolve_deploy_names(cfg: &DeployConfig, project_name: &str) -> Result<DeployNames, String> {
    let non_blank = |s: &Option<String>| {
        s.as_ref()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let explicit_app_name = non_blank(&cfg.app_name);
    let app_name_origin = if explicit_app_name.is_some() {
        ""
    } else {
        " (from the package or directory name; set `[deploy] app_name`)"
    };
    let app_name = explicit_app_name.unwrap_or_else(|| project_name.to_owned());
    check_deploy_name("app_name", &app_name, app_name_origin)?;
    let app_dir = non_blank(&cfg.app_dir).unwrap_or_else(|| format!("/srv/autumn/{app_name}"));
    check_deploy_dir(&app_dir)?;
    let service_name = non_blank(&cfg.service_name).unwrap_or_else(|| app_name.clone());
    check_deploy_name("service_name", &service_name, "")?;
    check_deploy_user(&cfg.user)?;
    // The profile names the uploaded `autumn-<profile>.toml` and goes into the
    // env file.
    let profile = trimmed_deploy_profile(&cfg.profile);
    check_deploy_name("profile", &profile, "")?;
    Ok(DeployNames {
        app_name,
        app_dir,
        service_name,
        profile,
    })
}

impl ResolvedDeployConfig {
    /// Resolve a [`DeployConfig`] against the project name, filling in the
    /// `app_name` → `app_dir` → `service_name` default chain.
    ///
    /// # Errors
    ///
    /// Returns a message when `[deploy.tls] enabled = true` but no non-blank
    /// `host` is configured — TLS cannot be provisioned without a hostname for
    /// the certificate, so the misconfiguration is rejected before any remote
    /// command runs.
    ///
    /// Also returns an error from [`resolve_deploy_names`] when a name, the
    /// user, the app dir or the profile is too long or has a character that a
    /// remote shell, `systemctl` or a unit file can read as code.
    pub fn resolve(cfg: &DeployConfig, project_name: &str) -> Result<Self, String> {
        let non_blank = |s: &Option<String>| {
            s.as_ref()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };

        let DeployNames {
            app_name,
            app_dir,
            service_name,
            profile,
        } = resolve_deploy_names(cfg, project_name)?;

        let tls_host = if cfg.tls.enabled {
            let host = non_blank(&cfg.tls.host).ok_or_else(|| {
                "[deploy.tls] requires a non-empty `host` when enabled: set \
                 `[deploy.tls] host = \"<public-hostname>\"` in autumn.toml to the DNS \
                 name the TLS certificate should be issued for"
                    .to_owned()
            })?;
            Some(host)
        } else {
            None
        };

        Ok(Self {
            host: non_blank(&cfg.host),
            user: cfg.user.clone(),
            ssh_port: cfg.ssh_port,
            app_name,
            app_dir,
            service_name,
            readiness_timeout_secs: cfg.readiness_timeout_secs,
            keep_releases: cfg.keep_releases,
            profile,
            tls_enabled: cfg.tls.enabled,
            tls_host,
            install_proxy: cfg.install_proxy,
            sqlite_data: SqliteDataPlacement::None,
            release_payloads: Vec::new(),
            role: None,
            group_roles: cfg.group_hosts()?,
        })
    }

    /// Attach the `SQLite` data-file placement this deploy must honor (issue
    /// #1909). See [`SqliteDataPlacement`].
    #[must_use]
    pub fn with_sqlite_data_placement(mut self, placement: SqliteDataPlacement) -> Self {
        self.sqlite_data = placement;
        self
    }

    /// Attach the basenames this deploy uploads into the release dir. See
    /// [`Self::release_payloads`].
    #[must_use]
    pub fn with_release_payloads(mut self, payloads: Vec<String>) -> Self {
        self.release_payloads = payloads;
        self
    }

    /// The release-relative data file, when the deploy manages one.
    #[must_use]
    pub fn relative_sqlite_data_file(&self) -> Option<&str> {
        match &self.sqlite_data {
            SqliteDataPlacement::Relative(rel) => Some(rel),
            SqliteDataPlacement::None | SqliteDataPlacement::Persistent(_) => None,
        }
    }

    /// The absolute operator-managed data file, when there is one to verify.
    #[must_use]
    pub fn persistent_sqlite_data_file(&self) -> Option<&str> {
        match &self.sqlite_data {
            SqliteDataPlacement::Persistent(path) => Some(path),
            SqliteDataPlacement::None | SqliteDataPlacement::Relative(_) => None,
        }
    }

    /// Persistent per-app dir shared across releases (holds the secret env
    /// file). The config manifest(s) uploaded for #1952 are NOT here — they are
    /// uploaded into each release's own dir ([`Self::releases_dir`]) so a
    /// rollback reads the manifest that shipped with the release it rolls back
    /// to; the deployed systemd unit points `AUTUMN_MANIFEST_DIR` at that
    /// release dir, not at this one.
    #[must_use]
    pub fn shared_dir(&self) -> String {
        format!("{}/shared", self.app_dir)
    }

    /// Remote path to the `EnvironmentFile` holding secrets (mode `0600`), kept
    /// out of the world-readable systemd unit.
    #[must_use]
    pub fn env_file(&self) -> String {
        format!("{}/autumn.env", self.shared_dir())
    }

    /// Directory holding timestamped release dirs.
    #[must_use]
    pub fn releases_dir(&self) -> String {
        format!("{}/releases", self.app_dir)
    }

    /// Symlink pointing at the currently-serving release.
    #[must_use]
    pub fn current_symlink(&self) -> String {
        format!("{}/current", self.app_dir)
    }

    /// The maintenance flag file this host's slot units read (issue #1621, R1).
    ///
    /// It lives in the SHARED dir, not a release dir: the runtime's default flag
    /// path is cwd-relative and a slot unit's `WorkingDirectory` is the release dir,
    /// so a cutover would orphan the flag and silently un-maintain the host.
    /// `shared/` is created by `prepare-dirs`, survives cutovers, rollbacks and
    /// pruning, and is seen by BOTH slots — so a flag written here means the same
    /// thing before and after a deploy. [`render_app_unit`] stamps this path into
    /// every slot unit via `AUTUMN_MAINTENANCE_FLAG_FILE`, and the fleet
    /// `deploy maintenance` fan-out writes exactly here.
    ///
    /// The file NAME comes from `autumn_web` — the CLI never re-declares a wire
    /// path the framework owns.
    ///
    /// [`render_app_unit`]: super::plan::render_app_unit
    #[must_use]
    pub fn maintenance_flag_file(&self) -> String {
        format!(
            "{}/{}",
            self.shared_dir(),
            autumn_web::maintenance::MAINTENANCE_FLAG_BASENAME
        )
    }

    /// Persistent directory holding the `SQLite` data file across releases
    /// (issue #1909).
    ///
    /// It sits under `shared/` for the reason the maintenance flag does: `shared/`
    /// survives cutovers, rollbacks and pruning, and both slots see it. A release
    /// dir is the opposite — replaced on every deploy, deleted by retention. The
    /// directory itself is created by the data-link op, not by `prepare-dirs`.
    #[must_use]
    pub fn shared_data_dir(&self) -> String {
        format!("{}/data", self.shared_dir())
    }

    /// Absolute path of the persistent `SQLite` data file, or `None` when this
    /// app has none to keep (Postgres, or an already-absolute `SQLite` path).
    #[must_use]
    pub fn shared_sqlite_data_file(&self) -> Option<String> {
        self.relative_sqlite_data_file()
            .map(|rel| format!("{}/{rel}", self.shared_data_dir()))
    }

    /// Marker recording that the shared `SQLite` database has been seen to exist
    /// (issue #1909, #2589 item 17).
    ///
    /// It lives in `shared/`, **never** in `shared/data`: the state it exists to
    /// detect is `shared/data` being an unavailable mount, and a marker inside
    /// that mount would disappear with it and report the very "never created"
    /// answer it is there to refute.
    ///
    /// Absent means the database has never been established, so a missing file is
    /// a genuine first deploy. Present means it must be there, so a missing file
    /// is a fault — an unmounted volume — and the deploy stops rather than
    /// creating a fresh database and orphaning the original.
    #[must_use]
    pub fn sqlite_data_marker_file(&self) -> String {
        format!("{}/sqlite-data-adopted", self.shared_dir())
    }
}

/// Validate the `[deploy]` host spelling(s) and return the ordered target list
/// (issue #1621, AC-1).
///
/// Accepts either the historical scalar `[deploy] host` or the fleet list
/// `[deploy] hosts`, never both, and returns the trimmed addresses **in
/// declaration order** — the order of `hosts` IS the rollout order, so nothing
/// here may sort or regroup it. An empty result means neither spelling configured
/// a target; that is a valid state at rest (`deploy plan` renders without one and
/// the `ssh_reachability` grader reports it), so it is NOT an error here.
///
/// Every rule fails closed BEFORE any remote command runs and names the offending
/// key/index/value, matching the house style of the other deploy refusals.
///
/// # Errors
///
/// Returns a message when `host` and `hosts` are both configured, when a `hosts`
/// entry is blank, or when a `hosts` entry repeats (compared after trimming).
/// Also returns a message when a host has a character that is not safe in a
/// host name (see `check_deploy_host`).
// `pub(crate)`: `doctor` enumerates deploy targets through this, so it grades the same
// fleet `deploy check` does. clippy flags it as redundant (private module, bin-only
// crate).
#[allow(clippy::redundant_pub_crate)]
pub fn deploy_host_list(cfg: &DeployConfig) -> Result<Vec<String>, String> {
    let hosts = deploy_host_list_unchecked(cfg)?;
    for host in &hosts {
        check_deploy_host(host)?;
    }
    Ok(hosts)
}

/// [`deploy_host_list`] without the host-name check.
pub(super) fn deploy_host_list_unchecked(cfg: &DeployConfig) -> Result<Vec<String>, String> {
    // `[[deploy.groups]]`: the group order, then the host order.
    if !cfg.groups.is_empty() {
        return Ok(cfg.group_hosts()?.into_iter().map(|g| g.host).collect());
    }
    let host = cfg
        .host
        .as_deref()
        .map(str::trim)
        .filter(|host| !host.is_empty());

    if host.is_some() && !cfg.hosts.is_empty() {
        return Err(
            "`[deploy] host` and `[deploy] hosts` are mutually exclusive: keep the \
             single-server `[deploy] host = \"<address>\"` or the fleet list \
             `[deploy] hosts = [\"<address>\", …]` in autumn.toml, not both (#1621)"
                .to_owned(),
        );
    }

    if cfg.hosts.is_empty() {
        return Ok(host.map(str::to_owned).into_iter().collect());
    }

    // A blank entry would become a hostless SSH target that fails mid-rollout, after
    // earlier hosts already cut over. The index is 0-based.
    let mut hosts: Vec<String> = Vec::with_capacity(cfg.hosts.len());
    for (index, entry) in cfg.hosts.iter().enumerate() {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            return Err(format!(
                "`[deploy] hosts` entry {index} is blank: every fleet entry must be an \
                 SSH-reachable hostname or IP (#1621)"
            ));
        }

        // A duplicate host sees its own new release as live on the second pass, flips the
        // slots back and corrupts the previous-release chain rollback relies on. DNS
        // aliases of one machine are not detected.
        if hosts.iter().any(|seen| seen == trimmed) {
            return Err(format!(
                "`[deploy] hosts` lists `{trimmed}` more than once: each fleet host must \
                 appear exactly once — deploying the same server twice corrupts its \
                 previous-release chain (#1621)"
            ));
        }
        hosts.push(trimmed.to_owned());
    }

    Ok(hosts)
}

/// Build the `ssh`/`scp` executor for one host.
///
/// Every deploy, status, rollback and maintenance path uses this. It refuses a
/// user or host that `ssh` can read as an option. A missing host gives
/// [`DEPLOY_HOST_MISSING_DETAIL`].
pub(super) fn ssh_executor(cfg: &ResolvedDeployConfig) -> Result<exec::SshExecutor, DeployError> {
    exec::SshTarget::from_resolved(cfg)
        .map_err(|e| DeployError::Config(e.to_string()))?
        .map(exec::SshExecutor::new)
        .ok_or_else(|| DeployError::Config(DEPLOY_HOST_MISSING_DETAIL.to_owned()))
}

/// Narrow the configured host list to the `--only` selection (issue #1621, §3.2)
/// — **pure**, so the refusal lands before any config is even resolved.
///
/// Rules:
///
/// - An empty selection is the whole fleet (the default, and the only shape a
///   single-host config ever sees).
/// - The result keeps **declaration order**, not the order the flags were typed:
///   `[deploy] hosts` order IS the rollout order, and letting `--only c --only a`
///   reverse it would silently invert a rolling deploy.
/// - An unknown name is a hard error that quotes the name and lists the configured
///   hosts. Guessing (prefix match, DNS resolution) would let a typo deploy the
///   wrong machine, and silently deploying nothing would be worse still.
/// - A repeated name selects that host once.
///
/// # Errors
///
/// Returns a message naming the unmatched entry and listing the configured hosts.
pub(super) fn select_hosts(configured: &[String], only: &[String]) -> Result<Vec<String>, String> {
    if only.is_empty() {
        return Ok(configured.to_vec());
    }

    for wanted in only {
        let wanted = wanted.trim();
        if !configured.iter().any(|host| host == wanted) {
            let known = if configured.is_empty() {
                "none — set `[deploy] hosts` in autumn.toml first".to_owned()
            } else {
                configured.join(", ")
            };
            return Err(format!(
                "`--only {wanted}` names a host that is not in this project's deploy \
                 configuration. Configured hosts: {known}. `--only` selects from that list \
                 verbatim — it never resolves or guesses a name, so a typo can't deploy the \
                 wrong machine (#1621)"
            ));
        }
    }

    // Filter the configured list so the result keeps declaration (rollout) order and
    // drops repeated flags.
    Ok(configured
        .iter()
        .filter(|host| only.iter().any(|wanted| wanted.trim() == host.as_str()))
        .cloned()
        .collect())
}
