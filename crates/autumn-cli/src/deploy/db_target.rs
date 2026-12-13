//! Status port, database URL and `SQLite` placement.

use autumn_web::config::{AutumnConfig, Env};
use std::path::PathBuf;

use super::release_files::{first_dir_with_file, manifest_project_dirs, release_payload_basenames};
use super::resolved::{ResolvedDeployConfig, SqliteDataPlacement, canonicalize_deploy_profile};
use super::runtime_config::{
    ForcedProfileEnv, deep_merge_toml, load_runtime_config, profile_inline_lookup_names,
    profile_section_from_base_toml,
};
use super::sqlite_data::{SqliteDataFile, classify_sqlite_data_file};
use super::types::DeployError;

/// The public port `autumn deploy status` probes each host against, plus the
/// reason it had to be resolved the hard way (issue #1621, review round 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct StatusPort {
    /// The port `[server] port` resolves to under the TARGET deploy profile.
    pub(super) port: u16,
    /// `None` on the normal path (the whole runtime config validated). `Some` when
    /// the config did NOT validate under the deploy profile and the port was read
    /// from the layered TOML/env without validation — the caller must say so out
    /// loud rather than report against a silently-chosen port.
    pub(super) degraded: Option<String>,
}

/// Resolve the probe port for `deploy status` WITHOUT making an unrelated
/// application-config error take the fleet's only read-only incident command
/// offline (issue #1621, review round 1).
///
/// `status` needs exactly one value from the application config: `server.port`,
/// the public port kamal-proxy binds — the number every per-host slot port is
/// derived from and the one the proxy-port-mismatch drift rule compares against.
/// Routing that through [`load_runtime_config`] validated the ENTIRE config under
/// the deploy profile, so an invalid `[scheduler]`, `[mail]`, `[database]` or
/// `[security]` setting aborted the command **before a single host was probed** —
/// exactly when an operator needs to see the fleet.
///
/// The strict load stays the primary path, so a project whose config is fine gets
/// byte-identical behaviour and the identical port. Only when it fails does this
/// fall back to reading the DECLARED port out of the same base+profile TOML layers
/// (plus the same `.env.<profile>`/OS env layer) the loader itself resolves it
/// from, and it reports the degradation. It never guesses: the fallback value is
/// the operator's own declared port, or the framework default when nothing
/// declares one.
///
/// `check`, `rollback` and `up` deliberately keep the strict load: they grade and
/// upload runtime VALUES (the signing secret, the DB URL), so an invalid config
/// must stop them. `plan` never loads the runtime config at all.
pub(super) fn status_public_port(
    resolved: &ResolvedDeployConfig,
) -> Result<StatusPort, DeployError> {
    let loaded = load_runtime_config(&resolved.profile);
    status_public_port_with(&manifest_project_dirs(), &resolved.profile, loaded)
}

/// Pure core of [`status_public_port`] over an explicit search path and an
/// already-attempted load, so both branches are unit-testable against temp dirs.
pub(super) fn status_public_port_with(
    dirs: &[PathBuf],
    profile_raw: &str,
    loaded: Result<AutumnConfig, DeployError>,
) -> Result<StatusPort, DeployError> {
    match loaded {
        Ok(config) => Ok(StatusPort {
            port: config.server.port,
            degraded: None,
        }),
        Err(err) => {
            // Select the env layer as the strict load does, so a port set only in `.env.prod` still
            // wins. An unreadable `.env` is still fatal: it is not an unrelated app setting.
            let overlay = deploy_profile_env_overlay(profile_raw)?;
            Ok(StatusPort {
                port: declared_server_port_in(dirs, profile_raw, &overlay)
                    .unwrap_or_else(|| AutumnConfig::default().server.port),
                degraded: Some(err.to_string()),
            })
        }
    }
}

/// Read the DECLARED `[server] port` for a deploy profile without validating (or
/// even fully deserializing) the application config (issue #1621, review round 1).
///
/// Layers exactly as [`load_media_host_config_in`] does — base `autumn.toml` ←
/// inline `[profile.<name>]` ← `autumn-<profile>.toml` — because that is the same
/// order `AutumnConfig::load_with_env` merges them in, and then applies the env
/// layer ON TOP, because `AUTUMN_SERVER__PORT` is the highest-priority layer in the
/// loader too. So the number returned here is the number the strict load would
/// have produced, minus the validation.
///
/// `None` means no layer declares a port; the caller substitutes the framework
/// default rather than inventing one. A malformed/unreadable layer is skipped
/// rather than fatal: this function runs only on the already-degraded path, where
/// refusing again would leave `deploy status` just as unavailable as before.
///
/// [`load_media_host_config_in`]: super::runtime_config::load_media_host_config_in
pub(super) fn declared_server_port_in(
    dirs: &[PathBuf],
    profile_raw: &str,
    env: &dyn Env,
) -> Option<u16> {
    // `AUTUMN_SERVER__PORT` beats every TOML layer. An unparseable value is ignored, as the
    // loader ignores it.
    if let Ok(raw) = env.var("AUTUMN_SERVER__PORT")
        && let Ok(port) = raw.trim().parse::<u16>()
    {
        return Some(port);
    }

    let mut merged = toml::Value::Table(toml::map::Map::new());
    let base_toml: Option<toml::Value> = first_dir_with_file(dirs, "autumn.toml")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok());
    let canonical = canonicalize_deploy_profile(profile_raw);
    if let Some(base) = &base_toml {
        deep_merge_toml(&mut merged, base.clone());
        for name in profile_inline_lookup_names(&canonical) {
            if let Some(section) = profile_section_from_base_toml(base, name) {
                deep_merge_toml(&mut merged, section);
            }
        }
    }
    for name in autumn_web::config::profile_override_file_lookup_names(&canonical, profile_raw) {
        let Some(path) = first_dir_with_file(dirs, &format!("autumn-{name}.toml")) else {
            continue;
        };
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(overlay) = toml::from_str::<toml::Value>(&text)
        {
            deep_merge_toml(&mut merged, overlay);
        }
        break;
    }

    merged
        .get("server")
        .and_then(|server| server.get("port"))
        .and_then(toml::Value::as_integer)
        .and_then(|port| u16::try_from(port).ok())
}

/// Build the profile-aware env overlay that [`load_runtime_config`] resolves the
/// deploy config under — the `.env.<profile>` overlay plus a forced
/// `AUTUMN_ENV` — WITHOUT loading [`AutumnConfig`].
///
/// `profile_raw` is the operator's trimmed RAW `[deploy] profile` spelling (as
/// stored on [`ResolvedDeployConfig::profile`] by [`trimmed_deploy_profile`]).
/// The `.env.<profile>` overlay is selected by the CANONICAL profile
/// ([`canonicalize_deploy_profile`]) so a `[deploy] profile` alias like
/// `production`/`PROD` still reads `.env.prod` (matching `AutumnConfig::load()`),
/// while the returned [`ForcedProfileEnv`] forces `AUTUMN_ENV` to the RAW
/// spelling so the loader layers `[profile.<profile>]` / `autumn-<profile>.toml`
/// under the operator's exact profile name, and reports `AUTUMN_DOTENV=1` so a
/// non-dev deploy profile still loads `.env.<profile>`.
///
/// `doctor` reuses this so its deploy secret/DB value graders resolve under the
/// `[deploy] profile` EXACTLY like `autumn deploy check` — same overlay
/// selection and same forced profile — rather than replicating (and risking
/// drift from) the layering.
///
/// # Errors
/// Returns [`DeployError::Config`] when a project-root `.env` file exists but
/// cannot be read or parsed.
///
/// [`trimmed_deploy_profile`]: super::resolved::trimmed_deploy_profile
// `pub(crate)`: used by `doctor`. clippy flags it as redundant (private module,
// bin-only crate).
#[allow(clippy::redundant_pub_crate)]
pub fn deploy_profile_env_overlay(profile_raw: &str) -> Result<impl Env, DeployError> {
    use autumn_web::config::OsEnv;
    // Reports `AUTUMN_DOTENV=1` so `.env.<profile>` loads for a non-dev profile, without
    // mutating the process env.
    let gating = ForcedProfileEnv {
        profile: profile_raw.to_owned(),
        inner: OsEnv,
    };
    // Pick the `.env` file by the canonical profile, so `production` or `PROD` reads
    // `.env.prod` as `AutumnConfig::load()` does. `AUTUMN_ENV` and the TOML override files
    // still see the raw spelling.
    let dotenv_profile = canonicalize_deploy_profile(profile_raw);
    let inner = autumn_web::dotenv::os_env_with_dotenv_for_profile_using(&gating, &dotenv_profile)
        .map_err(|e| DeployError::Config(e.to_string()))?;
    Ok(ForcedProfileEnv {
        profile: profile_raw.to_owned(),
        inner,
    })
}

/// Resolve the project's package name (for the `app_name` default), falling back
/// to the current directory name and finally to `"app"`.
// `pub(crate)`: `doctor` uses it for the same name check.
#[allow(clippy::redundant_pub_crate)]
pub fn resolve_project_name() -> String {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    crate::release::read_project_name(&cwd)
        .ok()
        .or_else(|| {
            cwd.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|n| !n.is_empty())
        })
        .unwrap_or_else(|| "app".to_owned())
}

/// Resolve the first *writable* database URL a deploy/migration would actually
/// act on, honoring shard-only deployments.
///
/// `autumn migrate` only ever targets a writable primary: the control
/// `primary_url`/`url`, or — for a shard-only app (one or more
/// `[[database.shards]]` with no control primary) — each shard's `primary_url`
/// (see `migrate::build_targets`). It never migrates against
/// `database.replica_url`. The DB-URL preflight must agree, so it returns the
/// first writable URL that resolves (control primary → first shard primary);
/// replicas are excluded because `autumn migrate` cannot migrate against a
/// replica. The grader never prints the value, so surfacing a shard URL here is
/// safe.
pub(super) fn resolve_writable_db_url(db: &autumn_web::config::DatabaseConfig) -> Option<&str> {
    db.effective_primary_url()
        .or_else(|| db.shards.first().map(|shard| shard.primary_url.as_str()))
}

/// The release-relative `SQLite` data-file path this deploy must keep persistent,
/// or `None` when there is none (issue #1909).
///
/// Only the [`SqliteDataFile::Relative`] case needs relocating. An absolute path
/// already survives a release swap, but is still carried through as
/// [`SqliteDataPlacement::Persistent`] so the deploy can verify on the HOST that
/// it is outside the releases dir — a symlinked `app_dir` defeats the local
/// lexical check (#2589 item 13). A refused configuration is caught by
/// [`grade_sqlite_data_persistence`] before any remote command runs.
///
/// [`grade_sqlite_data_persistence`]: super::sqlite_data::grade_sqlite_data_persistence
pub(super) fn sqlite_data_placement(
    config: &AutumnConfig,
    resolved: &ResolvedDeployConfig,
) -> SqliteDataPlacement {
    match classify_sqlite_data_file(resolve_writable_db_url(&config.database), resolved) {
        SqliteDataFile::Relative(rel) => SqliteDataPlacement::Relative(rel),
        SqliteDataFile::Persistent(path) => SqliteDataPlacement::Persistent(path),
        // A refused config never reaches the op builders: preflight fails first.
        SqliteDataFile::NotSqlite | SqliteDataFile::Refused(_) => SqliteDataPlacement::None,
    }
}

/// Attach the `SQLite` data-file contract to `resolved` (issue #1909).
///
/// `up`, `rollback` and `plan` all call this, so the plan shows the same data
/// steps the deploy runs (#2589 item 5). A Postgres app gets no change.
pub(super) fn with_sqlite_data_contract(
    resolved: &ResolvedDeployConfig,
    config: &AutumnConfig,
) -> ResolvedDeployConfig {
    resolved
        .clone()
        .with_release_payloads(release_payload_basenames(config, resolved))
        .with_sqlite_data_placement(sqlite_data_placement(config, resolved))
}

/// The reason preflight refuses the `SQLite` database, for `deploy plan`.
/// `None` when it is not refused.
pub(super) fn sqlite_plan_note(
    config: &AutumnConfig,
    resolved: &ResolvedDeployConfig,
) -> Option<String> {
    match classify_sqlite_data_file(resolve_writable_db_url(&config.database), resolved) {
        SqliteDataFile::Refused(reason) => Some(reason),
        SqliteDataFile::NotSqlite | SqliteDataFile::Relative(_) | SqliteDataFile::Persistent(_) => {
            None
        }
    }
}
