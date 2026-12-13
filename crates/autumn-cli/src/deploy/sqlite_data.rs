//! `SQLite` data file checks.

use super::plan::ROLE_ENV_FILE;
use super::resolved::ResolvedDeployConfig;
use super::resolved_fleet::PreflightCheck;

/// How a `SQLite` app's configured data file relates to the deploy layout
/// (issue #1909).
///
/// See [`classify_sqlite_data_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqliteDataFile {
    /// Not a `SQLite` app — nothing to persist.
    NotSqlite,
    /// A relative path, which resolves inside the release dir. The deploy keeps
    /// the real file under `shared/data` and links each release at this path.
    Relative(String),
    /// An absolute path the deploy does not manage — outside the app dir, or in
    /// its persistent `shared/`. Already release-independent, so the deploy
    /// leaves it exactly where the operator put it.
    Persistent(String),
    /// A configuration a deploy cannot make durable. Carries the operator-facing
    /// reason.
    Refused(String),
}

/// Classify the writable database URL a deploy would ship (issue #1909).
///
/// Each refusal names a configuration whose data cannot survive a deploy.
/// Preflight catches it before any remote command runs, not after the first
/// cutover.
#[must_use]
pub fn classify_sqlite_data_file(url: Option<&str>, cfg: &ResolvedDeployConfig) -> SqliteDataFile {
    let Some(url) = url.map(str::trim).filter(|u| !u.is_empty()) else {
        return SqliteDataFile::NotSqlite;
    };
    if autumn_web::config::DatabaseBackend::detect(url)
        != Some(autumn_web::config::DatabaseBackend::Sqlite)
    {
        return SqliteDataFile::NotSqlite;
    }
    let Some(path) = autumn_web::replication::database_file(url) else {
        return SqliteDataFile::Refused(
            "the configured SQLite database is IN-MEMORY, so it cannot survive a deploy \
             (or a restart). Point `[database] url` at a file, e.g. \
             sqlite:///srv/autumn/<app>/shared/data/app.db"
                .to_owned(),
        );
    };
    // A deploy addresses paths as text — in a systemd unit, in a shell line — so
    // one it cannot render is one it cannot ship. `file:app%FF.db` decodes to such
    // a name.
    let Some(raw) = path.to_str().map(str::to_owned) else {
        return SqliteDataFile::Refused(format!(
            "the configured SQLite database path ({}) is not valid UTF-8, so a deploy \
             cannot address it. Rename the file.",
            path.display()
        ));
    };
    // Normalize BEFORE any containment check: a lexical prefix compare on
    // `/srv/app/shared/../releases/r1/app.db` would call it durable, while the
    // kernel resolves it into `releases/`, where retention deletes it.
    let text = lexically_normalized(&raw);
    let app_dir = lexically_normalized(&cfg.app_dir);
    // Fail closed on a non-absolute app dir; both branches below depend on it. For an
    // absolute database it decides containment. For a relative one it decides the link
    // target `{app_dir}/shared/data/<file>`, which would otherwise resolve beneath the
    // release dir and leave a dangling link (#2589).
    if !app_dir.starts_with('/') {
        return SqliteDataFile::Refused(format!(
            "the deploy's app directory ({}) is not an absolute path, so where the \
             SQLite database {text} would live cannot be decided. Set `[deploy] \
             app_dir` to an absolute path.",
            cfg.app_dir
        ));
    }
    if text.starts_with('/') {
        // Inside the app dir only `shared/data` is durable: `releases/` is replaced and pruned,
        // `current` points into it, and the rest of `shared/` holds deploy state files
        // (`autumn.env`, `live-slot`, ...) that a deploy would write over the database. A
        // closed namespace, so a new control file needs no update here. A path outside the
        // app dir is the operator's own.
        //
        // `app_dir` is normalized too, so `/srv/autumn/tmp/../myapp` still matches a database
        // in the releases dir it resolves to.
        let shared_data = lexically_normalized(&cfg.shared_data_dir());
        if within(&text, &app_dir) && !within(&text, &shared_data) {
            return SqliteDataFile::Refused(format!(
                "the configured SQLite database {text} lives inside the deploy's own app \
                 directory ({app_dir}), where only {} is yours: `releases/` is replaced on \
                 every deploy and deleted by release retention, `current` is a symlink into \
                 it, and the rest of `shared/` holds deploy state files that would \
                 overwrite the database. Move the file to {}, or outside {app_dir} \
                 altogether.",
                cfg.shared_data_dir(),
                cfg.shared_data_dir()
            ));
        }
        return SqliteDataFile::Persistent(text);
    }
    // A relative path resolves against the slot unit's `WorkingDirectory`, the release dir,
    // so it must stay inside it: an empty path or a leading `..` is refused.
    //
    // This lexical normalization matches SQLite's unix VFS, which normalizes the name
    // before `open(2)`, not the kernel; `link-data` creates only `release/data` because
    // of that. Recheck for a VFS that does not normalize lexically (#2589).
    if text.is_empty() || text == ".." || text.starts_with("../") {
        return SqliteDataFile::Refused(format!(
            "the configured SQLite database path {text:?} does not name a file inside the \
             release directory it is resolved against, so a deploy cannot keep it durable. \
             Use a plain relative name (sqlite://app.db) or an absolute path."
        ));
    }
    // The data link is created before the payloads are uploaded, and `scp` writes through
    // a symlink, so a database at a payload path would be overwritten by the upload
    // (#2589). Refuse it before any remote command runs.
    if let Some(payload) = collides_with_release_payload(&text, cfg) {
        return SqliteDataFile::Refused(format!(
            "the configured SQLite database {text} is also a file this deploy uploads \
             into the release directory ({payload}), which would overwrite the database \
             on the first deploy. Rename the database, or move it under a \
             subdirectory (sqlite://data/app.db)."
        ));
    }
    SqliteDataFile::Relative(text)
}

/// The release payload a relative `SQLite` data file collides with, if any.
///
/// Two sources, deliberately: the names this particular deploy would upload
/// ([`ResolvedDeployConfig::release_payloads`]), plus a filesystem-independent
/// rule for the app binary, the `autumn*.toml` manifest family and the role
/// file. The second is
/// not redundant — the payload list is empty for a bare
/// [`ResolvedDeployConfig::resolve`], and a database named `autumn.toml` must be
/// refused even on a project that has no `autumn.toml` YET, since adding one
/// later would start truncating it.
pub(super) fn collides_with_release_payload(
    text: &str,
    cfg: &ResolvedDeployConfig,
) -> Option<String> {
    // Compare the first path component: `scp` onto an existing directory writes inside it,
    // so with `sqlite://myapp/myapp` (`link-data` creates `myapp/`) the binary upload would
    // land on the database link at `myapp/myapp`.
    let text = text.split('/').next().filter(|c| !c.is_empty())?;
    if text == cfg.app_name {
        return Some(format!("the {} binary", cfg.app_name));
    }
    // `rsplit_once`, not `ends_with(".toml")`: clippy flags the latter, and folding case
    // would be wrong: the uploader writes lowercase and the target is POSIX.
    let is_manifest = text == "autumn.toml"
        || (text.starts_with("autumn-")
            && text.len() > "autumn-.toml".len()
            && text.rsplit_once('.').is_some_and(|(_, ext)| ext == "toml"));
    if is_manifest {
        return Some(format!("the config manifest {text}"));
    }
    // The role file of a group host is written into the release dir too.
    if text == ROLE_ENV_FILE {
        return Some(format!("the role file {ROLE_ENV_FILE}"));
    }
    cfg.release_payloads
        .iter()
        .find(|payload| payload.as_str() == text)
        .map(|payload| format!("the uploaded file {payload}"))
}

/// Collapse `.` and `..` lexically, and normalize separators.
///
/// Deliberately a STRING walk, not `std::path`: the path names a file on the
/// deploy TARGET, which is always a POSIX host, while `std::path` follows the
/// host this CLI runs on. On Windows `Path::new("/var/lib/app.db").is_absolute()`
/// is false, so every containment rule below would grade a Linux absolute path as
/// a relative one — `autumn deploy check` from a Windows workstation would
/// misjudge the target it is about to deploy to.
///
/// Lexical, not `canonicalize`: this process cannot stat the target. That is
/// enough for the containment rules — it closes the `shared/../releases` hole —
/// and a symlink on the host that defeats it would defeat any check made here.
///
/// Collapsing `..` is safe here because `SQLite` collapses it too, in its own
/// VFS, BEFORE calling `open(2)`. The deploy therefore links only the collapsed
/// path — `data/nested/../app.db` creates `data`, not `data/nested` — and the app
/// still opens the file the deploy linked. Raw `open(2)` would NOT: POSIX
/// resolution needs `data/nested` to exist. So this is load-bearing on `SQLite`'s
/// behaviour, not the kernel's. Re-check it before supporting a VFS that does not
/// normalize lexically.
///
/// Total: every path normalizes. An absolute path cannot climb out (POSIX
/// defines `/..` as `/`), and a relative one keeps a leading `..` for the caller
/// to refuse. The old `Option` implied a failure mode that does not exist, and
/// the caller's `unwrap_or_default()` on it graded a database durable.
pub(super) fn lexically_normalized(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut names: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            // An empty segment is a repeated or trailing `/`.
            "" | "." => {}
            ".." => {
                // A leading `..` on a relative path is kept for the caller to refuse. On an
                // absolute path it is dropped: POSIX defines `/..` as `/`.
                if names.last().is_some_and(|name| *name != "..") {
                    names.pop();
                } else if !absolute {
                    names.push("..");
                }
            }
            name => names.push(name),
        }
    }
    let joined = names.join("/");
    if absolute {
        format!("/{joined}")
    } else {
        joined
    }
}

/// Whether `path` is `root` itself or sits under it. Compares whole path
/// components, so `/srv/app/releases-archive` is not "under" `/srv/app/releases`.
pub(super) fn within(path: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/');
    path == root || path.starts_with(&format!("{root}/"))
}

/// Preflight grader for `SQLite` data-file durability (issue #1909).
///
/// Only emitted for a `SQLite` app, so a Postgres deploy's preflight report is
/// unchanged.
#[must_use]
pub fn grade_sqlite_data_persistence(
    url: Option<&str>,
    cfg: &ResolvedDeployConfig,
) -> Option<PreflightCheck> {
    match classify_sqlite_data_file(url, cfg) {
        SqliteDataFile::NotSqlite => None,
        SqliteDataFile::Relative(rel) => Some(PreflightCheck::pass(
            "sqlite_data_file",
            format!(
                "SQLite data file kept in {}/{rel} across releases",
                cfg.shared_data_dir()
            ),
        )),
        SqliteDataFile::Persistent(path) => Some(PreflightCheck::pass(
            "sqlite_data_file",
            format!("SQLite data file {path} is outside the releases directory"),
        )),
        SqliteDataFile::Refused(detail) => Some(PreflightCheck::fail(
            "sqlite_data_file",
            detail,
            "Set `[database] url` to a path a deploy can keep: a plain relative name \
             (sqlite://app.db, kept under the app's shared/data dir) or an absolute path \
             outside the releases directory",
        )),
    }
}
