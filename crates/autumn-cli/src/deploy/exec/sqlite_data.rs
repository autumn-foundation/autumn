//! `SQLite` data-file placement ops.

use super::super::ResolvedDeployConfig;
use std::fmt::Write as _;

use super::ops::RemoteCommand;
use super::slots::{SLOT_BLUE, SLOT_GREEN, slot_unit_name, unit_service_word};
use super::ssh::shell_quote;

/// The op that makes a `SQLite` data file survive a deploy (issue #1909), or
/// `None` when there is nothing to keep (a Postgres app, or an absolute path
/// the deploy does not relocate).
///
/// A slot unit's `WorkingDirectory` is the release dir, so a relative
/// `sqlite://app.db` resolves inside a directory that is replaced on every
/// deploy and deleted by retention. So the real file lives under `shared/data`,
/// and the release is linked at the path the app resolves. `SQLite` follows the
/// symlink when it names the `-wal`/`-shm`/`-journal` sidecars, so they land
/// beside the shared file too.
///
/// It runs immediately after `prepare-dirs`, and so BEFORE the migrate one-shot.
/// A migration that ran first would apply to a file in the release dir that the
/// app never opens.
///
/// # The states, decided together
///
/// Guards added one at a time did not converge here (#2589 items 8, 10, 17):
/// each new guard needed an exemption, and each exemption was a state nobody had
/// enumerated. So the two questions are asked ONCE, in this order, over the whole
/// state space rather than per-case:
///
/// **1. Who owns the file at `current/<db>`?** Only two answers let a deploy
/// proceed — nothing is there, or what is there is a symlink this deploy wrote,
/// pointing at the shared file. Anything else is a database the deploy did not
/// put there, and linking past it would serve an empty one and orphan theirs:
///
/// | `current/<db>` | |
/// | --- | --- |
/// | absent | proceed |
/// | symlink → the shared file | proceed — already adopted |
/// | symlink → anywhere else | refuse: operator-managed database |
/// | a real file | refuse: live pre-#1909 database |
///
/// This is deliberately NOT gated on the shared file being absent. That gate
/// made the two refusals unreachable whenever the shared file happened to exist,
/// so a legacy `current/<db>` pointing at a different database was linked past in
/// silence and the app served the shared one after cutover (#2589 item 8).
///
/// **2. Should the shared file be there?** A missing shared file is either a
/// first deploy or a mounted volume that is gone, and `current` cannot tell them
/// apart — on both, the link exists and dangles. The distinguishing signal is
/// [`ResolvedDeployConfig::sqlite_data_marker_file`], written once the database
/// is known to exist and kept in `shared/`, outside any `shared/data` mount:
///
/// | shared file | marker | |
/// | --- | --- | --- |
/// | present | either | proceed, and record the marker |
/// | absent | absent | proceed — never created, a genuine first deploy |
/// | absent | present | refuse: it existed once and is gone |
///
/// Without that distinction the deploy recreated the directory under the absent
/// mount, the migration opened the dangling link under `SQLite`'s
/// create-on-missing mode, and a fresh empty database was served while the real
/// one was orphaned (#2589 item 17).
///
/// # Then
///
/// **Set aside a stale real file.** A rollback target from before the migration
/// still holds its own database at the release path. It is moved beside the
/// shared file as `<file>.superseded`, under `shared/`, where retention never
/// reaches it. An existing one is refused rather than overwritten, so the op can
/// never destroy a database.
///
/// **Link this release.**
///
/// Every interpolated path is shell-quoted, and every step gates the next.
#[must_use]
pub fn sqlite_data_link_op(cfg: &ResolvedDeployConfig, release_dir: &str) -> Option<RemoteCommand> {
    let relative = cfg.relative_sqlite_data_file()?;
    let shared = cfg.shared_sqlite_data_file()?;
    let marker = cfg.sqlite_data_marker_file();
    let superseded = format!("{shared}.superseded");
    let shared_parent = parent_dir(&shared);
    let in_release = format!("{release_dir}/{relative}");
    let release_parent = parent_dir(&in_release);
    let current = format!("{}/{relative}", cfg.current_symlink());
    let service = &cfg.service_name;

    // Build diagnostics from raw paths and shell-quote each once as a whole word. Single quotes are
    // literal inside a double-quoted `echo`, so an already-quoted path there would still expand and
    // a database path containing `$(…)` would run a command on the deploy host.
    let refusal = format!(
        "autumn deploy: {current} is a live SQLite database. The data file must live at \
         {shared} to survive a deploy, and moving it while the app runs is not safe, so \
         this deploy stopped."
    );
    let recovery = adoption_recovery(service, &current, &shared, MoveSource::TheLinkPathItself);
    // A `current` that is a SYMLINK is refused too, and needs its own message:
    // it points at a database the operator manages elsewhere, and `mv` on the
    // link would move the link, not that database.
    let linked_refusal = format!(
        "autumn deploy: {current} is a symlink to a SQLite database that is not \
         {shared}. The data file must live there to survive a deploy, so this deploy \
         stopped rather than link past it and serve a different database."
    );
    let linked_recovery = adoption_recovery(service, &current, &shared, MoveSource::WhatItPointsAt);
    // The marker says the database existed; the file says it does not. Never
    // "probably a first deploy" — creating a fresh one here is the loss.
    let missing_refusal = format!(
        "autumn deploy: the SQLite database {shared} is missing, but {marker} records that \
         it existed. The volume holding {shared_parent} is most likely not mounted, and \
         continuing would create a fresh empty database and orphan the real one, so this \
         deploy stopped."
    );
    let missing_recovery = format!(
        "Mount the volume holding {shared} and deploy again. If the database was \
         deliberately removed and a new one should be created, remove {marker} first."
    );
    let occupied =
        format!("autumn deploy: refusing to move {in_release} aside: {superseded} already exists");

    Some(RemoteCommand::new(
        "link-data",
        // Question 1 is the `current/<db>` ownership block, question 2 the shared-file/marker
        // block. Question 2 comes before the `mkdir`, which would create a directory over an absent
        // mount and hide the state it refuses on.
        format!(
            "if {{ [ -e {current_q} ] || [ -L {current_q} ]; }} && \
             ! {{ [ -L {current_q} ] && [ \"$(readlink {current_q})\" = {shared_q} ]; }}; then \
             if [ -L {current_q} ]; then \
             echo {linked_refusal_q} >&2; echo {linked_recovery_q} >&2; \
             else echo {refusal_q} >&2; echo {recovery_q} >&2; fi; exit 1; \
             fi && \
             if [ -e {shared_q} ]; then : > {marker_q} || exit 1; \
             elif [ -e {marker_q} ]; then \
             echo {missing_refusal_q} >&2; echo {missing_recovery_q} >&2; exit 1; fi && \
             mkdir -p {shared_parent_q} {release_parent_q} && \
             if [ -e {in_release_q} ] && [ ! -L {in_release_q} ]; then \
             if [ -e {superseded_q} ]; then echo {occupied_q} >&2; exit 1; fi; \
             for s in -wal -shm -journal; do \
             if [ -e {in_release_q}$s ]; then \
             mv -f {in_release_q}$s {superseded_q}$s || exit 1; fi; \
             done; \
             mv -f {in_release_q} {superseded_q} || exit 1; \
             fi && \
             rm -f {in_release_q} && ln -s {shared_q} {in_release_q}",
            shared_parent_q = shell_quote(&shared_parent),
            release_parent_q = shell_quote(&release_parent),
            shared_q = shell_quote(&shared),
            marker_q = shell_quote(&marker),
            superseded_q = shell_quote(&superseded),
            current_q = shell_quote(&current),
            in_release_q = shell_quote(&in_release),
            refusal_q = shell_quote(&refusal),
            recovery_q = shell_quote(&recovery),
            linked_refusal_q = shell_quote(&linked_refusal),
            linked_recovery_q = shell_quote(&linked_recovery),
            missing_refusal_q = shell_quote(&missing_refusal),
            missing_recovery_q = shell_quote(&missing_recovery),
            occupied_q = shell_quote(&occupied),
        ),
    ))
}

/// Which file the printed adoption recovery moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MoveSource {
    /// `current/<db>` is a real database: move it.
    TheLinkPathItself,
    /// `current/<db>` is a symlink: move what it resolves to, then drop the link.
    /// `mv` on the link would move the link, not the database.
    WhatItPointsAt,
}

/// The one-time manual adoption an operator pastes and runs, for both refusals.
///
/// # Why sidecars move first, one gated step each
///
/// `shared/data/<file>` existing is what makes the NEXT deploy skip the adoption
/// refusal. So the database must be the LAST thing to move: if a sidecar move
/// fails, the database is still at its old path, the refusal fires again, and a
/// retry resumes. Moving the database first and then looping over the sidecars
/// strands the `-wal` — the next deploy proceeds and the app starts without every
/// frame it held (#2589 item 10).
///
/// Each sidecar is therefore its own `&&`-gated step rather than a `for` loop: a
/// loop's status is its LAST iteration's, so a failure in the first is invisible
/// to whatever follows — which is exactly how that invariant was lost.
///
/// `&&` throughout, and never `exit`: this is pasted into an interactive shell,
/// where `exit` would close the operator's session. A failed `systemctl stop`
/// (stop timeout, no permission, a process that will not die) must stop the
/// chain, because relocating a LIVE database is the split-WAL loss the refusal
/// exists to prevent.
///
/// Sidecars are named, never globbed: `{file}*` also matches an unrelated
/// `{file}.backup` and would move it, possibly over a file of that name already
/// in the shared dir.
///
/// Each file moves to its EXACT shared name, not merely into the shared
/// directory: the link target may carry a different basename, and landing the
/// database next to the name the deploy expects rather than at it leaves the next
/// deploy creating an empty one.
pub(super) fn adoption_recovery(
    service: &str,
    current: &str,
    shared: &str,
    source: MoveSource,
) -> String {
    let blue_q = unit_service_word(&slot_unit_name(service, SLOT_BLUE));
    let green_q = unit_service_word(&slot_unit_name(service, SLOT_GREEN));
    let current_q = shell_quote(current);
    let shared_q = shell_quote(shared);
    // The database to move, as one shell word. For a symlink it is resolved
    // first, into `$src`, because `mv` on a link moves the link.
    let (resolve, src) = match source {
        MoveSource::TheLinkPathItself => (String::new(), current_q.clone()),
        MoveSource::WhatItPointsAt => (
            format!("src=$(readlink -f {current_q}) && "),
            "\"$src\"".to_owned(),
        ),
    };
    let mut sidecars = String::new();
    for suffix in ["-wal", "-shm", "-journal"] {
        // `[ ! -e X ] || mv X Y` — absent is success, present must move
        // successfully, and either way the result gates the next step.
        write!(
            sidecars,
            "{{ [ ! -e {src}{suffix} ] || mv {src}{suffix} {shared_q}{suffix}; }} && "
        )
        .expect("writing to a String cannot fail");
    }
    // The link itself is removed last of all, after the database has landed: a
    // failure before that leaves the refusal firing on an unchanged layout.
    let cleanup = match source {
        MoveSource::TheLinkPathItself => String::new(),
        MoveSource::WhatItPointsAt => format!(" && rm -f {current_q}"),
    };
    format!(
        "Run this on the host once, then deploy again: systemctl stop {blue_q} {green_q} && \
         {resolve}{sidecars}mv {src} {shared_q}{cleanup}"
    )
}

/// Record that the shared `SQLite` database now exists (issue #1909, #2589 item
/// 17), or `None` when the app has no `SQLite` data file.
///
/// This runs AFTER the migrate one-shot, which is what creates the database on a
/// first deploy. Without it the marker was only ever written by a LATER deploy
/// observing the file, leaving a one-deploy window: a first deploy creates the
/// database, the `shared/data` volume then becomes unavailable, and the next
/// deploy sees both the file and the marker absent, reads that as a genuine
/// first deploy, and creates a fresh database beneath the missing mount while
/// the real one is orphaned.
///
/// Guarded on the file existing, so a run whose migration was skipped (or which
/// legitimately has no database yet) records nothing rather than arming a
/// refusal against a database that was never created.
///
/// A relative database is in `shared/data` by construction, so its path is
/// checked as written, as `link-data` does. For an absolute one the HOST
/// decides, with the resolver `check-data-dir` uses (#2589 item 19). A lexical
/// check disagreed with the host under a symlinked `app_dir`, so no marker was
/// recorded.
#[must_use]
pub fn sqlite_data_adopted_op(cfg: &ResolvedDeployConfig) -> Option<RemoteCommand> {
    let marker_q = shell_quote(&cfg.sqlite_data_marker_file());
    if let Some(shared) = cfg.shared_sqlite_data_file() {
        return Some(RemoteCommand::new(
            "record-data-adopted",
            format!(
                "if [ -e {shared_q} ]; then : > {marker_q} || exit 1; fi",
                shared_q = shell_quote(&shared),
            ),
        ));
    }
    let db = cfg.persistent_sqlite_data_file()?;
    Some(RemoteCommand::new(
        "record-data-adopted",
        format!(
            "{resolve} \
             if [ \"$place\" = managed ] && [ -e \"$db\" ]; then \
             : > {marker_q} || exit 1; fi",
            resolve = host_data_paths_shell(cfg, db),
        ),
    ))
}

/// Shell that resolves the app dir, `shared/data` and the database on the host,
/// and sets `$place` for the database parent (#2589 item 19):
///
/// - `managed`: in `shared/data` under the resolved app dir, or in the
///   resolved `shared/data` (a mounted volume can be a symlink).
/// - `app`: anywhere else in the app dir. Pruning can delete it.
/// - `other`: outside the app dir. The operator owns it.
///
/// `app` is tested BEFORE the resolved `shared/data`. So a `shared/data` link
/// into `releases/`, or to an ancestor of the app dir, cannot admit a database
/// that pruning deletes.
///
/// One resolver for every op that asks "is this in `shared/data`?", so the
/// ops cannot disagree.
///
/// It resolves the longest prefix that exists, then adds the missing tail.
/// `readlink -f` alone fails when more than the last component is missing,
/// which is a fresh host with no `shared/data` yet. `readlink -m` does that, but
/// it is not portable. Only a FINAL-component symlink stops the walk, so a
/// dangling database link resolves to its target, and a dangling `shared/data`
/// link (an absent mount) keeps its spelling. Without `readlink -f` the path
/// stays as written.
pub(super) fn host_data_paths_shell(cfg: &ResolvedDeployConfig, db: &str) -> String {
    format!(
        "autumn_resolve() {{ p=$1; s=; \
         while [ ! -e \"$p\" ] && {{ [ \"$p\" != \"$1\" ] || [ ! -L \"$p\" ]; }}; do \
         case \"$p\" in /|.) break ;; esac; \
         s=/$(basename \"$p\")$s; p=$(dirname \"$p\"); done; \
         r=$(readlink -f \"$p\" 2>/dev/null) || r=$p; \
         if [ -z \"$s\" ]; then printf '%s' \"$r\"; else printf '%s%s' \"${{r%/}}\" \"$s\"; fi; }}; \
         app=$(autumn_resolve {app_dir_q}); pre=${{app%/}}; \
         data=$(autumn_resolve {data_q}); db=$(autumn_resolve {db_q}); \
         dir=$(dirname \"$db\"); \
         case \"$dir\" in \"$pre/shared/data\"|\"$pre/shared/data/\"*) place=managed ;; \
         \"$app\"|\"$pre/\"*) place=app ;; \
         \"$data\"|\"$data/\"*) place=managed ;; *) place=other ;; esac;",
        app_dir_q = shell_quote(&cfg.app_dir),
        data_q = shell_quote(&cfg.shared_data_dir()),
        db_q = shell_quote(db),
    )
}

/// Verify on the HOST that an operator-managed absolute `SQLite` database is not
/// inside the releases directory (issue #1909, #2589 item 13), or `None` when
/// there is none to check.
///
/// `classify_sqlite_data_file` answers this locally and lexically, which is the
/// only thing it CAN do — the path names a file on the deploy target and this
/// process cannot stat it. That leaves one hole: a symlinked `app_dir`
/// (`/srv/autumn/app -> /mnt/apps/app`) whose database URL uses the RESOLVED
/// spelling. The text compare calls the file external and grades it durable,
/// while the prune walks `/srv/autumn/app/releases` to the same inodes and
/// deletes it.
///
/// No local computation can close that — so this asks the host, which can
/// `readlink -f` both sides. It runs beside `link-data`, before anything is
/// uploaded or pruned, so a refusal costs nothing.
///
/// Both paths are resolved by [`host_data_paths_shell`]. A missing tail is kept
/// as written, so an absent database grades the same as a present one.
///
/// It also CREATES the parent when the database sits in `shared/data`. That is
/// the placement the guide recommends (`sqlite:///srv/autumn/myapp/shared/data/app.db`),
/// and nothing else makes the directory for it: `prepare-dirs` creates `shared/`
/// but not `shared/data/`, and the op that does — `sqlite_data_link_op` — is
/// emitted only for a RELATIVE path. On a fresh host the migration then failed,
/// because `SQLite` will not create a database whose parent directory is absent.
///
/// Only inside `shared/data`, never for a path outside the app dir: `/var/lib/…`
/// is the operator's own directory, and silently creating it would be the deploy
/// reaching past its own namespace.
#[must_use]
pub fn sqlite_data_dir_guard_op(cfg: &ResolvedDeployConfig) -> Option<RemoteCommand> {
    let path = cfg.persistent_sqlite_data_file()?;
    let app_dir = &cfg.app_dir;
    let marker = cfg.sqlite_data_marker_file();
    // The same refusal `link-data` gives: the marker says the database existed, so a missing file
    // is a fault, not a first deploy. Otherwise the `mkdir` below would recreate the directory over
    // an absent mount and the migration would create a fresh, empty database there.
    let missing_refusal = format!(
        "autumn deploy: the SQLite database {path} is missing, but {marker} records that \
         it existed. The volume holding it is most likely not mounted, and continuing \
         would create a fresh empty database and orphan the real one, so this deploy \
         stopped."
    );
    let missing_recovery = format!(
        "Mount the volume holding {path} and deploy again. If the database was \
         deliberately removed and a new one should be created, remove {marker} first."
    );
    let refusal = format!(
        "autumn deploy: the SQLite database {path} resolves to a path inside the deploy's \
         own app directory ({app_dir}), where only {} is yours: `releases/` is replaced on \
         every deploy and deleted by release retention, and the rest of `shared/` holds \
         deploy state files that would overwrite it. Only the host can see this, because \
         `{app_dir}` resolves elsewhere there. Move the database there, or outside \
         {app_dir} altogether.",
        cfg.shared_data_dir()
    );
    Some(RemoteCommand::new(
        // Named for the check, but it also CREATES the directory when the
        // database sits in the deploy's own `shared/data` — see below.
        "check-data-dir",
        // The rule `classify_sqlite_data_file` applies lexically (inside the app dir, outside
        // `shared/`), re-checked where both sides resolve.
        //
        // The database path itself is resolved, not just its parent: it can be a symlink into
        // `releases/`, which a parent-only check would approve while pruning deletes the target.
        // A missing tail is kept as written, so a not-yet-created database grades like a present
        // one. See `host_data_paths_shell`.
        format!(
            "{resolve} \
             case \"$place\" in \
             managed) \
             if [ -e \"$db\" ]; then : > {marker_q} || exit 1; \
             elif [ -e {marker_q} ]; then \
             echo {missing_refusal_q} >&2; echo {missing_recovery_q} >&2; exit 1; fi; \
             mkdir -p \"$dir\" || exit 1 ;; \
             app) echo {refusal_q} >&2; exit 1 ;; \
             esac",
            resolve = host_data_paths_shell(cfg, path),
            marker_q = shell_quote(&marker),
            refusal_q = shell_quote(&refusal),
            missing_refusal_q = shell_quote(&missing_refusal),
            missing_recovery_q = shell_quote(&missing_recovery),
        ),
    ))
}

/// The parent directory of a remote path, or `.` when it has none.
pub(super) fn parent_dir(path: &str) -> String {
    path.rsplit_once('/')
        .map_or_else(|| ".".to_owned(), |(head, _)| head.to_owned())
}

/// Prune shell: keep the newest `keep` release dirs, delete the rest — but NEVER
/// delete the two releases rollback depends on, regardless of their mtime.
///
/// A pure mtime prune (`ls -1dt` newest-first, drop the newest `keep`, `rm -rf`
/// the rest) is unsafe once a rollback is in the history: after
/// `A→B→rollback-to-A→deploy-C` the `current` symlink and the
/// `shared/previous-release` marker point at an OLDER release (`A`) while newer
/// abandoned dirs (`B`) exist, so a naive prune would delete `A` and leave
/// `current` / the rollback target dangling — the next `deploy rollback` could
/// not start it.
///
/// So this resolves the two PROTECTED release basenames first and excludes them
/// from the candidate set before applying the count bound:
///   - `cur` = basename of what `current` resolves to (`readlink -f`), and
///   - `prev` = basename of the dir field (first tab-separated field) of the
///     previous-release marker, when that file exists.
///
/// The remaining (non-protected) dirs are listed newest-first and everything past
/// the newest `keep` of THEM is removed. The protected dirs always survive, even
/// when they are the oldest by mtime; `keep` bounds only the non-protected count.
///
/// `keep` is still clamped to at least 1 so at least one non-protected release is
/// retained. Empty `cur`/`prev` (missing symlink or marker) make their
/// `grep -vxF ""` a no-op that excludes nothing. POSIX-sh safe; interpolated
/// paths are shell-quoted.
#[must_use]
pub(super) fn prune_releases_shell(
    releases_dir: &str,
    current: &str,
    previous_marker: &str,
    keep: u32,
) -> String {
    let keep = keep.max(1);
    format!(
        "cd {dir} && \
         cur=$(basename \"$(readlink -f {current} 2>/dev/null)\" 2>/dev/null); \
         prev=; \
         if [ -f {marker} ]; then prev=$(basename \"$(cut -f1 {marker} 2>/dev/null)\" 2>/dev/null); fi; \
         ls -1dt */ 2>/dev/null | sed 's:/$::' | grep -vxF \"$cur\" | grep -vxF \"$prev\" \
         | tail -n +{tail} | xargs -r rm -rf",
        dir = shell_quote(releases_dir),
        current = shell_quote(current),
        marker = shell_quote(previous_marker),
        tail = keep + 1,
    )
}
