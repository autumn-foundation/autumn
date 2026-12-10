//! Group roles, release binary and manifest uploads.

use autumn_web::config::AutumnConfig;
use std::path::{Path, PathBuf};

use super::db_target::resolve_writable_db_url;
use super::exec;
use super::resolved::ResolvedDeployConfig;
use super::resolved_fleet::{PreflightCheck, ResolvedFleet};
use super::runtime_config::{
    deep_merge_toml, profile_inline_lookup_names, profile_section_from_base_toml,
};
use super::types::DeployError;

/// The `deploy_group_roles` check: each `[[deploy.groups]]` role is declared,
/// and a split role has a shared jobs backend. `None` without groups.
pub(super) fn grade_group_roles(
    config: &AutumnConfig,
    fleet: &ResolvedFleet,
) -> Option<PreflightCheck> {
    const NAME: &str = "deploy_group_roles";
    let shared = fleet.hosts.first()?;
    if shared.group_roles.is_empty() {
        return None;
    }
    // The roles in group order, each with its hosts.
    let mut roles: Vec<(&str, Vec<&str>)> = Vec::new();
    for group in &shared.group_roles {
        match roles.iter_mut().find(|(role, _)| *role == group.role) {
            Some((_, hosts)) => hosts.push(&group.host),
            None => roles.push((&group.role, vec![&group.host])),
        }
    }
    for (name, _) in &roles {
        let role = name
            .parse::<autumn_web::config::RoleName>()
            .map_err(|e| e.to_string())
            .and_then(|n| {
                autumn_web::config::resolve_role(&n, &config.roles).map_err(|e| e.to_string())
            });
        let role = match role {
            Ok(role) => role,
            Err(e) => {
                return Some(PreflightCheck::fail(
                    NAME,
                    format!("[[deploy.groups]] role {name:?}: {e}"),
                    "Declare the role as [roles.<name>] in autumn.toml, or use combined, web or worker",
                ));
            }
        };
        let backend = config.jobs.backend.as_str();
        let db_url = resolve_writable_db_url(&config.database);
        if autumn_web::config::split_role_requires_file_backed_sqlite(
            role.guard_base(),
            backend,
            db_url,
        ) {
            return Some(PreflightCheck::fail(
                NAME,
                format!(
                    "[[deploy.groups]] role {name:?} on jobs.backend = \"sqlite\" with an \
                     in-memory database: the app does not boot"
                ),
                "Point database.url at a sqlite:// file, or run the combined role",
            ));
        }
        if autumn_web::config::split_role_requires_durable_backend(role.guard_base(), backend) {
            return Some(PreflightCheck::fail(
                NAME,
                format!(
                    "[[deploy.groups]] role {name:?} on jobs.backend = \"{backend}\": a split \
                     role needs a queue that other processes share, and the app does not boot"
                ),
                "Set [jobs] backend = \"postgres\" or \"redis\", or run the combined role",
            ));
        }
    }
    let detail = roles
        .iter()
        .map(|(role, hosts)| format!("{role}: {}", hosts.join(", ")))
        .collect::<Vec<_>>()
        .join("; ");
    Some(PreflightCheck::pass(NAME, detail))
}

/// Resolve the local path to the pre-built release binary this deploy uploads.
///
/// Slice 1 does NOT rebuild from source — it uploads the standalone binary
/// produced by `autumn build --embed` at `target/release/{app_name}`, failing
/// with an actionable error when it is missing.
pub(super) fn resolve_release_binary(
    resolved: &ResolvedDeployConfig,
) -> Result<PathBuf, DeployError> {
    let path = PathBuf::from("target")
        .join("release")
        .join(&resolved.app_name);
    if path.exists() {
        Ok(path)
    } else {
        Err(DeployError::BinaryMissing(path.display().to_string()))
    }
}

/// Deterministic-per-second release id used to name the timestamped release dir.
/// Nondeterministic by design in production; tests inject a fixed id instead
/// through [`exec::first_deploy_ops`].
pub(super) fn default_release_id() -> String {
    jiff::Timestamp::now()
        .strftime("%Y%m%dT%H%M%SZ")
        .to_string()
}

/// Resolve the ordered local project directories the deploy reads config from.
///
/// Mirrors autumn-web's `find_config_file_named`, which is a *per-file*
/// manifest-dir-then-CWD fallback: `{AUTUMN_MANIFEST_DIR}/{file}` wins when it
/// exists, otherwise `{file}` relative to the CWD. So when `AUTUMN_MANIFEST_DIR`
/// is set we return `[manifest_dir, cwd]` (a file absent from the manifest dir
/// falls back to the CWD copy, exactly as the runtime would load it); when it is
/// unset we return `[cwd]` — the project root the rest of the deploy already
/// treats as authoritative (the release binary is resolved as
/// `target/release/<app>`).
pub(super) fn manifest_project_dirs() -> Vec<PathBuf> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if let Ok(dir) = std::env::var("AUTUMN_MANIFEST_DIR")
        && !dir.trim().is_empty()
    {
        let manifest_dir = PathBuf::from(dir);
        if manifest_dir == cwd {
            return vec![cwd];
        }
        return vec![manifest_dir, cwd];
    }
    vec![cwd]
}

/// First directory in `dirs` that holds `filename` as a regular file — the
/// deploy-side mirror of the runtime's `find_config_file_named` per-file
/// manifest-dir-then-CWD fallback.
pub(super) fn first_dir_with_file(dirs: &[PathBuf], filename: &str) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(filename)).find(|p| p.is_file())
}

/// Locate the RAW project config manifest file(s) to upload for #1952: the base
/// `autumn.toml` plus, when present, the profile-override sibling
/// `autumn-<profile>.toml` for the target deploy profile.
///
/// Pure over the passed `dirs`/`profile` so it is unit-testable against temp
/// dirs. We upload the raw files (NOT a flattened/merged config) because the app
/// applies its `[profile.<AUTUMN_ENV>]` overlay at runtime — `AUTUMN_ENV` is already
/// set in the uploaded env file — so shipping the raw manifest(s) preserves the
/// profile structure and matches the repo exactly.
///
/// The sibling lookup reuses the runtime's own pure profile helpers
/// (`autumn_web::config::normalize_profile_name` +
/// `profile_override_file_lookup_names`) so the deploy picks the SAME
/// `autumn-<profile>.toml` the host runtime will load — a single source of truth
/// prevents drift. The ordered lookup list is first-existing-wins (e.g.
/// `[deploy] profile = "Production"` prefers `autumn-production.toml` over
/// `autumn-prod.toml`, matching the runtime). `dirs` is the ordered
/// manifest-dir-then-CWD search path from [`manifest_project_dirs`]; each file is
/// resolved against it with the same per-file fallback the runtime's
/// `find_config_file_named` applies.
pub(super) fn manifest_uploads_in(dirs: &[PathBuf], profile: &str) -> Vec<exec::ManifestUpload> {
    let mut uploads = Vec::new();

    if let Some(base) = first_dir_with_file(dirs, "autumn.toml") {
        uploads.push(exec::ManifestUpload {
            local: base,
            remote_basename: "autumn.toml".to_owned(),
        });
    }

    // Upload the first override file that exists, under its own name, as the runtime loads
    // the first that exists. A blank profile falls back to `prod`.
    let normalized =
        autumn_web::config::normalize_profile_name(profile).unwrap_or_else(|| "prod".to_owned());
    for name in autumn_web::config::profile_override_file_lookup_names(&normalized, profile) {
        let basename = format!("autumn-{name}.toml");
        if let Some(local) = first_dir_with_file(dirs, &basename) {
            uploads.push(exec::ManifestUpload {
                local,
                remote_basename: basename,
            });
            break;
        }
    }

    // Ship the capacity contract the config names (#1733). Missing on the host, the
    // contract load fails and admission control silently falls open.
    if let Some(configured) = configured_capacity_contract(dirs, profile) {
        // The release dir is flat, but the config keeps the path it names, so a nested
        // contract would be missing where the app looks. Ship only a contract beside the
        // manifest; warn about a nested one.
        if Path::new(&configured)
            .parent()
            .is_some_and(|p| p != Path::new(""))
        {
            eprintln!(
                "\u{26A0}\u{FE0F}  warning: [server] capacity_contract is '{configured}', which is \
                 not beside autumn.toml.\n   The release directory is flat, so this file is NOT \
                 uploaded and the deployed app will\n   fall back to unlimited admission. Move the \
                 contract next to autumn.toml, or ship it\n   yourself as part of your release."
            );
        } else if let Some(local) = first_dir_with_file(dirs, &configured) {
            uploads.push(exec::ManifestUpload {
                local,
                remote_basename: configured,
            });
        }
    }

    uploads
}

/// `[server] capacity_contract` as the deployed config will see it.
///
/// Layers exactly as the runtime does — base `autumn.toml`, then the inline
/// `[profile.<name>]` sections of that same file, then the
/// `autumn-<profile>.toml` sibling — reusing the same helpers the media-host
/// resolution already mirrors. Getting this wrong is not cosmetic: a contract
/// configured only under `[profile.prod.server]` would be left out of the
/// release while the deployed runtime still resolves it, and admission control
/// would fall open with no signal.
///
/// A key present but empty clears the setting, matching the env override.
pub(super) fn configured_capacity_contract(dirs: &[PathBuf], profile: &str) -> Option<String> {
    // The base file is optional, as for the runtime: a deployment may ship only
    // `autumn-prod.toml`, and the contract it names must still be found.
    let mut merged = first_dir_with_file(dirs, "autumn.toml")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .unwrap_or_else(|| toml::Value::Table(toml::map::Map::new()));

    let canonical =
        autumn_web::config::normalize_profile_name(profile).unwrap_or_else(|| "prod".to_owned());

    // Inline `[profile.<name>]` overlays from the base file, alias first so the canonical
    // spelling wins, as in the runtime.
    for name in profile_inline_lookup_names(&canonical) {
        if let Some(section) = profile_section_from_base_toml(&merged.clone(), name) {
            deep_merge_toml(&mut merged, section);
        }
    }

    // Then the first existing `autumn-<profile>.toml` sibling.
    for name in autumn_web::config::profile_override_file_lookup_names(&canonical, profile) {
        if let Some(local) = first_dir_with_file(dirs, &format!("autumn-{name}.toml")) {
            if let Ok(text) = std::fs::read_to_string(&local)
                && let Ok(overlay) = toml::from_str::<toml::Value>(&text)
            {
                deep_merge_toml(&mut merged, overlay);
            }
            break;
        }
    }

    merged
        .get("server")
        .and_then(|server| server.get("capacity_contract"))
        .and_then(toml::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Locate the config manifest(s) to upload for the resolved deploy, reading from
/// the local project directories ([`manifest_project_dirs`]).
pub(super) fn locate_manifest_uploads(
    resolved: &ResolvedDeployConfig,
) -> Vec<exec::ManifestUpload> {
    manifest_uploads_in(&manifest_project_dirs(), &resolved.profile)
}

/// Every basename this deploy writes into the release directory (#2589 item 11).
///
/// The app binary plus the uploaded manifests — including a capacity contract
/// under whatever name the config gives it, which no static rule could predict.
/// `collides_with_release_payload` refuses a relative `SQLite` data file that
/// matches one, because the data link is made first and `scp` writes through it.
///
/// `config` is unused today and taken anyway: it is the value that decides the
/// manifest set, and threading it now keeps the signature honest if the payload
/// list ever stops being derivable from `resolved` alone.
pub(super) fn release_payload_basenames(
    _config: &AutumnConfig,
    resolved: &ResolvedDeployConfig,
) -> Vec<String> {
    let mut names = vec![resolved.app_name.clone()];
    names.extend(
        locate_manifest_uploads(resolved)
            .into_iter()
            .map(|upload| upload.remote_basename),
    );
    names
}

/// Format the operator-facing preflight line for the config-manifest upload
/// (#1952). Pure/testable: either a LOUD no-manifest warning (kills the previous
/// silent-defaults footgun) or a confirming line naming the uploaded file(s).
pub(super) fn manifest_preflight_notice(uploads: &[exec::ManifestUpload]) -> String {
    if uploads.is_empty() {
        return "\u{26A0}\u{FE0F}  warning: no autumn.toml found in the project directory; the \
                deployed app will run built-in defaults for all non-secret settings (secrets \
                still come from the env file). Add an autumn.toml to control the deployed \
                configuration."
            .to_owned();
    }
    let names: Vec<&str> = uploads.iter().map(|u| u.remote_basename.as_str()).collect();
    format!(
        "Uploading project config to the release dir: {}",
        names.join(", ")
    )
}
