//! Compression, offsite backup, dotenv and maintenance checks.

use super::types::{CheckResult, CheckStatus};

/// Check whether maintenance mode is currently active.
///
/// Warns (not fails) so `autumn doctor` stays green during planned windows.
/// Check whether response compression is configured for a production profile.
///
/// Compression is off by default (for BREACH/CRIME safety). When running in
/// production without compression this check emits a `Warn` so operators know
/// they may want to enable it (or document the deliberate choice to rely on a
/// CDN / reverse-proxy for compression instead).
pub fn check_compression_impl(compression_enabled: bool, is_production: bool) -> CheckResult {
    if is_production && !compression_enabled {
        return CheckResult {
            name: "compression",
            status: CheckStatus::Warn,
            detail: Some(
                "response compression is disabled in production; \
                 text payloads (HTML/JSON/CSS) are served uncompressed"
                    .into(),
            ),
            hint: Some(
                "Set [compression] enabled = true in autumn.toml (or AUTUMN_COMPRESSION__ENABLED=true) \
                 if you are not using a CDN or reverse-proxy that compresses for you. \
                 Read the BREACH/CRIME tradeoff in docs/guide/compression.md before enabling.",
            ),
        };
    }
    CheckResult {
        name: "compression",
        status: CheckStatus::Pass,
        detail: Some(if compression_enabled {
            "response compression is enabled".into()
        } else {
            "response compression is disabled (off by default; use CDN or enable explicitly)".into()
        }),
        hint: None,
    }
}

/// Config-presence view of `[backup.offsite]` for [`check_offsite_backup_impl`].
/// Holds only names/booleans — never a credential value.
#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools)] // a flat config-presence snapshot, not state
pub struct OffsiteBackupData {
    /// A `[backup.offsite]` section is present.
    pub configured: bool,
    /// The offsite bucket, when set.
    pub bucket: Option<String>,
    /// The configured access-key env var NAME (not value), when set.
    pub access_key_env: Option<String>,
    /// The configured secret-key env var NAME (not value), when set.
    pub secret_key_env: Option<String>,
    /// Whether the named access-key env var is actually present in the env.
    pub access_key_env_set: bool,
    /// Whether the named secret-key env var is actually present in the env.
    pub secret_key_env_set: bool,
    /// The offsite destination equals the app `[storage.s3]` bucket+endpoint and
    /// `allow_shared_bucket` was not set.
    pub shared_bucket_without_optin: bool,
}

/// Config-presence check for offsite backups (issue #1619). Never prints a
/// credential VALUE — only env-var names and the bucket. This is config-key
/// doctoring, not an alerting check.
#[must_use]
pub fn check_offsite_backup_impl(data: &OffsiteBackupData) -> CheckResult {
    const NAME: &str = "offsite_backup";
    if !data.configured {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: Some(
                "no offsite backup destination configured (a backup on the same disk as the \
                 database is not disaster recovery)"
                    .into(),
            ),
            hint: Some(
                "Add a [backup.offsite] section (see docs) and run `autumn db backup --upload` \
                 to keep a verified copy off the server.",
            ),
        };
    }
    let Some(bucket) = data.bucket.as_deref().filter(|b| !b.trim().is_empty()) else {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Fail,
            detail: Some(
                "[backup.offsite] is configured but backup.offsite.s3.bucket is unset".into(),
            ),
            hint: Some("Set backup.offsite.s3.bucket to the offsite bucket name."),
        };
    };
    if data.shared_bucket_without_optin {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Fail,
            detail: Some(format!(
                "offsite bucket {bucket:?} is the same as the app [storage.s3] bucket at the \
                 same endpoint, without opt-in"
            )),
            hint: Some(
                "Point the offsite backup at a distinct bucket, or set \
                 backup.offsite.allow_shared_bucket = true to acknowledge the shared bucket.",
            ),
        };
    }
    // Credential indirection: the env-var NAMES must be configured AND present.
    let mut missing: Vec<&str> = Vec::new();
    if data
        .access_key_env
        .as_deref()
        .unwrap_or("")
        .trim()
        .is_empty()
    {
        missing.push("backup.offsite.s3.access_key_id_env (name unset)");
    } else if !data.access_key_env_set {
        missing.push("access key env var is not set in the environment");
    }
    if data
        .secret_key_env
        .as_deref()
        .unwrap_or("")
        .trim()
        .is_empty()
    {
        missing.push("backup.offsite.s3.secret_access_key_env (name unset)");
    } else if !data.secret_key_env_set {
        missing.push("secret key env var is not set in the environment");
    }
    if !missing.is_empty() {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: Some(format!(
                "offsite bucket {bucket:?} configured, but credentials are not ready: {}",
                missing.join("; ")
            )),
            hint: Some(
                "Set backup.offsite.s3.access_key_id_env / secret_access_key_env to env var \
                 names, and export those variables with the S3 access key / secret.",
            ),
        };
    }
    CheckResult {
        name: NAME,
        status: CheckStatus::Pass,
        detail: Some(format!(
            "offsite backups configured (bucket {bucket:?}, credentials via env-var indirection)"
        )),
        hint: None,
    }
}

/// Resolve [`OffsiteBackupData`] from the loaded config (profile + env layered).
/// Best-effort: any config load error yields "not configured".
pub(super) fn resolve_offsite_backup_data() -> OffsiteBackupData {
    let Ok(cfg) = autumn_web::config::AutumnConfig::load() else {
        return OffsiteBackupData::default();
    };
    let Some(offsite) = cfg.backup.offsite else {
        return OffsiteBackupData::default();
    };
    // Check credentials through the same profile-aware `.env` overlay `resolve_credentials`
    // uses at runtime, so a credential set only in `.env.<profile>` counts as ready (#1619).
    // A malformed `.env` falls back to the plain OS env.
    let profile = cfg.profile.clone().unwrap_or_else(|| "dev".to_owned());
    let denv: Box<dyn autumn_web::config::Env> =
        match autumn_web::dotenv::os_env_with_dotenv_for_profile(&profile) {
            Ok(e) => Box::new(e),
            Err(_) => Box::new(autumn_web::config::OsEnv),
        };
    let bucket = offsite.s3.bucket.clone();
    // Match the runtime's shared-bucket guard so doctor and the CLI agree: the app
    // `[storage.s3]` bucket counts only when the backend is S3, and `destinations_conflict`
    // (via `canonical_authority`) treats a `None` endpoint and explicit `*.amazonaws.com` as equal.
    let storage_is_s3 = cfg.storage.backend == autumn_web::storage::StorageBackend::S3;
    let shares_app_bucket = offsite_shares_active_app_bucket(
        storage_is_s3,
        bucket.as_deref(),
        offsite.s3.endpoint.as_deref(),
        cfg.storage.s3.bucket.as_deref(),
        cfg.storage.s3.endpoint.as_deref(),
    );
    OffsiteBackupData {
        configured: true,
        bucket,
        access_key_env: offsite.s3.access_key_id_env.clone(),
        secret_key_env: offsite.s3.secret_access_key_env.clone(),
        access_key_env_set: cred_env_present(
            denv.as_ref(),
            offsite.s3.access_key_id_env.as_deref(),
        ),
        secret_key_env_set: cred_env_present(
            denv.as_ref(),
            offsite.s3.secret_access_key_env.as_deref(),
        ),
        shared_bucket_without_optin: shares_app_bucket && !offsite.allow_shared_bucket,
    }
}

/// Whether the offsite destination shares the app's ACTIVE S3 storage bucket,
/// evaluated with EXACTLY the runtime CLI guard
/// (`crate::db::backup::destinations_conflict`, including its `canonical_authority`
/// endpoint canonicalization) so `doctor` can never pass a config the CLI refuses,
/// nor flag one the CLI allows (issue #1619 P2 #19). The app bucket counts only
/// when `storage_is_s3` (P2 #16/#17) — a stale `[storage.s3]` bucket on a
/// local/disabled backend is inert. Pure for credential-safe unit testing.
pub(super) fn offsite_shares_active_app_bucket(
    storage_is_s3: bool,
    offsite_bucket: Option<&str>,
    offsite_endpoint: Option<&str>,
    app_bucket: Option<&str>,
    app_endpoint: Option<&str>,
) -> bool {
    fn trimmed(b: Option<&str>) -> Option<&str> {
        b.map(str::trim).filter(|s| !s.is_empty())
    }
    if !storage_is_s3 {
        return false;
    }
    let Some(offsite_bucket) = trimmed(offsite_bucket) else {
        return false;
    };
    crate::db::backup::destinations_conflict(
        offsite_bucket,
        offsite_endpoint,
        trimmed(app_bucket),
        app_endpoint,
    )
}

/// Whether the environment variable NAMED by `name` is present and non-empty in
/// `env`. Uses the passed `Env` (the profile-aware dotenv overlay) rather than
/// bare `std::env`, so doctor's offsite-credential readiness matches runtime
/// resolution (which also reads `.env`/`.env.<profile>`), issue #1619 P2 #10.
/// Presence only — never returns or logs the value.
pub(super) fn cred_env_present(env: &dyn autumn_web::config::Env, name: Option<&str>) -> bool {
    name.map(str::trim)
        .filter(|v| !v.is_empty())
        .is_some_and(|v| env.var(v).is_ok_and(|val| !val.is_empty()))
}

/// Resolve `.env` filesystem state for [`check_dotenv_impl`].
///
/// Returns `(has_env_example, has_env, uncovered_secret_files)`, where the last
/// element lists every always-secret dotenv file present in the project root
/// (`.env`, `.env.local`, and any `.env.<profile>.local`) that the project's
/// `.gitignore` does NOT cover. Committable `.env.<profile>` (non-local) files
/// are intentionally excluded from the secret set — they follow the Vite/Next
/// convention of being safe to commit — so doctor never flags them.
pub(super) fn resolve_dotenv_state() -> (bool, bool, Vec<String>) {
    let has_env_example = std::path::Path::new(".env.example").exists();
    let has_env = std::path::Path::new(".env").exists();
    let gitignore = std::fs::read_to_string(".gitignore").unwrap_or_default();
    let uncovered = present_secret_dotenv_files(std::path::Path::new("."))
        .into_iter()
        .filter(|name| !gitignore_covers(&gitignore, name))
        .collect();
    (has_env_example, has_env, uncovered)
}

/// Enumerate the always-secret dotenv files present in `dir`: the root `.env`,
/// `.env.local`, and any `.env.<profile>.local`. Returned sorted for stable
/// output. Committable `.env.<profile>` (non-local) files are excluded — see
/// [`is_secret_dotenv_filename`].
pub(super) fn present_secret_dotenv_files(dir: &std::path::Path) -> Vec<String> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.filter_map(Result::ok) {
            if !entry.path().is_file() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str()
                && is_secret_dotenv_filename(name)
            {
                files.push(name.to_owned());
            }
        }
    }
    files.sort();
    files
}

/// Whether `name` is an always-secret dotenv file the loader can auto-load:
/// `.env`, `.env.local`, or a `.env.<profile>.local` variant.
///
/// A non-local `.env.<profile>` (e.g. `.env.dev`) is committable by convention
/// and returns `false`, as does the `.env.example` template.
pub(super) fn is_secret_dotenv_filename(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(".env") else {
        return false;
    };
    match rest {
        "" | ".local" => true,
        // `.env.<profile>.local`: `rest` is `.<profile>.local`, so require a `local` last segment
        // and at least two dots, which excludes a committable `.env.<profile>`.
        _ => {
            rest.starts_with('.')
                && rest.rsplit('.').next() == Some("local")
                && rest.matches('.').count() >= 2
        }
    }
}

/// Whether a `.gitignore` body ignores a project-root file named `filename`.
///
/// Git-ignore semantics, restricted to the cases needed for root-level dotenv
/// files: comment (`#…`) and blank lines are skipped; every other line is a
/// pattern matched against the file's basename, where `*` matches any run of
/// non-`/` characters (including empty). A leading `!` marks a negation that
/// **re-includes** a previously excluded file. An optional leading `**/` (match
/// in any directory) then an optional leading `/` (anchor to the repository
/// root) are accepted and stripped before matching. A pattern that still
/// contains a `/` after stripping those prefixes — or ends in `/`
/// (directory-only) — is a path/dir pattern that cannot match a bare root-level
/// file and is skipped.
///
/// Per gitignore precedence, the **last** matching pattern decides: patterns
/// are evaluated top-to-bottom while tracking a running ignored state, so
/// `.env*` followed by `!.env` correctly reports `.env` as NOT covered, and
/// `!.env` followed by `.env` reports it as covered.
pub(super) fn gitignore_covers(contents: &str, filename: &str) -> bool {
    let mut ignored = false;
    for line in contents.lines() {
        let entry = line.trim();
        if entry.is_empty() || entry.starts_with('#') {
            continue;
        }
        let (negation, body) = entry
            .strip_prefix('!')
            .map_or((false, entry), |rest| (true, rest));
        let pattern = body.strip_prefix("**/").unwrap_or(body);
        let pattern = pattern.strip_prefix('/').unwrap_or(pattern);
        if pattern.ends_with('/') || pattern.contains('/') {
            continue;
        }
        if glob_matches_basename(pattern, filename) {
            ignored = !negation;
        }
    }
    ignored
}

/// Match a basename glob against `text`, anchored at both ends. The only special
/// character is `*`, which matches any run of characters (including empty).
pub(super) fn glob_matches_basename(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    // Iterative wildcard match with backtracking on the most recent `*`.
    let (mut pi, mut ti) = (0_usize, 0_usize);
    let mut star: Option<usize> = None;
    let mut star_ti = 0_usize;
    while ti < t.len() {
        if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Check that project-root `.env` handling is set up safely.
///
/// - Any always-secret dotenv file (`.env`, `.env.local`, `.env.<profile>.local`)
///   present but NOT gitignore-covered → Warn, naming the offending file(s).
///   This security finding takes priority: it is surfaced even when
///   `.env.example` exists without a root `.env` (so the copy-the-template hint
///   can never hide an ungitignored, committable secret file).
/// - `.env.example` present but no `.env` → Warn (developer likely needs to
///   copy the template).
/// - otherwise → Pass.
///
/// Warn-only by design (never Fail), consistent with the skill doc.
pub fn check_dotenv_impl(
    has_env_example: bool,
    has_env: bool,
    uncovered_secret_files: &[String],
) -> CheckResult {
    // Check unignored secret files first so the copy-the-template hint never hides them.
    // When both apply, lead with the secret and still mention the template.
    if !uncovered_secret_files.is_empty() {
        let mut detail = format!(
            "{} present but not gitignored — you risk committing secrets",
            uncovered_secret_files.join(", ")
        );
        if has_env_example && !has_env {
            detail.push_str("; also copy `.env.example` to `.env` to get started");
        }
        return CheckResult {
            name: "dotenv",
            status: CheckStatus::Warn,
            detail: Some(detail),
            hint: Some(
                "Add your local .env files to .gitignore (e.g. `.env`, `.env.local`, `.env.*.local`)",
            ),
        };
    }
    if has_env_example && !has_env {
        return CheckResult {
            name: "dotenv",
            status: CheckStatus::Warn,
            detail: Some("`.env.example` is present but no `.env` exists".into()),
            hint: Some("Copy `.env.example` to `.env` and fill in local values"),
        };
    }
    CheckResult {
        name: "dotenv",
        status: CheckStatus::Pass,
        detail: Some(if has_env {
            "`.env` handling looks correct".into()
        } else {
            ".env not configured".into()
        }),
        hint: None,
    }
}

pub fn check_maintenance_mode() -> CheckResult {
    use autumn_web::maintenance::{MAINTENANCE_FLAG_FILE, MaintenanceState};
    let path = std::path::Path::new(MAINTENANCE_FLAG_FILE);
    match MaintenanceState::load_from_file(path) {
        Ok(Some(config)) => {
            let detail = config.message.as_ref().map_or_else(
                || "maintenance mode is ON".to_owned(),
                |msg| format!("maintenance mode is ON — \"{msg}\""),
            );
            CheckResult {
                name: "maintenance_mode",
                status: CheckStatus::Warn,
                detail: Some(detail),
                hint: Some("Run `autumn maintenance off` to re-enable normal traffic"),
            }
        }
        Ok(None) | Err(_) => CheckResult {
            name: "maintenance_mode",
            status: CheckStatus::Pass,
            detail: Some("maintenance mode is off".into()),
            hint: None,
        },
    }
}
