//! Fleet-wide fail-closed refusals.

use super::db_target::resolve_writable_db_url;

// ── Fleet-wide fail-closed refusals ──────────────────────────────────────────
//
// Pure predicates over the CONFIGURED host count, checked before any remote command.
// They gate on `configured > 1`, not on the hosts this run touches: `--only` narrows
// a rollout but does not change the topology that makes these unsafe.

/// Refuse a multi-host deploy backed by `SQLite` (issue #1621, §4.8).
///
/// `build_env_file` ships a byte-identical `AUTUMN_DATABASE__URL` to every host, so
/// a `sqlite://` URL means N independent database FILES — one per machine. There is
/// no advisory lock across them, "migrate exactly once" degenerates to "migrated on
/// exactly one host's database", and every host serves a different dataset behind
/// the same load balancer. That is data-destroying by construction, not a
/// performance footgun, so it fails closed.
pub(super) fn refuse_sqlite_fleet(
    configured_hosts: usize,
    writable_db_sqlite: bool,
) -> Result<(), String> {
    if configured_hosts > 1 && writable_db_sqlite {
        return Err(
            "\u{2717} A multi-host deploy cannot run on SQLite. `[deploy] hosts` lists more \
             than one server and the configured `[database]` URL is a sqlite:// target, but \
             every host receives the SAME database URL — which means N independent database \
             FILES, one per machine: no shared schema, no advisory lock to serialize \
             migrations, and each host serving a different dataset behind your load \
             balancer. Point `[database] url` at a Postgres server every host can reach, or \
             deploy a single host with `[deploy] host`. Tracking: #1621."
                .to_owned(),
        );
    }
    Ok(())
}

/// Refuse a multi-host deploy with `[media.mediamtx] enabled` (issue #1621, §4.8).
///
/// `provision_media_host` runs after the cutover and has **no** teardown or
/// rollback path by design. Fanning it out would give N `MediaMTX` daemons on
/// identical ports with divergent recording sets, and nothing to undo them with
/// when the app rollout is compensated.
pub(super) fn refuse_media_fleet(
    configured_hosts: usize,
    media_enabled: bool,
) -> Result<(), String> {
    if configured_hosts > 1 && media_enabled {
        return Err(
            "\u{2717} A multi-host deploy cannot provision MediaMTX. `[deploy] hosts` lists \
             more than one server and `[media.mediamtx] enabled = true`, but host media \
             provisioning has no teardown or rollback path: fanning it out would leave one \
             MediaMTX daemon per host on identical ports, with divergent recording sets and \
             nothing to undo them with when the app rollout is rolled back. Deploy media on \
             a single host with `[deploy] host`, or set `[media.mediamtx] enabled = false` \
             and provision the media host separately. Tracking: #1621."
                .to_owned(),
        );
    }
    Ok(())
}

/// Refuse a multi-host deploy with `[deploy.tls] enabled` (issue #1621, §4.8).
///
/// kamal-proxy is PER HOST — it binds that host's public port; it is not a fleet
/// load balancer. N hosts would each attempt ACME for the same `[deploy.tls] host`
/// from behind the operator's load balancer, only one can answer a given challenge,
/// and the rest burn Let's Encrypt failed-validation and duplicate-certificate rate
/// limits. Behind a load balancer, TLS terminates at the load balancer.
pub(super) fn refuse_tls_fleet(configured_hosts: usize, tls_enabled: bool) -> Result<(), String> {
    if configured_hosts > 1 && tls_enabled {
        return Err(
            "\u{2717} A multi-host deploy cannot terminate TLS per host. `[deploy] hosts` \
             lists more than one server and `[deploy.tls] enabled = true`, but the \
             deploy-managed proxy runs on EVERY host: each one would request a certificate \
             for the same `[deploy.tls] host` from behind your load balancer, only one can \
             answer a given ACME challenge, and the rest burn Let's Encrypt \
             failed-validation and duplicate-certificate rate limits. Terminate TLS at the \
             load balancer that fronts the fleet and set `[deploy.tls] enabled = false`. \
             Tracking: #1621."
                .to_owned(),
        );
    }
    Ok(())
}

/// The loud line printed when a fleet deploys an app that auto-applies migrations
/// at boot (issue #1621, §4.8).
///
/// A **warning, not a refusal**: it is a real hazard but not a certainty, and
/// making it a refusal (or a preflight grader) would break existing single-host
/// users' scale-up and force a doctor-parity change for a rule the rollout itself
/// does not depend on.
pub(super) const FLEET_AUTO_MIGRATE_WARNING: &str = "`[database] auto_migrate` is on and this deploy targets more than one host: every \
     host applies migrations at boot, so the hosts RACE each other during the rollout \
     and a checksum mismatch exits the process under `Restart=on-failure` — a crash \
     loop mid-rollout. Turn it off for fleets and let the rollout's single `migrate` \
     step own the schema (#1621).";

/// Whether the fleet must be warned about boot-time auto-migration (issue #1621,
/// §4.8) — pure.
///
/// `auto_migrate` supersedes the `auto_migrate_in_production` back-compat alias
/// (`auto_migrate` wins when set), mirroring the runtime's own resolution. The
/// alias is honoured without checking the profile: a deploy defaults to `prod`, and
/// under-warning about a crash loop is worse than over-warning.
pub(super) fn fleet_auto_migrate_warning(
    configured_hosts: usize,
    auto_migrate: Option<bool>,
    auto_migrate_in_production: bool,
) -> Option<&'static str> {
    let enabled = auto_migrate.unwrap_or(auto_migrate_in_production);
    (configured_hosts > 1 && enabled).then_some(FLEET_AUTO_MIGRATE_WARNING)
}

/// The loud line printed when a fleet deploys an app whose background-work
/// backends are per-process (issue #1621, AC-8).
///
/// A **warning, not a refusal**, for the same reason as
/// [`FLEET_AUTO_MIGRATE_WARNING`] and more so: `[jobs] backend = "local"` and
/// `[scheduler] backend = "in_process"` are the DEFAULTS every un-configured app
/// runs, and they are exactly right on one host. Refusing would break every
/// existing single-host user's scale-up — the one flow AC-8's guide exists to
/// make easy — for a hazard the rollout itself does not depend on.
///
/// Composed rather than constant because it names only the key(s) that actually
/// apply; see [`fleet_shared_backend_warning`].
pub(super) const FLEET_SHARED_BACKEND_WARNING_TAIL: &str = "each host then runs its OWN copy, so work enqueued on one host is only ever run by \
     that host, whatever is still queued dies when the next rollout drains that host's \
     old slot, `unique`/`concurrency` limits stop being enforced fleet-wide, and every \
     scheduled task fires once PER HOST. Move them to a shared backend (`postgres` or \
     `redis`) before you rely on background work across the fleet \u{2014} see \
     docs/guide/fleet-deploys.md (#1621).";

/// Whether the fleet must be warned that its background-work backends are
/// per-process (issue #1621, AC-8) — pure.
///
/// `jobs_backend` is compared case-insensitively after trimming, and anything that
/// is not the in-process `local` default is treated as durable: a backend this CLI
/// does not know about is the operator having configured something deliberately,
/// and over-warning them every deploy is worse than staying quiet.
///
/// Returns `None` for a single-host config — the in-process defaults are correct
/// there, and this must be silent on the byte-identical N==1 path (AC-1).
pub(super) fn fleet_shared_backend_warning(
    configured_hosts: usize,
    jobs_backend: &str,
    scheduler_in_process: bool,
) -> Option<String> {
    if configured_hosts <= 1 {
        return None;
    }
    let jobs_local = jobs_backend.trim().eq_ignore_ascii_case("local");
    let keys = match (jobs_local, scheduler_in_process) {
        (true, true) => {
            "`[jobs] backend = \"local\"` (an in-process queue) and `[scheduler] \
                         backend = \"in_process\"` (a per-process timer) are in effect"
        }
        (true, false) => "`[jobs] backend = \"local\"` (an in-process queue) is in effect",
        (false, true) => {
            "`[scheduler] backend = \"in_process\"` (a per-process timer) is in effect"
        }
        (false, false) => return None,
    };
    Some(format!(
        "{keys} and this deploy targets more than one host \u{2014} they are PER HOST: \
         {FLEET_SHARED_BACKEND_WARNING_TAIL}"
    ))
}

/// Whether the resolved writable database URL names a `SQLite` backend (issue
/// #1621, §4.8).
///
/// Resolves the same URL the deploy would SHIP to every host
/// ([`resolve_writable_db_url`]) and reduces it to one bool **here**, so the URL —
/// which carries credentials — never enters the rollout driver's inputs, its
/// errors, or its output.
pub(super) fn writable_db_is_sqlite(db: &autumn_web::config::DatabaseConfig) -> bool {
    resolve_writable_db_url(db).is_some_and(|url| {
        matches!(
            autumn_web::config::DatabaseBackend::detect(url),
            Some(autumn_web::config::DatabaseBackend::Sqlite)
        )
    })
}
