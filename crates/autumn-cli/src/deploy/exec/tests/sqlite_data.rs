//! `SQLite` data-file persistence.

use super::*;

// ── SQLite data-file persistence (issue #1909) ─────────────────────────

/// A Postgres app emits no data-link op at all, so its op sequence is
/// byte-identical to pre-#1909.
#[test]
fn no_data_link_op_without_a_sqlite_data_file() {
    assert!(sqlite_data_link_op(&resolved(), RELEASE_DIR).is_none());
    let labels: Vec<&str> = sample_ops(Secret::new("X=1\n"))
        .iter()
        .map(DeployOp::label)
        .collect();
    assert!(!labels.contains(&"link-data"), "{labels:?}");
}

/// The link op is what makes the data file outlive the release: the real file
/// sits in `shared/data`, the release dir only holds a symlink at the path the
/// app resolves.
#[test]
fn the_data_link_op_points_the_release_at_the_shared_file() {
    let cfg = resolved_sqlite();
    let op = sqlite_data_link_op(&cfg, RELEASE_DIR).expect("a SQLite app links its data file");
    assert_eq!(op.label, "link-data");
    assert!(
        op.shell.contains(
            "ln -s '/srv/autumn/myapp/shared/data/app.db' \
                    '/srv/autumn/myapp/releases/20260714T120000Z/app.db'"
        ),
        "the release path must be a link to the shared file: {}",
        op.shell
    );
    // The shared dir must exist before the link, and a stale entry at the release path
    // must be cleared or `ln` would link inside a directory.
    assert!(
        op.shell
            .contains("mkdir -p '/srv/autumn/myapp/shared/data'"),
        "{}",
        op.shell
    );
    assert!(
        op.shell
            .contains("rm -f '/srv/autumn/myapp/releases/20260714T120000Z/app.db'"),
        "{}",
        op.shell
    );
}

/// An app deployed before this contract holds a real file in the release that
/// is still serving. Moving it while that app runs is not safe — `SQLite`
/// derives the `-wal` name from the path it resolved, and there is no atomic
/// move — so the deploy stops and names the one-time manual step.
#[test]
fn the_data_link_op_refuses_to_relocate_a_live_database() {
    let op = sqlite_data_link_op(&resolved_sqlite(), RELEASE_DIR).expect("linked");
    // The refusal fires whenever `current` holds a database this deploy did not put
    // there; `-L` only picks the message. The shared file must not gate it: under
    // `[ ! -e shared ]`, a `current` pointing at another database is linked past
    // silently once the shared file exists (#2589).
    assert!(
        op.shell
            .contains("[ -e '/srv/autumn/myapp/current/app.db' ]"),
        "the refusal must fire when the current release still holds a database: {}",
        op.shell
    );
    assert!(
        !op.shell
            .contains("if [ ! -e '/srv/autumn/myapp/shared/data/app.db' ] &&"),
        "the shared file existing must not disable the refusal: {}",
        op.shell
    );
    assert!(
        op.shell.contains("exit 1"),
        "it must stop the deploy: {}",
        op.shell
    );
    // The message must name the fix, including the units to stop and the
    // move. Its operands are shell-quoted so the line is safe to paste, and
    // the whole line is one `echo` word, so those quotes appear escaped.
    assert!(
        op.shell
            .contains(r"systemctl stop '\''myapp-blue.service'\'' '\''myapp-green.service'\'' &&"),
        "the message must name the units to stop: {}",
        op.shell
    );
    assert!(
            op.shell.contains(
                r"mv '\''/srv/autumn/myapp/current/app.db'\'' '\''/srv/autumn/myapp/shared/data/app.db'\''"
            ),
            "the message must name the move, sidecars included: {}",
            op.shell
        );
    assert!(
        !op.shell
            .contains("mv '/srv/autumn/myapp/current/app.db' '/srv/autumn/myapp/shared"),
        "the op must never relocate the live database itself: {}",
        op.shell
    );
}

/// Every interpolated value is a shell-quoted WORD. A quoted path nested
/// inside a double-quoted `echo` would still expand — single quotes are
/// literal there — so a database path holding `$(…)` would run a command on
/// the deploy host.
#[test]
fn the_data_link_op_never_expands_a_configured_path() {
    let hostile = resolved().with_sqlite_data_placement(SqliteDataPlacement::Relative(
        "$(touch pwned).db".to_owned(),
    ));
    let op = sqlite_data_link_op(&hostile, RELEASE_DIR).expect("linked");
    // The hazard is a shell-quoted path in an expandable position, not the `"` itself.
    // Two constructs wrap an already single-quoted path in double quotes, so nothing
    // configured can expand: the printed symlink recovery (inert until pasted) and the
    // dangling-link guard's `"$(readlink '…')"`. Every other double quote must sit
    // inside a single-quoted word.
    let guard = format!(
        r#""$(readlink {})""#,
        shell_quote("/srv/autumn/myapp/current/$(touch pwned).db")
    );
    let elsewhere = op.shell.replace(&guard, "");
    for (index, _) in elsewhere.match_indices('"') {
        assert!(
            inside_single_quotes(&elsewhere, index),
            "a double quote outside single quotes makes paths expandable: {elsewhere}"
        );
    }
    assert!(
        op.shell.contains(&guard),
        "the dangling-link guard must quote its path: {}",
        op.shell
    );
    // The substitution survives only inside single quotes, where it is inert.
    for (index, _) in op.shell.match_indices("$(touch pwned)") {
        assert!(
            inside_single_quotes(&op.shell, index),
            "every occurrence must sit inside a single-quoted word: {}",
            op.shell
        );
    }
    // `$s`, our own loop variable, is the only expandable thing, and only the op body
    // has the loop: the printed recoveries gate each sidecar separately.
    assert_eq!(op.shell.matches("for s in -wal -shm -journal").count(), 1);
}

/// Is byte `index` inside a single-quoted word?
///
/// The generated script uses single quotes only (asserted separately), so
/// POSIX rules reduce to two: outside quotes a backslash escapes the next
/// character, and inside them nothing escapes. That is why a naive quote
/// count is wrong: the escape idiom that puts a literal quote inside a quoted
/// word closes, emits an escaped quote, then reopens, and that middle quote
/// must not toggle.
fn inside_single_quotes(shell: &str, index: usize) -> bool {
    let mut quoted = false;
    let mut chars = shell.char_indices();
    while let Some((i, c)) = chars.next() {
        if i >= index {
            break;
        }
        if quoted {
            if c == '\'' {
                quoted = false;
            }
        } else if c == '\\' {
            chars.next();
        } else if c == '\'' {
            quoted = true;
        }
    }
    quoted
}

/// The recovery line is a command the operator pastes and runs, so quoting
/// the `echo` around it is not enough: its own operands must be quoted, or
/// the substitution runs on paste and a path with a space splits the `mv`.
///
/// The whole line is one `echo` word, so the operand quoting appears here in
/// its escaped form, which is what the outer quote turns it into.
#[test]
fn the_data_link_op_prints_a_recovery_command_that_is_safe_to_paste() {
    let hostile = resolved().with_sqlite_data_placement(SqliteDataPlacement::Relative(
        "$(touch pwned).db".to_owned(),
    ));
    let op = sqlite_data_link_op(&hostile, RELEASE_DIR).expect("linked");
    assert!(
        op.shell
            .contains(r"mv '\''/srv/autumn/myapp/current/$(touch pwned).db'\'' "),
        "the pasted `mv` must carry the path as a quoted word: {}",
        op.shell
    );

    // A path holding a space must reach `mv` as ONE argument. The `*` stays
    // outside the quotes so it still globs the sidecars.
    let spaced = resolved()
        .with_sqlite_data_placement(SqliteDataPlacement::Relative("app data.db".to_owned()));
    let op = sqlite_data_link_op(&spaced, RELEASE_DIR).expect("linked");
    assert!(
        op.shell
            .contains(r"mv '\''/srv/autumn/myapp/current/app data.db'\'' "),
        "the source must be one quoted word: {}",
        op.shell
    );
}

/// A `current` that is a SYMLINK to an operator-managed database must be
/// refused too. Linking past it points the release at a shared file that
/// does not exist; the migration then creates an empty one and cutover
/// serves it while the real database is orphaned.
#[test]
fn the_data_link_op_refuses_a_legacy_symlinked_database() {
    let op = sqlite_data_link_op(&resolved_sqlite(), RELEASE_DIR).expect("linked");
    // `current` is occupied if it exists or is any symlink: a dangling link to an
    // unavailable mount fails `-e`, and linking past it orphans the operator's database.
    // The one exemption is our own link to the shared file, which dangles until the
    // migration creates that file.
    assert!(
        op.shell.contains(
            "if { [ -e '/srv/autumn/myapp/current/app.db' ] || \
                 [ -L '/srv/autumn/myapp/current/app.db' ]; }"
        ),
        "a dangling `current` symlink must count as occupied: {}",
        op.shell
    );
    assert!(
        op.shell.contains(
            "[ \"$(readlink '/srv/autumn/myapp/current/app.db')\" = \
                 '/srv/autumn/myapp/shared/data/app.db' ]"
        ),
        "our own link to the shared file must stay exempt: {}",
        op.shell
    );
    assert!(
        !op.shell
            .contains("[ ! -L '/srv/autumn/myapp/current/app.db' ]; then"),
        "the symlink case must not be excluded from the refusal: {}",
        op.shell
    );
    // It gets its own message: `mv` on a link moves the link, not the
    // database, so the real-file recovery would be wrong here.
    assert!(
        op.shell
            .contains("is a symlink to a SQLite database that is not"),
        "the symlink case needs its own refusal: {}",
        op.shell
    );
    // The target moves to the exact shared name. Moving it into the shared directory
    // keeps a differently-named target's basename, and the next deploy creates an
    // empty database at the name it expects.
    assert!(
        op.shell
            .contains(r"src=$(readlink -f '\''/srv/autumn/myapp/current/app.db'\'') && ")
            && op
                .shell
                .contains(r#"mv "$src" '\''/srv/autumn/myapp/shared/data/app.db'\''"#),
        "the symlink recovery must move the target to the exact shared path: {}",
        op.shell
    );
    // Sidecars move first, each to the matching shared name and each gating the next
    // (see `both_recoveries_move_the_sidecars_before_the_database`).
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(
                op.shell.contains(&format!(
                    r#"{{ [ ! -e "$src"{suffix} ] || mv "$src"{suffix} '\''/srv/autumn/myapp/shared/data/app.db'\''{suffix}; }} && "#
                )),
                "{suffix} must move to the matching shared name, gating what follows: {}",
                op.shell
            );
    }
}

/// Both printed recoveries must move every sidecar BEFORE the database, with
/// each step gating the next, and must never glob or `exit`.
///
/// `shared/data/<file>` existing is what makes the next deploy skip the
/// adoption refusal, so the database has to land LAST: a sidecar that fails
/// after the database has moved strands the `-wal`, and the next deploy then
/// starts the app without every frame it held (#2589 item 10).
///
/// A `for` loop cannot express that — its status is the last iteration's, so
/// a failure in the first is invisible to what follows, which is exactly how
/// the invariant was lost. Each sidecar is its own `&&`-gated step instead.
#[test]
fn both_recoveries_move_the_sidecars_before_the_database() {
    let op = sqlite_data_link_op(&resolved_sqlite(), RELEASE_DIR).expect("linked");
    // The recovery is printed inside a single-quoted `echo` word, so its own
    // operands appear in the escaped form that quoting turns them into.
    let shared = r"'\''/srv/autumn/myapp/shared/data/app.db'\''";

    // Two recoveries are printed: one moves the link path itself, one moves
    // what the link resolves to.
    let recoveries: Vec<&str> = op
        .shell
        .match_indices("Run this on the host once")
        .map(|(index, _)| {
            // The recovery is one single-quoted `echo` word, so it ends at
            // the quote that closes it — the only `\' >&2` in the line.
            let rest = op.shell.get(index..).unwrap_or_default();
            rest.split_once("' >&2").map_or(rest, |(line, _)| line)
        })
        .collect();
    assert_eq!(recoveries.len(), 2, "both refusals print one: {}", op.shell);

    for recovery in recoveries {
        // Every sidecar moves, and every one of them before the database.
        // The database is the one destination with no sidecar suffix on it.
        let database = recovery
            .match_indices(shared)
            .map(|(index, _)| index)
            .find(|index| {
                !recovery
                    .get(index + shared.len()..)
                    .is_some_and(|rest| rest.starts_with('-'))
            })
            .unwrap_or_else(|| panic!("no database move in: {recovery}"));
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = recovery
                .find(&format!("{shared}{suffix}"))
                .unwrap_or_else(|| panic!("{suffix} is not moved by: {recovery}"));
            assert!(
                sidecar < database,
                "{suffix} must move before the database: {recovery}"
            );
        }
        // No `for` loop: a loop's status is its last iteration's, so an early
        // failure would not stop the database from moving.
        assert!(
            !recovery.contains("for s in"),
            "each sidecar must gate the next on its own: {recovery}"
        );
        // Pasted into an interactive shell, `exit` would close the session.
        assert!(
            !recovery.contains("exit "),
            "a pasted recovery must never exit the operator's shell: {recovery}"
        );
        // The stop gates everything, with `&&` and never `;`.
        let stop = recovery.find("systemctl stop").expect("a stop");
        let rest = recovery.get(stop..).unwrap_or_default();
        assert!(
            rest.find("&&").unwrap_or(usize::MAX) < rest.find(';').unwrap_or(usize::MAX),
            "the stop must gate the move with `&&` before any `;`: {recovery}"
        );
        assert!(
            !recovery.contains("app.db*") && !recovery.contains(&format!("{shared}*")),
            "sidecars must be named, not globbed: {recovery}"
        );
    }
}

/// Every row of the `link-data` state table, RUN, not pattern-matched.
///
/// The defects this replaces (#2589 items 8 and 17) were both a guard that
/// read correctly and covered one state fewer than the deploy can reach, so
/// asserting on the generated text would have passed for both. This builds
/// each layout on disk and executes the real shell against it.
///
/// `Verdict::Proceed` also asserts the link actually lands on the shared
/// file: a guard that lets a state through without linking is a different
/// failure, not a pass.
#[cfg(target_os = "linux")]
/// What occupies `current/<db>` in one row of the state table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Current {
    Absent,
    LinkToShared,
    LinkElsewhere,
    RealFile,
}

#[cfg(target_os = "linux")]
/// What the deploy must do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Proceed,
    Refuse,
}

#[cfg(target_os = "linux")]
/// One row: `current` × shared-file × marker → verdict, and why.
type LinkDataRow = (Current, bool, bool, Verdict, &'static str);

/// Build a row's layout under `root` and return the release dir to link.
///
/// `operator.db` sits outside the app dir entirely: a refusal must leave it
/// byte-intact, which is what makes "refused" mean "touched nothing".
#[cfg(target_os = "linux")]
fn build_link_data_layout(
    root: &Path,
    current: Current,
    shared_exists: bool,
    marker: bool,
) -> PathBuf {
    let releases = root.join("releases");
    let previous = releases.join("prev");
    let release = releases.join("new");
    std::fs::create_dir_all(&release).expect("release dir");
    std::fs::create_dir_all(&previous).expect("previous release dir");
    let shared_dir = root.join("shared");
    let shared_file = shared_dir.join("data/app.db");
    std::fs::create_dir_all(shared_dir.join("data")).expect("shared dir");
    if shared_exists {
        std::fs::write(&shared_file, b"SHARED").expect("shared db");
    }
    if marker {
        std::fs::write(shared_dir.join("sqlite-data-adopted"), b"").expect("marker");
    }
    std::fs::write(root.join("operator.db"), b"OPERATOR").expect("operator db");

    if current != Current::Absent {
        let at = previous.join("app.db");
        match current {
            Current::LinkToShared => {
                std::os::unix::fs::symlink(&shared_file, &at).expect("link to shared");
            }
            Current::LinkElsewhere => {
                std::os::unix::fs::symlink(root.join("operator.db"), &at).expect("link elsewhere");
            }
            Current::RealFile => std::fs::write(&at, b"LIVE").expect("live db"),
            Current::Absent => unreachable!(),
        }
        std::os::unix::fs::symlink(&previous, root.join("current")).expect("current symlink");
    }
    release
}

/// Run the real `link-data` shell against one row's layout and check it.
#[cfg(target_os = "linux")]
fn check_link_data_row(root: &Path, row: LinkDataRow) {
    let (current, shared_exists, marker, want, why) = row;
    let release = build_link_data_layout(root, current, shared_exists, marker);
    let shared_file = root.join("shared/data/app.db");
    let elsewhere = root.join("operator.db");

    let mut cfg = resolved_sqlite();
    cfg.app_dir = root.to_str().expect("utf-8 temp dir").to_owned();
    let op = sqlite_data_link_op(&cfg, release.to_str().expect("utf-8")).expect("linked");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&op.shell)
        .output()
        .expect("run link-data");

    let got = if out.status.success() {
        Verdict::Proceed
    } else {
        Verdict::Refuse
    };
    assert_eq!(
        got,
        want,
        "{current:?} + shared={shared_exists} + marker={marker} ({why}): {}",
        String::from_utf8_lossy(&out.stderr)
    );

    if want == Verdict::Proceed {
        assert_eq!(
            std::fs::read_link(release.join("app.db")).ok().as_deref(),
            Some(shared_file.as_path()),
            "{why}: the release must be linked at the shared file"
        );
        if shared_exists {
            assert_eq!(
                std::fs::read(&shared_file).expect("shared db"),
                b"SHARED",
                "{why}: the shared database must be left exactly as it was"
            );
        }
    } else {
        assert!(
            !release.join("app.db").exists(),
            "{why}: a refusal must not link anything"
        );
        assert_eq!(
            std::fs::read(&elsewhere).expect("operator db"),
            b"OPERATOR",
            "{why}: a refusal must not touch the operator's database"
        );
        assert!(
            !String::from_utf8_lossy(&out.stderr).is_empty(),
            "{why}: a refusal must say why"
        );
    }
}

/// Every row of the `link-data` state table, RUN, not pattern-matched.
///
/// The two defects this replaces (#2589 items 8 and 17) were each a guard
/// that read correctly and covered one state fewer than the deploy can
/// reach, so an assertion on the generated TEXT would have passed for both.
/// Reintroducing either gate fails this test on its exact row.
// Linux-only, not `cfg(unix)`: these run the generated shell on a real tree with
// `std::os::unix::fs::symlink` and GNU `readlink -f` (BSD `readlink` has no `-f`).
// The deploy target is Ubuntu.
#[cfg(target_os = "linux")]
#[test]
fn the_link_op_decides_every_state_of_current_and_the_shared_file() {
    use Current::{Absent, LinkElsewhere, LinkToShared, RealFile};
    use Verdict::{Proceed, Refuse};

    let table: [LinkDataRow; 9] = [
        (Absent, false, false, Proceed, "a genuine first deploy"),
        (
            LinkToShared,
            false,
            false,
            Proceed,
            "a retry after a first deploy that failed before the migration",
        ),
        (
            LinkToShared,
            false,
            true,
            Refuse,
            "the database existed and is gone: an unmounted volume (#2589 item 17)",
        ),
        (LinkToShared, true, true, Proceed, "already adopted"),
        (
            LinkToShared,
            true,
            false,
            Proceed,
            "adopted before the marker existed",
        ),
        (
            LinkElsewhere,
            true,
            true,
            Refuse,
            "an operator database, silently swapped for the shared one (#2589 item 8)",
        ),
        (
            LinkElsewhere,
            false,
            false,
            Refuse,
            "an operator database on a mount that is away",
        ),
        (
            RealFile,
            true,
            true,
            Refuse,
            "a live pre-#1909 database, swapped on rollback (#2589 item 8)",
        ),
        (RealFile, false, false, Refuse, "a live pre-#1909 database"),
    ];

    for (index, row) in table.into_iter().enumerate() {
        let root =
            std::env::temp_dir().join(format!("autumn-link-data-{}-{index}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        check_link_data_row(&root, row);
        std::fs::remove_dir_all(&root).ok();
    }
}

/// The marker is written the first time the shared database is seen, so the
/// refusal above has something to key on — and it lives in `shared/`, never
/// in `shared/data`, which is the mount whose absence it exists to detect.
#[cfg(target_os = "linux")]
#[test]
fn seeing_the_shared_database_records_the_marker_outside_the_data_mount() {
    let cfg = resolved_sqlite();
    assert_eq!(
        cfg.sqlite_data_marker_file(),
        "/srv/autumn/myapp/shared/sqlite-data-adopted",
        "a marker under shared/data would vanish with the mount it reports on"
    );

    let root = std::env::temp_dir().join(format!("autumn-marker-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let release = root.join("releases/new");
    std::fs::create_dir_all(&release).expect("release dir");
    let shared_data = root.join("shared/data");
    std::fs::create_dir_all(&shared_data).expect("shared dir");
    std::fs::write(shared_data.join("app.db"), b"SHARED").expect("shared db");

    let mut cfg = resolved_sqlite();
    cfg.app_dir = root.to_str().expect("utf-8 temp dir").to_owned();
    let op = sqlite_data_link_op(&cfg, release.to_str().unwrap()).expect("linked");
    assert!(
        std::process::Command::new("sh")
            .arg("-c")
            .arg(&op.shell)
            .status()
            .expect("run link-data")
            .success()
    );
    assert!(
        root.join("shared/sqlite-data-adopted").exists(),
        "the marker must be recorded once the database is seen"
    );
    std::fs::remove_dir_all(&root).ok();
}

/// The marker is recorded AFTER the migrate one-shot, on both deploy paths.
///
/// The migration is what creates the database on a first deploy. Leaving the
/// marker for a LATER deploy to write when it happens to observe the file
/// left a one-deploy window: create the database, lose the `shared/data`
/// volume, and the next deploy reads both the file and the marker as absent,
/// calls it a first deploy, and creates a fresh database beneath the missing
/// mount (#2589 item 17).
#[test]
fn the_marker_is_recorded_after_the_migration_on_both_deploy_paths() {
    let cfg = resolved_sqlite();
    let plan = SlotPlan {
        live_slot: SLOT_GREEN,
        live_port: 3002,
        candidate_slot: SLOT_BLUE,
        candidate_port: 3001,
        public_port: 3000,
    };
    let unit = crate::deploy::render_app_unit(&cfg, RELEASE_DIR, 3001, SLOT_BLUE);
    for (path, ops) in [
        (
            "first deploy",
            first_deploy_ops(
                &cfg,
                &proxy(),
                &unit,
                Secret::new("X=1\n"),
                Path::new("/tmp/app"),
                &[],
                RELEASE_ID,
                &plan,
                MigrateStep::Run,
            ),
        ),
        (
            "redeploy",
            cutover_ops(
                &cfg,
                &proxy(),
                &unit,
                Secret::new("X=1\n"),
                Path::new("/tmp/app"),
                &[],
                RELEASE_ID,
                &plan,
                &ProxyServiceOptions {
                    tls: false,
                    host: None,
                },
                MigrateStep::Run,
            ),
        ),
    ] {
        let labels: Vec<&str> = ops.iter().map(DeployOp::label).collect();
        // `deploy plan` shows the data steps in this order (#2589 item 5).
        let data = ["link-data", "migrate", "record-data-adopted"];
        let planned: Vec<&str> = crate::deploy::build_deploy_plan(&cfg)
            .iter()
            .map(|step| step.label)
            .filter(|label| data.contains(label))
            .collect();
        let executed: Vec<&str> = labels
            .iter()
            .copied()
            .filter(|label| data.contains(label))
            .collect();
        assert_eq!(planned, executed, "{path}: the plan and the ops disagree");
        let migrate = labels
            .iter()
            .position(|l| *l == "migrate")
            .unwrap_or_else(|| panic!("{path}: no migrate step: {labels:?}"));
        let record = labels
            .iter()
            .position(|l| *l == "record-data-adopted")
            .unwrap_or_else(|| panic!("{path}: the marker is never recorded: {labels:?}"));
        assert!(
            migrate < record,
            "{path}: the marker must be recorded after the migration creates \
                 the database: {labels:?}"
        );
    }

    // It records only a database that is actually there, so a run whose
    // migration was skipped cannot arm the refusal against one that was
    // never created.
    let op = sqlite_data_adopted_op(&cfg).expect("a SQLite app records the marker");
    assert!(
        op.shell
            .contains("if [ -e '/srv/autumn/myapp/shared/data/app.db' ]"),
        "{}",
        op.shell
    );
    assert!(
        op.shell
            .contains(": > '/srv/autumn/myapp/shared/sqlite-data-adopted'"),
        "{}",
        op.shell
    );
    // A Postgres app gets no such op, so its sequence is unchanged.
    assert!(sqlite_data_adopted_op(&resolved()).is_none());
}

/// An ABSOLUTE database in `shared/data` gets the same missing-volume guard a
/// relative one does (#2589 round 20).
///
/// This is the hole the round-19 `mkdir` opened. The state table built for
/// `Relative` was never applied to `Persistent`, so an absolute database in
/// the deploy's own namespace had no marker, no refusal — and then a `mkdir`
/// that recreated its mount point, after which the migration created a fresh
/// empty database the app served and wrote to while the real one was away.
///
/// Same three rows as `link-data`'s second question, run against the real
/// generated shell.
#[cfg(target_os = "linux")]
#[test]
fn an_absolute_database_in_shared_data_refuses_a_missing_volume() {
    // (database present, marker present, may proceed, why)
    let table = [
        (
            false,
            false,
            true,
            "a genuine first deploy: nothing has been created yet",
        ),
        (true, true, true, "already adopted and present"),
        (true, false, true, "adopted before the marker existed"),
        (
            false,
            true,
            false,
            "it existed and is gone — an unmounted volume, not a first deploy",
        ),
    ];

    for (index, (db_exists, marker, may_proceed, why)) in table.into_iter().enumerate() {
        let root =
            std::env::temp_dir().join(format!("autumn-absvol-{}-{index}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        let app = root.join("srv/myapp");
        std::fs::create_dir_all(app.join("shared")).expect("shared dir");
        let db = app.join("shared/data/app.db");
        if db_exists {
            std::fs::create_dir_all(app.join("shared/data")).expect("data dir");
            std::fs::write(&db, b"REAL").expect("db");
        }
        if marker {
            std::fs::write(app.join("shared/sqlite-data-adopted"), b"").expect("marker");
        }

        let mut cfg = resolved();
        cfg.app_dir = app.to_str().expect("utf-8").to_owned();
        cfg.sqlite_data = SqliteDataPlacement::Persistent(db.to_str().expect("utf-8").to_owned());
        let op = sqlite_data_dir_guard_op(&cfg).expect("verified");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&op.shell)
            .output()
            .expect("run check-data-dir");

        assert_eq!(
            out.status.success(),
            may_proceed,
            "db={db_exists} marker={marker} ({why}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        if may_proceed {
            assert!(
                app.join("shared/data").is_dir(),
                "{why}: the parent must be created so the migration can open it"
            );
        } else {
            // The refusal happens BEFORE the mkdir: recreating the directory
            // is what lets the migration create the replacement database.
            assert!(
                !app.join("shared/data").exists(),
                "{why}: the absent mount point must not be recreated"
            );
            assert!(
                !String::from_utf8_lossy(&out.stderr).is_empty(),
                "{why}: a refusal must say why"
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }
}

/// The adoption marker is recorded for BOTH placements, so the guard above
/// has something to key on. The HOST decides if the database is in
/// `shared/data` (#2589 item 19), so the op is emitted for every persistent
/// file and records nothing outside the namespace.
#[cfg(target_os = "linux")]
#[test]
fn the_marker_is_recorded_only_inside_shared_data_on_the_host() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let app = root.join("srv/myapp");
    std::fs::create_dir_all(app.join("shared/data")).expect("shared dir");
    std::fs::create_dir_all(root.join("var/lib")).expect("operator dir");
    let marker = app.join("shared/sqlite-data-adopted");

    for (db, recorded) in [
        (app.join("shared/data/app.db"), true),
        (root.join("var/lib/app.db"), false),
    ] {
        std::fs::write(&db, b"REAL").expect("db");
        std::fs::remove_file(&marker).ok();
        let mut cfg = resolved();
        cfg.app_dir = app.to_str().expect("utf-8").to_owned();
        cfg.sqlite_data = SqliteDataPlacement::Persistent(db.to_str().expect("utf-8").to_owned());
        let op = sqlite_data_adopted_op(&cfg).expect("a persistent file is recorded");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&op.shell)
            .output()
            .expect("run record-data-adopted");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(marker.exists(), recorded, "{}", db.display());
    }
    // A Postgres app still gets nothing at all.
    assert!(sqlite_data_adopted_op(&resolved()).is_none());
}

/// #2589 item 19, P1: a symlinked `app_dir` and a database spelled with the
/// RESOLVED path. The host calls it managed, so the marker must be recorded
/// on the deploy that creates the database, not one deploy later.
#[cfg(target_os = "linux")]
#[test]
fn the_marker_is_recorded_for_a_resolved_spelling_under_a_symlinked_app_dir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let real = root.join("mnt/myapp");
    std::fs::create_dir_all(real.join("shared/data")).expect("shared dir");
    let link = root.join("srv-myapp");
    std::os::unix::fs::symlink(&real, &link).expect("symlinked app dir");
    let db = real.join("shared/data/app.db");

    let mut cfg = resolved();
    cfg.app_dir = link.to_str().expect("utf-8").to_owned();
    cfg.sqlite_data = SqliteDataPlacement::Persistent(db.to_str().expect("utf-8").to_owned());
    // The migration creates the database.
    std::fs::write(&db, b"REAL").expect("db");
    let op = sqlite_data_adopted_op(&cfg).expect("the host decides");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&op.shell)
        .output()
        .expect("run record-data-adopted");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        real.join("shared/sqlite-data-adopted").exists(),
        "the first deploy must record the marker"
    );
}

/// #2589 item 19, P2: a symlinked `app_dir`, the ALIAS spelling, and no
/// `shared/data` yet. The guard must still see the namespace and create the
/// directory.
#[cfg(target_os = "linux")]
#[test]
fn the_data_dir_is_created_for_an_alias_spelling_on_a_fresh_host() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path();
    let real = root.join("mnt/myapp");
    std::fs::create_dir_all(real.join("shared")).expect("shared dir");
    let link = root.join("srv-myapp");
    std::os::unix::fs::symlink(&real, &link).expect("symlinked app dir");
    let db = link.join("shared/data/app.db");

    let mut cfg = resolved();
    cfg.app_dir = link.to_str().expect("utf-8").to_owned();
    cfg.sqlite_data = SqliteDataPlacement::Persistent(db.to_str().expect("utf-8").to_owned());
    let op = sqlite_data_dir_guard_op(&cfg).expect("verified");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&op.shell)
        .output()
        .expect("run check-data-dir");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        real.join("shared/data").is_dir(),
        "the parent must be created, or the migration cannot open the database"
    );
}

/// `shared/data` can itself be a symlink to a mounted volume. The marker
/// must be recorded, and a lost volume must be refused (#2589 item 19).
#[cfg(target_os = "linux")]
#[test]
fn a_symlinked_shared_data_volume_is_guarded() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let app = tmp.path().join("srv/myapp");
    let volume = tmp.path().join("mnt/vol/data");
    std::fs::create_dir_all(app.join("shared")).expect("shared dir");
    std::fs::create_dir_all(&volume).expect("volume");
    std::os::unix::fs::symlink(&volume, app.join("shared/data")).expect("mount link");
    std::fs::write(volume.join("app.db"), b"REAL").expect("db");

    let mut cfg = resolved();
    cfg.app_dir = app.to_str().expect("utf-8").to_owned();
    cfg.sqlite_data = SqliteDataPlacement::Persistent(
        app.join("shared/data/app.db")
            .to_str()
            .expect("utf-8")
            .to_owned(),
    );
    let run = |op: RemoteCommand| {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(&op.shell)
            .output()
            .expect("run op")
    };
    let out = run(sqlite_data_adopted_op(&cfg).expect("recorded"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        app.join("shared/sqlite-data-adopted").exists(),
        "no marker recorded"
    );

    // The volume is lost: its mount point stays, empty.
    std::fs::remove_file(volume.join("app.db")).expect("lose the volume");
    let out = run(sqlite_data_dir_guard_op(&cfg).expect("verified"));
    assert!(!out.status.success(), "a lost volume must stop the deploy");
}

/// `shared/data` linked into `releases/` is not a volume. Pruning deletes
/// it, so the guard must refuse it (#2589 item 19, Codex review on #3449).
#[cfg(target_os = "linux")]
#[test]
fn a_shared_data_link_into_a_release_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let app = tmp.path().join("srv/myapp");
    std::fs::create_dir_all(app.join("releases/r1")).expect("release dir");
    std::fs::create_dir_all(app.join("shared")).expect("shared dir");
    std::os::unix::fs::symlink(app.join("releases/r1"), app.join("shared/data"))
        .expect("link into a release");
    std::fs::write(app.join("releases/r1/app.db"), b"LIVE").expect("db");

    let mut cfg = resolved();
    cfg.app_dir = app.to_str().expect("utf-8").to_owned();
    cfg.sqlite_data = SqliteDataPlacement::Persistent(
        app.join("shared/data/app.db")
            .to_str()
            .expect("utf-8")
            .to_owned(),
    );
    let op = sqlite_data_dir_guard_op(&cfg).expect("verified");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&op.shell)
        .output()
        .expect("run check-data-dir");
    assert!(
        !out.status.success(),
        "a database in releases/ must be refused"
    );
    let op = sqlite_data_adopted_op(&cfg).expect("recorded");
    std::process::Command::new("sh")
        .arg("-c")
        .arg(&op.shell)
        .status()
        .expect("run record-data-adopted");
    assert!(
        !app.join("shared/sqlite-data-adopted").exists(),
        "a database in releases/ is not adopted"
    );
}

/// `shared/data` linked to an ANCESTOR of the app dir must not let a
/// database in `releases/` match the volume arm (Codex review on #3449).
#[cfg(target_os = "linux")]
#[test]
fn a_shared_data_link_to_an_ancestor_does_not_admit_a_release() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let app = tmp.path().join("srv/myapp");
    std::fs::create_dir_all(app.join("releases/r1")).expect("release dir");
    std::fs::create_dir_all(app.join("shared")).expect("shared dir");
    std::os::unix::fs::symlink(tmp.path().join("srv"), app.join("shared/data"))
        .expect("link to an ancestor");
    std::fs::write(app.join("releases/r1/app.db"), b"LIVE").expect("db");

    let mut cfg = resolved();
    cfg.app_dir = app.to_str().expect("utf-8").to_owned();
    cfg.sqlite_data = SqliteDataPlacement::Persistent(
        app.join("shared/data/myapp/releases/r1/app.db")
            .to_str()
            .expect("utf-8")
            .to_owned(),
    );
    let op = sqlite_data_dir_guard_op(&cfg).expect("verified");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&op.shell)
        .output()
        .expect("run check-data-dir");
    assert!(
        !out.status.success(),
        "a database in releases/ must be refused"
    );
}

/// A dangling `shared/data` link is an absent mount. With the marker present
/// the guard must refuse, not resolve the link and match no arm.
#[cfg(target_os = "linux")]
#[test]
fn a_dangling_shared_data_link_with_a_marker_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let app = tmp.path().join("srv/myapp");
    std::fs::create_dir_all(app.join("shared")).expect("shared dir");
    std::os::unix::fs::symlink(tmp.path().join("mnt/vol/data"), app.join("shared/data"))
        .expect("dangling mount link");
    std::fs::write(app.join("shared/sqlite-data-adopted"), b"").expect("marker");

    let mut cfg = resolved();
    cfg.app_dir = app.to_str().expect("utf-8").to_owned();
    cfg.sqlite_data = SqliteDataPlacement::Persistent(
        app.join("shared/data/app.db")
            .to_str()
            .expect("utf-8")
            .to_owned(),
    );
    let op = sqlite_data_dir_guard_op(&cfg).expect("verified");
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(&op.shell)
        .output()
        .expect("run check-data-dir");
    assert!(
        !out.status.success(),
        "an absent mount must stop the deploy"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("not mounted"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A symlinked `app_dir` is invisible to the local lexical containment check,
/// so the host is asked instead (#2589 item 13): a database whose parent
/// resolves into the releases directory is refused before anything is
/// uploaded or pruned.
#[cfg(target_os = "linux")]
#[test]
fn the_persistent_data_guard_resolves_a_symlinked_app_dir_on_the_host() {
    let root = std::env::temp_dir().join(format!("autumn-datadir-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let real = root.join("mnt/apps/myapp");
    std::fs::create_dir_all(real.join("releases/r1")).expect("release dir");
    std::fs::create_dir_all(real.join("shared/data")).expect("shared dir");
    let link = root.join("srv-myapp");
    std::fs::create_dir_all(root.join("srv")).ok();
    std::os::unix::fs::symlink(&real, &link).expect("symlinked app dir");

    // The database is spelled with the resolved app dir, so the lexical check in
    // `classify_sqlite_data_file` grades it durable while retention walks the symlink
    // to the same inode.
    let inside = real.join("releases/r1/app.db");
    let bare_inside = real.join("app.db");
    let shared = real.join("shared/data/app.db");
    let outside = root.join("var/lib/app.db");
    std::fs::create_dir_all(root.join("var/lib")).expect("operator dir");

    // A configured path that is itself a symlink into the releases dir. Its parent
    // (`var/lib`) is outside the app dir, so resolving only the parent would approve a
    // file that pruning deletes.
    std::fs::write(&inside, b"LIVE").expect("live db");
    let linked = root.join("var/lib/linked.db");
    std::os::unix::fs::symlink(&inside, &linked).expect("symlinked database");

    for (path, refuse) in [
        (&inside, true),
        (&linked, true),
        // Inside the app dir but outside `shared/`: the local lexical rule, applied
        // where the symlink resolves.
        (&bare_inside, true),
        (&shared, false),
        (&outside, false),
    ] {
        let mut cfg = resolved();
        cfg.app_dir = link.to_str().expect("utf-8 temp dir").to_owned();
        cfg.sqlite_data = SqliteDataPlacement::Persistent(path.to_str().expect("utf-8").to_owned());
        let op = sqlite_data_dir_guard_op(&cfg).expect("a persistent file is verified");
        assert_eq!(op.label, "check-data-dir");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(&op.shell)
            .output()
            .expect("run check-data-dir");
        assert_eq!(
            out.status.success(),
            !refuse,
            "{}: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // A Postgres app, and one whose file the deploy relocates itself, get no
    // such op at all.
    assert!(sqlite_data_dir_guard_op(&resolved()).is_none());
    assert!(sqlite_data_dir_guard_op(&resolved_sqlite()).is_none());
    std::fs::remove_dir_all(&root).ok();
}

/// An absolute database under `shared/data` has its parent CREATED, because
/// nothing else does (#2589 round 19).
///
/// This is the placement the guide recommends. `prepare-dirs` makes
/// `shared/` but not `shared/data/`, and the op that makes it —
/// `sqlite_data_link_op` — is emitted only for a RELATIVE path. So on a fresh
/// host the migration failed: `SQLite` will not create a database whose parent
/// directory is absent.
#[cfg(target_os = "linux")]
#[test]
fn the_persistent_data_guard_creates_a_shared_data_parent_but_not_the_operators() {
    let root = std::env::temp_dir().join(format!("autumn-mkdata-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    let app = root.join("srv/myapp");
    // Exactly a fresh host after `prepare-dirs`: `shared/` exists, and
    // `shared/data/` does not.
    std::fs::create_dir_all(app.join("shared")).expect("shared dir");
    std::fs::create_dir_all(root.join("var/lib")).expect("operator dir");

    let recommended = app.join("shared/data/app.db");
    let mut cfg = resolved();
    cfg.app_dir = app.to_str().expect("utf-8").to_owned();
    cfg.sqlite_data =
        SqliteDataPlacement::Persistent(recommended.to_str().expect("utf-8").to_owned());
    let op = sqlite_data_dir_guard_op(&cfg).expect("verified");
    assert!(
        std::process::Command::new("sh")
            .arg("-c")
            .arg(&op.shell)
            .status()
            .expect("run check-data-dir")
            .success()
    );
    assert!(
        app.join("shared/data").is_dir(),
        "the recommended placement must have its parent created, or the \
             migration cannot open the database"
    );

    // A path outside the app dir is the operator's: verified, never created.
    let theirs = root.join("var/lib/nested/app.db");
    cfg.sqlite_data = SqliteDataPlacement::Persistent(theirs.to_str().expect("utf-8").to_owned());
    let op = sqlite_data_dir_guard_op(&cfg).expect("verified");
    assert!(
        std::process::Command::new("sh")
            .arg("-c")
            .arg(&op.shell)
            .status()
            .expect("run check-data-dir")
            .success()
    );
    assert!(
        !root.join("var/lib/nested").exists(),
        "the deploy must not reach past its own namespace to create directories"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// The op must never delete a database file. A rollback target deployed
/// before the migration still holds a real one at that path; it is moved
/// aside, not removed.
#[test]
fn the_data_link_op_never_deletes_a_real_database_file() {
    let op = sqlite_data_link_op(&resolved_sqlite(), RELEASE_DIR).expect("linked");
    assert!(
        !op.shell.contains("rm -rf"),
        "no recursive delete may touch a database path: {}",
        op.shell
    );
    assert!(
        op.shell.contains(
            "if [ -e '/srv/autumn/myapp/releases/20260714T120000Z/app.db' ] && \
                 [ ! -L '/srv/autumn/myapp/releases/20260714T120000Z/app.db' ]"
        ),
        "a real file must be distinguished from a stale link: {}",
        op.shell
    );
    // It moves beside the shared file, under `shared/`, where release retention never
    // reaches it.
    assert!(
        op.shell.contains(
            "mv -f '/srv/autumn/myapp/releases/20260714T120000Z/app.db' \
                 '/srv/autumn/myapp/shared/data/app.db.superseded'"
        ),
        "a real file must be moved aside into shared/: {}",
        op.shell
    );
    assert!(
        op.shell
            .contains("if [ -e '/srv/autumn/myapp/shared/data/app.db.superseded' ]"),
        "an existing superseded copy must be refused, not overwritten: {}",
        op.shell
    );
    assert!(
        op.shell.contains("already exists"),
        "and it must say so: {}",
        op.shell
    );
    // Sidecars move first, as in the printed recoveries: a later step reads the
    // destination database existing as "the move finished". Each `mv` carries
    // `|| exit 1`, so the loop cannot continue past a failure.
    let superseded = "'/srv/autumn/myapp/shared/data/app.db.superseded'";
    let sidecars = op
        .shell
        .find(&format!("{superseded}$s"))
        .expect("the sidecar move");
    let database = op
        .shell
        .find(&format!(
            "mv -f '/srv/autumn/myapp/releases/20260714T120000Z/app.db' {superseded}"
        ))
        .expect("the database move");
    assert!(
        sidecars < database,
        "the sidecars must be set aside before the database: {}",
        op.shell
    );
}

/// Both journal modes leave sidecars. WAL leaves `-wal`/`-shm`; the default
/// rollback journal leaves `-journal`, and `VACUUM INTO` writes its output in
/// that mode whatever the source used. All three must move with the database.
#[test]
fn the_data_link_op_moves_every_sidecar_kind() {
    let op = sqlite_data_link_op(&resolved_sqlite(), RELEASE_DIR).expect("linked");
    assert!(
        op.shell.contains("for s in -wal -shm -journal"),
        "the move-aside step must cover every sidecar: {}",
        op.shell
    );
}

/// Every file the deploy writes into the release ROOT must be refused as a
/// relative database path (#2589 item 11).
///
/// This is the part that keeps `collides_with_release_payload` honest. Its
/// rule for the app binary and the `autumn*.toml` family is written out by
/// hand, so a payload added to the op builders later — a new sidecar file, a
/// second binary — would silently fall outside it and reopen exactly the hole
/// item 11 describes. Rather than trust the enumeration, this reads the real
/// op stream and asserts the grader refuses every name in it.
#[test]
fn every_release_root_payload_is_refused_as_a_database_path() {
    let manifests = [
        ManifestUpload {
            local: PathBuf::from("/tmp/autumn.toml"),
            remote_basename: "autumn.toml".to_owned(),
        },
        ManifestUpload {
            local: PathBuf::from("/tmp/autumn-prod.toml"),
            remote_basename: "autumn-prod.toml".to_owned(),
        },
        // An arbitrarily-named capacity contract (#1733): the case no static
        // rule can predict, which is why the deploy passes the real list.
        ManifestUpload {
            local: PathBuf::from("/tmp/prod.lock"),
            remote_basename: "prod.lock".to_owned(),
        },
    ];
    // Mirror production: the payload list the grader sees is the one the op
    // builders are handed.
    let cfg = resolved_sqlite().with_release_payloads(
        manifests
            .iter()
            .map(|m| m.remote_basename.clone())
            .collect(),
    );
    let plan = SlotPlan {
        live_slot: SLOT_GREEN,
        live_port: 3002,
        candidate_slot: SLOT_BLUE,
        candidate_port: 3001,
        public_port: 3000,
    };
    let unit = crate::deploy::render_app_unit(&cfg, RELEASE_DIR, 3001, SLOT_BLUE);

    let ops = first_deploy_ops(
        &cfg,
        &proxy(),
        &unit,
        Secret::new("X=1\n"),
        Path::new("/tmp/app"),
        &manifests,
        RELEASE_ID,
        &plan,
        MigrateStep::Run,
    );

    let root = format!("{RELEASE_DIR}/");
    let payloads: Vec<String> =
        ops.iter()
            .filter_map(|op| match op {
                DeployOp::UploadFile { remote_path, .. }
                | DeployOp::WriteFile { remote_path, .. } => Some(remote_path.clone()),
                DeployOp::Run(_) => None,
            })
            // Only the release ROOT: the data link is created there, and every
            // payload is written flat, so nothing nested can collide.
            .filter_map(|path| path.strip_prefix(&root).map(str::to_owned))
            .filter(|rest| !rest.contains('/'))
            .collect();

    assert!(
        payloads.contains(&"myapp".to_owned()),
        "the binary must be among the release-root payloads: {payloads:?}"
    );
    assert!(
        payloads.len() > manifests.len(),
        "expected the binary and every manifest: {payloads:?}"
    );

    for payload in &payloads {
        let url = format!("sqlite://{payload}");
        assert!(
            matches!(
                crate::deploy::classify_sqlite_data_file(Some(&url), &cfg),
                crate::deploy::SqliteDataFile::Refused(_)
            ),
            "{payload} is written into the release root, so a database at that \
                 path would be truncated by the upload — it must be refused"
        );
    }
}

/// The link must exist before the migrate one-shot runs, on BOTH deploy paths:
/// a migration applied to a file in the release dir is a migration the app
/// never sees.
#[test]
fn the_data_link_precedes_the_migration_on_both_deploy_paths() {
    let cfg = resolved_sqlite();
    let plan = SlotPlan {
        live_slot: SLOT_GREEN,
        live_port: 3002,
        candidate_slot: SLOT_BLUE,
        candidate_port: 3001,
        public_port: 3000,
    };
    let unit = crate::deploy::render_app_unit(&cfg, RELEASE_DIR, 3001, SLOT_BLUE);
    for (path, ops) in [
        (
            "first deploy",
            first_deploy_ops(
                &cfg,
                &proxy(),
                &unit,
                Secret::new("X=1\n"),
                Path::new("/tmp/app"),
                &[],
                RELEASE_ID,
                &plan,
                MigrateStep::Run,
            ),
        ),
        (
            "redeploy",
            cutover_ops(
                &cfg,
                &proxy(),
                &unit,
                Secret::new("X=1\n"),
                Path::new("/tmp/app"),
                &[],
                RELEASE_ID,
                &plan,
                &ProxyServiceOptions {
                    tls: false,
                    host: None,
                },
                MigrateStep::Run,
            ),
        ),
    ] {
        let labels: Vec<&str> = ops.iter().map(DeployOp::label).collect();
        let link = labels
            .iter()
            .position(|l| *l == "link-data")
            .unwrap_or_else(|| panic!("{path}: no link-data op in {labels:?}"));
        let prepare = labels
            .iter()
            .position(|l| *l == "prepare-dirs")
            .expect("prepare-dirs");
        let migrate = labels
            .iter()
            .position(|l| *l == "migrate")
            .expect("migrate");
        assert!(
            prepare < link && link < migrate,
            "{path}: the link must sit between prepare-dirs and migrate: {labels:?}"
        );
    }
}

/// A rollback target deployed before adoption no longer holds the file at that
/// path, so the rolled-back release must be re-linked before it is started.
#[test]
fn rollback_relinks_the_target_release_before_starting_it() {
    let target = RollbackTarget {
        release_dir: "/srv/autumn/myapp/releases/20260713T120000Z".to_owned(),
        slot: SLOT_GREEN,
        port: 3002,
    };
    let ops = rollback_ops(&resolved_sqlite(), &proxy(), &target);
    let labels: Vec<&str> = ops.iter().map(DeployOp::label).collect();
    let link = labels
        .iter()
        .position(|l| *l == "link-data")
        .unwrap_or_else(|| panic!("no link-data op in {labels:?}"));
    let start = labels
        .iter()
        .position(|l| *l == "restart-previous")
        .expect("restart-previous");
    assert!(
        link < start,
        "the link must precede the restart: {labels:?}"
    );
    assert!(
        ops.iter().any(|op| matches!(
            op,
            DeployOp::Run(c)
                if c.shell
                    .contains("'/srv/autumn/myapp/releases/20260713T120000Z/app.db'")
        )),
        "the rollback must link the TARGET release dir, not the current one"
    );
    // A Postgres rollback is unchanged.
    let plain: Vec<&str> = rollback_ops(&resolved(), &proxy(), &target)
        .iter()
        .map(DeployOp::label)
        .collect();
    assert!(!plain.contains(&"link-data"), "{plain:?}");
}

/// Release retention removes release DIRS. `rm -rf` unlinks a symlink rather
/// than following it, so pruning a release can never reach the shared data
/// file — but only as long as the prune shell never opts into following.
#[test]
fn pruning_a_release_never_follows_the_data_symlink() {
    let shell = prune_releases_shell(
        "/srv/autumn/myapp/releases",
        "/srv/autumn/myapp/current",
        "/srv/autumn/myapp/shared/previous-release",
        3,
    );
    assert!(shell.contains("rm -rf"), "{shell}");
    for follows in ["-follow", "-L ", "--dereference", "cp -L"] {
        assert!(
            !shell.contains(follows),
            "the prune must not follow symlinks ({follows}): {shell}"
        );
    }
}
