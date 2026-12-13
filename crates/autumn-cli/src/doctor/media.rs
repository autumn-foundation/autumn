//! Deploy preflight and media host checks.

use autumn_web::config::DeployConfig;

use super::types::{CheckResult, CheckStatus};

/// Map a shared `autumn deploy` preflight grader result into a doctor
/// [`CheckResult`] under the given (deploy-namespaced) name. A passing grader
/// becomes a `Pass`; a failing one becomes a `Fail` so `doctor --strict` treats
/// a broken deploy target as a hard error, consistent with the other
/// config-gated checks.
pub(super) fn deploy_preflight_result(
    name: &'static str,
    check: crate::deploy::PreflightCheck,
) -> CheckResult {
    CheckResult {
        name,
        status: if check.passed {
            CheckStatus::Pass
        } else {
            CheckStatus::Fail
        },
        detail: Some(check.detail),
        hint: check.hint,
    }
}

/// One `autumn doctor` check, run on its own thread.
pub(super) type DoctorTask = Box<dyn FnOnce() -> CheckResult + Send>;

/// Map a media host check into a doctor result (#1974).
///
/// A deferred check (for example an env-indirected `[media.ffmpeg] bin`) is a
/// warning, because `deploy up` does not stop on it either.
pub(super) fn media_check_result(check: crate::deploy::PreflightCheck) -> CheckResult {
    CheckResult {
        name: check.name,
        status: if check.passed {
            CheckStatus::Pass
        } else if check.deferred {
            CheckStatus::Warn
        } else {
            CheckStatus::Fail
        },
        detail: Some(check.detail),
        hint: check.hint,
    }
}

/// The SSH target for the media host checks: the one `[deploy]` host.
///
/// Media provisioning supports one host, so a fleet or an empty host list is
/// an error. [`crate::deploy::exec::SshTarget::new`] refuses a user or host
/// that `ssh` can read as an option. The deploy paths use the same check.
pub(super) fn media_ssh_target(
    hosts: &Result<Vec<String>, String>,
    deploy_cfg: &DeployConfig,
) -> Result<crate::deploy::exec::SshTarget, String> {
    match hosts.as_ref()?.as_slice() {
        [host] => crate::deploy::exec::SshTarget::new(host, &deploy_cfg.user, deploy_cfg.ssh_port)
            .map_err(|e| e.to_string()),
        others => Err(format!(
            "MediaMTX provisioning needs exactly one `[deploy]` host; found {}",
            others.len()
        )),
    }
}

/// Doctor tasks for an enabled `[media.mediamtx]` section (#1974).
///
/// The two config-only checks always run. Offline, `host` is `None`. With
/// `--online`, `Some(Ok(factory))` runs the four host checks on executors from
/// `factory`. `Some(Err(text))` fails each host check with `text`.
pub(super) fn media_doctor_tasks<E, F>(
    cfg: &crate::deploy::media::MediaMtxHostConfig,
    ffmpeg_bin: &str,
    host: Option<Result<F, String>>,
) -> Vec<DoctorTask>
where
    E: crate::deploy::exec::DeployExecutor + 'static,
    F: Fn() -> E + Clone + Send + 'static,
{
    use crate::deploy::media;

    let mut tasks: Vec<DoctorTask> = Vec::new();
    for pure in [
        media::mediamtx_ports_distinct,
        media::mediamtx_ports_match_bases,
    ] {
        let cfg = cfg.clone();
        tasks.push(Box::new(move || media_check_result(pure(&cfg))));
    }
    let Some(host) = host else {
        return tasks;
    };
    let names = [
        media::CHECK_FFMPEG_PREFLIGHT,
        media::CHECK_MEDIAMTX_BINARY,
        media::CHECK_RECORDINGS_DIR_WRITABLE,
        media::CHECK_MEDIAMTX_PORTS_AVAILABLE,
    ];
    match host {
        Ok(executor) => {
            let ffmpeg_bin = ffmpeg_bin.to_owned();
            let exec = executor.clone();
            tasks.push(Box::new(move || {
                media_check_result(media::ffmpeg_preflight(&exec(), &ffmpeg_bin))
            }));
            let host_checks: [fn(&E, &media::MediaMtxHostConfig) -> crate::deploy::PreflightCheck;
                3] = [
                media::mediamtx_binary_preflight,
                media::recordings_dir_writable,
                media::mediamtx_ports_available,
            ];
            for check in host_checks {
                let (cfg, exec) = (cfg.clone(), executor.clone());
                tasks.push(Box::new(move || media_check_result(check(&exec(), &cfg))));
            }
        }
        Err(message) => {
            for name in names {
                let message = message.clone();
                tasks.push(Box::new(move || CheckResult {
                    name,
                    status: CheckStatus::Fail,
                    detail: Some(message),
                    hint: Some(MEDIA_HOST_HINT),
                }));
            }
        }
    }
    tasks
}

/// Hint for a media host check that has no single host to run on.
pub(super) const MEDIA_HOST_HINT: &str =
    "Set one `[deploy] host` for MediaMTX provisioning (a media fleet is not supported)";

/// Resolve the `[deploy]` doctor branch from the merged active-profile runtime
/// table.
///
/// Returns `(Some(cfg), None)` when `[deploy]` is present and parses (run the
/// preflight graders), `(None, None)` when `[deploy]` is absent (skip the
/// preflight gracefully), and `(None, Some(fail))` when `[deploy]` is present
/// but a field has the wrong type. That last case is the important one: dropping
/// the parse error with `.ok()` would silently skip every deploy check while
/// `autumn deploy` (which loads the same `[deploy]` via `AutumnConfig::load()`)
/// fails on it — so `doctor --strict` would greenlight a config the deploy path
/// cannot parse. The `[deploy]` schema carries no secrets, so echoing the serde
/// error into the check detail is safe.
pub(super) fn resolve_deploy_doctor_config(
    merged: &toml::Table,
    env: &dyn autumn_web::config::Env,
) -> (Option<DeployConfig>, Option<CheckResult>) {
    // A malformed merged `[deploy]` table fails regardless of env: `AutumnConfig::load()`
    // cannot deserialize it either, so `autumn deploy` cannot run.
    let mut deploy_cfg = match merged.get("deploy").cloned() {
        Some(value) => match value.try_into::<DeployConfig>() {
            Ok(cfg) => Some(cfg),
            Err(err) => {
                return (
                    None,
                    Some(CheckResult {
                        name: "deploy_config",
                        status: CheckStatus::Fail,
                        detail: Some(format!("[deploy] is present but invalid: {err}")),
                        hint: Some(
                            "Fix the [deploy] section in autumn.toml so its fields match the \
                             expected types (see `autumn deploy check`)",
                        ),
                    }),
                );
            }
        },
        None => None,
    };
    // Apply `AUTUMN_DEPLOY__*` overrides as `AutumnConfig::load()` does, so doctor grades the
    // same target as `autumn deploy check`. An env-only `AUTUMN_DEPLOY__HOST` yields
    // `Some(DeployConfig)`; with no TOML and no env this stays `None` and the preflight skips.
    autumn_web::config::apply_deploy_env_overrides(&mut deploy_cfg, env);
    // Use the same name check as `autumn deploy`, so doctor does not pass a
    // config that every deploy command refuses.
    let names = deploy_cfg.as_ref().map(|cfg| {
        crate::deploy::resolve_deploy_names(cfg, &crate::deploy::resolve_project_name())
    });
    if let Some(Err(message)) = names {
        return (
            deploy_cfg,
            Some(CheckResult {
                name: "deploy_config",
                status: CheckStatus::Fail,
                detail: Some(message),
                hint: Some(
                    "Change the [deploy] value in autumn.toml to a permitted value \
                     (see `autumn deploy check`)",
                ),
            }),
        );
    }
    (deploy_cfg, None)
}

/// Load guard mirroring what `autumn deploy check` does
/// (`deploy/runtime_config.rs::load_runtime_config`): attempt to load the full runtime
/// [`autumn_web::config::AutumnConfig`] under the DEPLOY profile via the SAME
/// `AutumnConfig::load_with_env_lenient_unknown_roots` call, using the
/// profile-forced env overlay (`deploy::deploy_profile_env_overlay`) the caller
/// already built.
///
/// `run()`'s deploy value graders build the merged TOML table with
/// [`get_merged_toml_table_runtime`], whose profile-override read swallows a
/// parse/IO error with `.ok()` — so a MALFORMED or unreadable
/// `autumn-<profile>.toml` override is silently DROPPED and doctor grades only
/// the base values, PASSING `--strict`. `autumn deploy check`, by contrast,
/// loads the config under the deploy profile and FAILS on the same override.
/// This guard closes that gap: when the deploy-profile load errors it returns a
/// FAILING `deploy_config` check reporting the load error; when it succeeds it
/// returns `None` and the existing value grading proceeds.
///
/// Lenient toward unknown top-level roots (#2063): as of the deploy CLI's move
/// to `AutumnConfig::load_with_env_lenient_unknown_roots`
/// (`deploy/runtime_config.rs::load_runtime_config`), `autumn deploy check`/`up` accept a
/// plugin-owned top-level root (e.g. `[media]`) as opaque and defer to app boot.
/// This guard MUST use the SAME lenient loader so `doctor --strict` and `deploy
/// check` agree: a plugin root that passes `deploy check` no longer FAILS the
/// doctor deploy-config check. Malformed TOML and typos inside a KNOWN/core
/// section stay fatal in the lenient loader, so those still fail here exactly as
/// they fail `deploy check`.
///
/// Additive: on a well-formed, deployable config the load succeeds — that is
/// exactly what lets `autumn deploy check` pass — so this never newly fails a
/// valid override.
///
/// [`get_merged_toml_table_runtime`]: super::toml_sources::get_merged_toml_table_runtime
pub(super) fn deploy_profile_config_load_check(
    deploy_profile_raw: &str,
    env: &dyn autumn_web::config::Env,
) -> Option<CheckResult> {
    match autumn_web::config::AutumnConfig::load_with_env_lenient_unknown_roots(env) {
        Ok(_) => None,
        Err(err) => Some(CheckResult {
            name: "deploy_config",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "deploy profile config failed to load under `[deploy] profile = \
                 {deploy_profile_raw}`: {err} — `autumn deploy check` would reject this"
            )),
            hint: Some(
                "Fix the deploy-profile config (e.g. a malformed or unreadable \
                 autumn-<profile>.toml override) so it loads under the deploy profile \
                 (see `autumn deploy check`)",
            ),
        }),
    }
}
