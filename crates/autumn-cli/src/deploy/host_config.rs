//! The `host_config` preflight row: does the app boot with what the host gets?
//!
//! The other rows grade the config as this machine resolves it, with `.env`
//! and the shell on top. The host gets less: the manifests and a short env
//! file. A Redis URL in `.env.prod` passes here and is absent there. So this
//! row loads the config from those files alone, in a child process with no
//! other environment, and names the settings that stay behind.
//!
//! The row warns and never stops a deploy. The operator can set a value on the
//! host, and this machine cannot see that.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use autumn_web::config::{Env, OsEnv};

use super::exec::{ManifestUpload, Secret};
use super::release_files::manifest_project_dirs;
use super::resolved::{ResolvedDeployConfig, canonicalize_deploy_profile};
use super::resolved_fleet::{PreflightCheck, ResolvedFleet};
use super::runtime_config::ForcedProfileEnv;

const NAME: &str = "host_config";

/// What [`render_app_unit`](super::plan::render_app_unit) sets on the host,
/// apart from the env file. A local value for one of these changes nothing
/// there.
const SET_BY_UNIT: [&str; 2] = ["AUTUMN_SERVER__HOST", "AUTUMN_SERVER__PORT"];

/// Other names for the URL that the env file carries as `AUTUMN_DATABASE__URL`.
const DATABASE_URL_NAMES: [&str; 2] = ["AUTUMN_DATABASE__PRIMARY_URL", "DATABASE_URL"];

/// Grade the config the host gets: `manifests`, the env file and the role file.
pub(super) fn check_host_config(
    resolved: &ResolvedDeployConfig,
    fleet: &ResolvedFleet,
    env_file: &Secret,
    manifests: &[ManifestUpload],
) -> PreflightCheck {
    let sent = env_file_vars(env_file);
    let dirs = manifest_project_dirs();
    let profile = canonicalize_deploy_profile(&resolved.profile);
    let mut not_sent = match local_vars(&dirs[0], &resolved.profile) {
        Ok(local) => settings_not_sent(&local, &sent, !resolved.group_roles.is_empty()),
        Err(error) => return grade(&[], Err(error)),
    };
    not_sent.extend(credentials_not_sent(&dirs[0], &profile));

    let roles: BTreeSet<Option<&str>> = fleet.hosts.iter().map(|h| h.role.as_deref()).collect();
    let problems = load_as_host(&sent, manifests, &roles).map_err(|error| error.to_string());
    grade(&not_sent, problems)
}

/// Grade the outcome (pure). `problems` are the reasons boot stops.
fn grade(not_sent: &[String], problems: Result<Vec<String>, String>) -> PreflightCheck {
    let missing =
        (!not_sent.is_empty()).then(|| format!("the deploy does not send {}", not_sent.join(", ")));
    let (detail, hint) = match problems {
        Err(error) => (
            format!("could not load the config as the host does: {error}"),
            "Run `autumn deploy check` again; report it if it repeats",
        ),
        Ok(problems) if !problems.is_empty() => {
            let stops = format!(
                "with only what the deploy sends, the app stops at boot: {}",
                problems.join("; ")
            );
            (
                std::iter::once(stops)
                    .chain(missing)
                    .collect::<Vec<_>>()
                    .join("; "),
                "Set the missing values on each host, or in autumn.toml if they are not secret",
            )
        }
        Ok(_) => match missing {
            Some(missing) => (
                missing,
                "The app runs without these: set them on each host, or in autumn.toml if they \
                 are not secret",
            ),
            None => return PreflightCheck::pass(NAME, "boot accepts the config the host gets"),
        },
    };
    PreflightCheck {
        deferred: true,
        ..PreflightCheck::fail(NAME, detail, hint)
    }
}

/// The variables of the env file, as systemd reads them.
fn env_file_vars(env_file: &Secret) -> BTreeMap<String, String> {
    env_file
        .expose()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// The settings this machine gives the app: every variable of the `.env` files
/// the deploy reads, and the `AUTUMN_SECTION__KEY` variables of the shell.
fn local_vars(dir: &Path, profile: &str) -> Result<BTreeMap<String, String>, String> {
    let gating = ForcedProfileEnv {
        profile: profile.to_owned(),
        inner: OnlyDotenvSwitch,
    };
    let dotenv = autumn_web::dotenv::resolve_dotenv_vars_in(
        dir,
        &canonicalize_deploy_profile(profile),
        &gating,
    )
    .map_err(|error| error.to_string())?;
    let shell = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)));
    Ok(merge_local(dotenv, shell))
}

/// The shell wins over `.env`, as it does in the loader (pure).
fn merge_local(
    dotenv: Vec<(String, String)>,
    shell: impl IntoIterator<Item = (String, String)>,
) -> BTreeMap<String, String> {
    let mut local: BTreeMap<String, String> = dotenv.into_iter().collect();
    for (key, value) in shell {
        let is_setting = matches!(key.as_str(), "AUTUMN_MASTER_KEY" | "AUTUMN_ROLE")
            || (key.starts_with("AUTUMN_") && key.contains("__"));
        if is_setting || local.contains_key(&key) {
            local.insert(key, value);
        }
    }
    local
}

/// An [`Env`] that has only the `AUTUMN_DOTENV` switch, so a variable that is
/// also in the shell stays in the list of `.env` variables.
struct OnlyDotenvSwitch;

impl Env for OnlyDotenvSwitch {
    fn var(&self, key: &str) -> Result<String, std::env::VarError> {
        if key == "AUTUMN_DOTENV" {
            OsEnv.var(key)
        } else {
            Err(std::env::VarError::NotPresent)
        }
    }
}

/// The names in `local` that the host does not get (pure). Never a value.
///
/// The database URL reaches the host under one name, so its other names are
/// not listed. Any other setting with an equal value is: the host does not get it.
fn settings_not_sent(
    local: &BTreeMap<String, String>,
    sent: &BTreeMap<String, String>,
    has_group_roles: bool,
) -> Vec<String> {
    local
        .iter()
        .filter(|(key, value)| {
            let (key, value) = (key.as_str(), value.trim());
            let arrives = sent.contains_key(key)
                || (DATABASE_URL_NAMES.contains(&key)
                    && sent
                        .get("AUTUMN_DATABASE__URL")
                        .is_some_and(|url| url == value))
                || SET_BY_UNIT.contains(&key)
                || (has_group_roles && key == "AUTUMN_ROLE");
            // Read by this CLI, not by the app.
            let for_cli = key.starts_with("AUTUMN_DEPLOY__") || key == "AUTUMN_DOTENV";
            !(value.is_empty() || arrives || for_cli)
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// The encrypted credentials the app has here. No deploy step uploads them, and
/// the app takes a missing file as "no credentials".
fn credentials_not_sent(dir: &Path, profile: &str) -> Option<String> {
    let name = autumn_web::credentials::credentials_path(profile, Path::new(""));
    dir.join(&name)
        .is_file()
        .then(|| name.display().to_string())
}

/// Load the config once per role from a copy of the uploaded files, and return
/// the reasons boot stops.
fn load_as_host(
    sent: &BTreeMap<String, String>,
    manifests: &[ManifestUpload],
    roles: &BTreeSet<Option<&str>>,
) -> std::io::Result<Vec<String>> {
    // The directory is owner-only: a manifest can hold inline secrets.
    let release = tempfile::tempdir()?;
    for manifest in manifests {
        std::fs::copy(
            &manifest.local,
            release.path().join(&manifest.remote_basename),
        )?;
    }
    let mut problems = BTreeSet::new();
    for role in roles {
        let mut env = sent.clone();
        if let Some(role) = role {
            env.insert("AUTUMN_ROLE".to_owned(), (*role).to_owned());
        }
        problems.extend(crate::doctor::boot_problems_in(release.path(), &env)?);
    }
    Ok(problems.into_iter().collect())
}

#[cfg(test)]
mod tests;
