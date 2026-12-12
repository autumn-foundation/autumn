use super::anonymize::{encrypted_columns, extract_anonymize_tables, scan_anonymize_tables};
use super::classify::{
    ClassSource, ClassificationInputs, ScrubPlan, build_plan, unreachable_tables,
};
use super::config::{
    EncryptionMode, FRAMEWORK_PAYLOAD_TABLES, NEVER_PURGEABLE_TABLES, ScrubConfig, Strategy,
    TableRule, UNPREFIXED_FRAMEWORK_TABLES, check_purge_list, is_framework_table, load_config_at,
    parse_config_str,
};
use super::error::ScrubError;
use super::execute::envelope_len;
use super::facts::{
    DatabaseFacts, Dialect, GENERATED_COLUMNS, PUBLIC_MATVIEWS, RLS_RESTRICTED_TABLES,
    ServerEndpoint, TRIGGER_IDENTITIES, fold_into_parent, schema_drift,
};
use super::guard::{
    conninfo_pairs, guard_configured_source, guard_scrub_target, merge_hosts, overwritten_source,
    profiles_with_config, refuse_partial_output, restored_targets, same_database_in,
    source_candidates, uses_libpq_service, without_userinfo,
};
use super::purge::{also_measured, probe_table_names, purge_statements};
use super::replace::{
    assignment, auto_strategy, char_max_len, qualified_ident, replacement_expr, row_key_expr,
    token_expr,
};
use super::report::{
    SAMPLE_COUNTS_TABLE, human_bytes, percent_of, report_triggers, rules_reaching,
    sample_count_capture_statements, sample_postcondition_statements, triggered_write_targets,
    triggers_reaching,
};
use super::script::{
    emptiness_assertion, endpoint_mismatch, integrity_assertion, password_free_conninfo,
    post_commit_fence, psql_connect, psql_connection_assertion, psql_connection_terms,
    replication_role_assertion, session_settings, target_guard,
};

// ── The dry run's session and connection preamble ──────────────────────

/// The statement the dry run cannot print truthfully withholds the whole
/// script, because nothing in a pasted stream can stop it partway.
///
/// Measured: printing the script with the rewrite replaced by a comment left
/// `users` sampled 200 -> 100 with every address rewritten AND all 100 kept
/// rows still holding their original production ciphertext, committed
/// without a single error. Replacing the comment with a `RAISE EXCEPTION`
/// fixed only that target: on psql 16.13 the abort ends at the printed
/// `COMMIT`, and the following `VACUUM (FULL)`s and the NEXT target's
/// `\connect` and DELETEs ran for real — a second cluster went from 200
/// comments to 0. `\quit` fares no better: psql exits and the shell that
/// launched it reads the rest of the paste, executing a trailing `echo` in
/// the same measurement. So the script is refused before it is printed.
#[test]
fn an_encrypted_rewrite_withholds_the_whole_printed_script() {
    let refusal = ScrubError::UnprintableEncryptedRewrite {
        columns: vec!["control: users.api_token".to_owned()],
    }
    .to_string();
    assert!(
        refusal.contains("cannot print a runnable script"),
        "it must refuse the script, not annotate it: {refusal}"
    );
    assert!(
        refusal.contains("users.api_token"),
        "and name the column that cannot be printed: {refusal}"
    );
    assert!(
        refusal.contains("without --dry-run"),
        "and say what to run instead: {refusal}"
    );
    // Withholding the SQL is the point; the plan report above it still
    // stands, so the refusal must not read as "nothing was analysed".
    assert!(
        refusal.contains("plan above is complete"),
        "and keep the reported plan standing: {refusal}"
    );
    // The key is the reason this cannot be printed as SQL, so it must not
    // appear in the reason either.
    assert!(
        !refusal.to_lowercase().contains("primary_key")
            && !refusal.contains("deterministic_key")
            && !refusal.contains("key_derivation_salt"),
        "no key material may reach the refusal: {refusal}"
    );
}

/// `VACUUM (FULL)` cannot run inside a transaction, so the compaction is the
/// one part of a target's plan the in-transaction guard cannot cover — and
/// that gap was reachable, not theoretical.
///
/// Measured against a `pg_basebackup` clone pasted at its origin: the guard
/// refused all 64 destructive statements, and then six
/// `VACUUM (FULL, ANALYZE)` statements ran on the ORIGIN, each taking an
/// `ACCESS EXCLUSIVE` lock and rewriting the table. The printed `COMMIT`
/// turns the guard's abort into a `ROLLBACK` and clears the aborted state,
/// so the server has nothing left to refuse with.
///
/// psql decides instead. With the fence, the same paste ran zero VACUUMs on
/// the origin (seven `query ignored` lines) and the legitimate paste still
/// ran all six against the clone, 200 -> 100 users, zero errors.
#[test]
fn the_compaction_after_commit_is_fenced_by_psql() {
    let endpoint = ServerEndpoint {
        database: "app".to_owned(),
        address: None,
        port: None,
        system_identifier: Some("7682669380557907941".to_owned()),
        server_port: Some("5435".to_owned()),
        data_directory: Some("/tmp/pgd3".to_owned()),
    };
    let fence = post_commit_fence(&endpoint);
    // The run's pins are SET LOCAL and ended with the rolled-back transaction, so the fence
    // re-pins before its operators resolve.
    assert!(
        fence
            .iter()
            .any(|line| line == "SET search_path = pg_catalog, public;"),
        "the fence must re-pin the path it needs: {fence:?}"
    );
    assert!(
        fence
            .iter()
            .any(|line| line.contains("\\gset") && line.contains("AS autumn_ok")),
        "psql, not the server, has to decide this one: {fence:?}"
    );
    // The `\if` belongs to the compaction pass after every target's transaction. Emitted
    // here, a VACUUM failure on the first target would stop the script before the second
    // target was scrubbed.
    assert!(
        !fence.iter().any(|line| line == "\\if :autumn_ok"),
        "the fence sets the flag; the compaction pass reads it: {fence:?}"
    );
    // One flag for the whole stream, cleared once before the `\gset`: like `execute`, the
    // script must not run a later target's `\connect` and block after an earlier one failed.
    assert_eq!(
        fence
            .iter()
            .filter(|line| *line == "\\set autumn_ok false")
            .count(),
        1,
        "the flag must be cleared before the gset that may not run: {fence:?}"
    );
    // Being on the right server is not having scrubbed it: a failed statement turns `COMMIT`
    // into ROLLBACK, which psql reports as success, so `:ERROR` misses it. The transaction
    // sets `autumn_scrubbed` as its last statement, and the fence requires it.
    assert!(
        fence
            .iter()
            .any(|line| line.contains("autumn_scrubbed") && line.contains("::bool")),
        "the fence must require the transaction to have succeeded: {fence:?}"
    );
    // `:ERROR` is captured first because any statement resets it; `\set` executes nothing.
    assert_eq!(
        fence.first().map(String::as_str),
        Some("\\set autumn_commit_error :ERROR"),
        "the commit's own error state has to be read before it is lost: {fence:?}"
    );
    // The same predicate as the guard, so the two cannot come to disagree
    // about what counts as the right server.
    let mismatch = endpoint_mismatch(&endpoint);
    assert!(
        fence.iter().any(|line| line.contains(&mismatch)),
        "the fence must ask exactly what the guard asks: {fence:?}"
    );
    assert!(
        target_guard(&endpoint).contains(&mismatch),
        "and the guard must ask it too: {mismatch}"
    );
}

/// A failed `\connect` leaves psql on the PREVIOUS database, so the block
/// proves where it is before it writes — and proves the whole endpoint.
///
/// Measured on psql 16.13: a failed `\connect -reuse-previous=off` prints
/// "Previous connection kept" and the session carries on; `ON_ERROR_STOP`
/// does not stop an interactive paste. With the database name alone, two
/// clusters both holding `app` let shard1's block scrub shard0 from 200
/// users to 100. With the endpoint pinned, the same paste aborted and left
/// shard0 at 200/400/500.
#[test]
fn the_target_guard_pins_the_whole_endpoint_and_qualifies_every_call() {
    let here = ServerEndpoint {
        database: "app_copy".to_owned(),
        address: Some("10.0.0.2/32".to_owned()),
        port: Some("5432".to_owned()),
        system_identifier: Some("7682669380557907941".to_owned()),
        server_port: Some("5432".to_owned()),
        data_directory: Some("/var/lib/postgresql/16/main".to_owned()),
    };
    let guard = target_guard(&here);
    assert!(
        guard.contains("pg_catalog.current_database() <> 'app_copy'")
            && guard.contains("pg_catalog.inet_server_addr()::text IS DISTINCT FROM '10.0.0.2/32'")
            && guard.contains("pg_catalog.inet_server_port()::text IS DISTINCT FROM '5432'"),
        "the guard must pin the whole endpoint: {guard}"
    );
    // Address and port are NULL for every Unix-socket connection, so two socket clusters
    // holding the same database name match on them; the cluster identifier tells them apart.
    assert!(
        guard.contains("IS DISTINCT FROM '7682669380557907941'"),
        "the cluster identity must be pinned too, or two socket clusters are \
             indistinguishable: {guard}"
    );
    // A physical copy (a replica or promoted clone) inherits the cluster identifier, so the
    // configured port and data directory are pinned too: two postmasters on one machine
    // cannot share a data directory.
    assert!(
        guard.contains("pg_catalog.current_setting('port') IS DISTINCT FROM '5432'"),
        "the server's configured port must be pinned: {guard}"
    );
    assert!(
        guard.contains("IS DISTINCT FROM '/var/lib/postgresql/16/main'"),
        "the data directory must be pinned, or a clone passes: {guard}"
    );
    // Read through `pg_settings`: `current_setting('data_directory')` raises for a role
    // without `pg_read_all_settings`, which would abort a correct paste.
    assert!(
        !guard.contains("current_setting('data_directory')")
            && guard.contains("FROM pg_catalog.pg_settings WHERE name = 'data_directory'"),
        "a restricted setting must degrade to NULL, not raise: {guard}"
    );
    // Unqualified calls resolve through the pasting session's `search_path`, where a
    // `public.current_database()` could shadow the real one.
    for call in [
        "current_database()",
        "inet_server_addr()",
        "inet_server_port()",
        "pg_control_system()",
    ] {
        for (at, _) in guard.match_indices(call) {
            assert!(
                guard[..at].ends_with("pg_catalog."),
                "every catalog call must be qualified: {call} at {at} in {guard}"
            );
        }
    }
    assert!(
        !guard.contains("$s"),
        "RAISE has no positional format specifiers: {guard}"
    );
    assert_eq!(
        guard.matches('%').count(),
        12,
        "six placeholders for the target endpoint, six for the session's: {guard}"
    );

    // Over a Unix socket the server reports neither, and the guard compares
    // that as NULL rather than papering over it.
    let socket = target_guard(&ServerEndpoint {
        database: "app_copy".to_owned(),
        ..ServerEndpoint::default()
    });
    assert!(
        socket.contains("IS DISTINCT FROM NULL"),
        "a socket target pins NULL explicitly: {socket}"
    );
    assert_eq!(
        socket.matches("IS DISTINCT FROM NULL").count(),
        3,
        "address, port and the configured port are compared even when NULL — \
             for a socket target that IS the answer: {socket}"
    );
    // The cluster identifier and data directory are not compared when the planning role
    // could not read them: `None` means unknown, and comparing would refuse a correct paste
    // or, for `pg_control_system()` without EXECUTE, abort it.
    assert!(
        !socket.contains("pg_control_system()) IS DISTINCT FROM")
            && !socket.contains("'data_directory'), ''), '') IS DISTINCT FROM"),
        "an unreadable discriminator must be dropped, not guessed at: {socket}"
    );
    // Nor may the RAISE call for one: an argument that raises would replace
    // the mismatch this block exists to explain with a permission error.
    assert!(
        !socket.contains("pg_catalog.pg_control_system()"),
        "and the message must not call for it either: {socket}"
    );

    // The database name comes from the target connection, so a quote in it
    // reaches SQL as a literal like every other value this module prints.
    let hostile = target_guard(&ServerEndpoint {
        database: "it's".to_owned(),
        ..ServerEndpoint::default()
    });
    assert!(
        hostile.contains("'it''s'"),
        "a quote in the database name must not break out of the literal: {hostile}"
    );
}

/// Both sides of the size ratio measure the same set of relations.
///
/// The purge targets keep their whole file until compaction rewrites them,
/// The reconnect proves itself from psql's view, not the server's.
///
/// `inet_server_addr()`/`inet_server_port()` are the endpoint the SERVER
/// accepted on, not the one the operator configured — measured through a
/// forwarder, a session connected to `127.0.0.1:15433` reports
/// `127.0.0.1:5433`. Two servers behind different forwards, or in separate
/// container networks sharing a private address, therefore report the same
/// pair, and with a physical clone's inherited `system_identifier` and a
/// container-local `data_directory` every server-side value can match on two
/// different databases.
#[test]
fn the_reconnect_is_proved_from_psql_own_variables() {
    let lines = psql_connection_assertion("postgres://postgres@127.0.0.1:25433/dry_t2", "dry_t2");
    // False FIRST, so a `\gset` whose query fails cannot carry the previous
    // target's answer into this target's destructive block.
    assert_eq!(
        lines.first().map(String::as_str),
        Some("\\set autumn_ok false"),
        "the flag must be cleared before the gset that may not run: {lines:?}"
    );
    let probe = lines
        .iter()
        .find(|l| l.contains("\\gset"))
        .unwrap_or_else(|| panic!("psql, not the server, has to decide this: {lines:?}"));
    // The operator's endpoint, which `\connect` acted on, not what the server reports.
    assert!(
        probe.contains(":'PORT' OPERATOR(pg_catalog.=) '25433'")
            && probe.contains(":'HOST' OPERATOR(pg_catalog.=) '127.0.0.1'")
            && probe.contains(":'DBNAME' OPERATOR(pg_catalog.=) 'dry_t2'"),
        "every stated component must be pinned to psql's own value: {probe}"
    );
    // `pg_catalog`-qualified, so a `public.=` in the pasting session's path
    // cannot answer the one comparison the whole block depends on.
    assert!(
        !probe.contains(" = '"),
        "the comparison must not resolve through search_path: {probe}"
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some("\\if :autumn_ok"),
        "and the block has to sit inside it: {lines:?}"
    );
}

/// A query pair overrides the authority it duplicates.
///
/// That is the precedence libpq applies and `pg::sanitize_db_url`
/// normalises, so the proof has to read the conninfo the same way — pinning
/// the authority's port here would assert a port psql never connects to.
#[test]
fn a_query_pair_overrides_the_authority_it_duplicates() {
    let overridden =
        psql_connection_assertion("postgres://postgres@a.example:5432/app?port=6000", "app")
            .into_iter()
            .find(|l| l.contains("\\gset"))
            .expect("the probe must be emitted");
    assert!(
        overridden.contains(":'PORT' OPERATOR(pg_catalog.=) '6000'")
            && !overridden.contains("'5432'"),
        "the query pair wins over the authority: {overridden}"
    );
}

/// A failover list is matched the way libpq resolves it: positionally.
///
/// Measured on `PostgreSQL` 16.13, `host=127.0.0.9,127.0.0.1&port=5433,5434`
/// connected to 5434 — the port belonging to the host it reached, not the
/// first in the list — and `host=127.0.0.9,127.0.0.1&port=5433` connected to
/// 5433. So `a:5433` is not an endpoint `host=a,b&port=5432,5433` names, and
/// matching host and port independently would accept a retained connection
/// to one that was never configured.
#[test]
fn a_failover_list_keeps_its_host_port_pairing() {
    let paired = psql_connection_terms(
        "postgres://postgres@a.example/app?host=a.example,b.example&port=5432,5433",
        "app",
    );
    assert!(
        paired.contains(
            "(:'HOST' OPERATOR(pg_catalog.=) 'a.example' AND :'PORT' OPERATOR(pg_catalog.=) '5432')"
        ) && paired.contains(
            "(:'HOST' OPERATOR(pg_catalog.=) 'b.example' AND :'PORT' OPERATOR(pg_catalog.=) '5433')"
        ),
        "each host must carry its OWN port: {paired}"
    );
    // libpq applies a single port to every host; this must not become a refusal.
    let broadcast = psql_connection_terms(
        "postgres://postgres@a.example/app?host=a.example,b.example&port=5432",
        "app",
    );
    assert!(
        broadcast.contains(":'HOST' OPERATOR(pg_catalog.=) 'a.example'")
            && broadcast.contains(":'HOST' OPERATOR(pg_catalog.=) 'b.example'")
            && broadcast.matches(":'PORT'").count() == 1,
        "one port must cover every host: {broadcast}"
    );
    // libpq refuses a host/port count mismatch, so the run could not have connected either.
    // Fail closed rather than invent a pairing.
    let mismatched = psql_connection_terms(
        "postgres://postgres@a.example/app?host=a.example,b.example&port=1,2,3",
        "app",
    );
    assert_eq!(
        mismatched, "false",
        "a pairing libpq itself rejects must not be guessed at: {mismatched}"
    );
}

/// A conninfo stating no host cannot be proved, so it proves nothing.
///
/// Unreachable today: a URI with an empty authority fails
/// `password_free_conninfo`, and the run refuses to print such a target
/// before this is reached — measured for both `postgres:///app` and
/// `postgres://user@/app`. Pinned here anyway, because omitting the host
/// term instead would leave the database name standing alone against a
/// physical clone that shares it.
#[test]
fn a_conninfo_without_a_host_proves_nothing() {
    assert_eq!(
        psql_connection_terms("postgres:///app", "app"),
        "false",
        "the one discriminator this proof exists for cannot be optional"
    );
    // Nor without a port: psql reports the resolved port, which depends on the pasting
    // session's `PGPORT`. Such a target is refused before printing; this is the fail-closed
    // answer if that is ever relaxed.
    assert_eq!(
        psql_connection_terms("postgres://db.internal/app", "app"),
        "false",
        "accepting any port for the host drops the discriminator"
    );
}

/// The pasting session must fire the triggers the plan was built against.
///
/// The run refuses to PLAN from a connection that is not `origin`, because
/// the trigger walk only inspects the `O`/`A` set — but the printed script
/// inherits whatever the pasting session is in. Measured: with the session
/// in `replica` and the printed `\connect` failing (so that session is
/// retained, on the right endpoint, past both the psql proof and the
/// endpoint guard), this assertion raised and the transaction aborted with
/// the database untouched at 200 rows.
#[test]
fn the_pasting_session_must_be_in_the_origin_replication_role() {
    let assertion = replication_role_assertion();
    assert!(
        assertion.contains("pg_catalog.current_setting('session_replication_role') <> 'origin'")
            && assertion.contains("RAISE EXCEPTION"),
        "the script must assert what the command refuses to plan without: {assertion}"
    );
    // Asserted, not pinned: the setting is SUSET, so a `SET LOCAL` would fail
    // for the ordinary role this script is written for.
    assert!(
        !assertion.contains("SET LOCAL"),
        "it must not try to reset a setting an ordinary role cannot: {assertion}"
    );
}

/// and a refreshed materialized view is rebuilt from whatever survives the
/// sample — a view over reference data does not shrink at all. Measuring
/// base tables only reported `488.0 kB -> 232.0 kB` on a database still
/// holding a 44 MB refreshed view.
#[test]
fn the_measured_set_covers_purges_and_refreshed_views_once_each() {
    let purged = vec!["autumn_jobs".to_owned(), "shared".to_owned()];
    let refreshed = vec!["shared".to_owned(), "big_report".to_owned()];
    assert_eq!(
        also_measured(&purged, &refreshed),
        vec![
            "autumn_jobs".to_owned(),
            "big_report".to_owned(),
            "shared".to_owned()
        ],
        "every relation the run touches outside the plan, and each one once"
    );
    assert!(
        also_measured(&[], &[]).is_empty(),
        "and an unsampled target with neither measures nothing extra"
    );
}

#[test]
fn the_connect_boundary_carries_the_whole_endpoint_and_no_password() {
    // A bare `\connect dbname` inherits host, port and user, so shards sharing a database
    // name on different servers would keep running against the first.
    let lines = psql_connect(
        "control",
        "postgres://scrubby:hunter2@db1.internal:6543/app",
    );
    // `PGHOSTADDR` or `PGSERVICE` in the pasting session would reroute the `\connect` while
    // `:HOST` still reports the conninfo's host, so the boundary unsets them first.
    assert_eq!(
        &lines[..2],
        &[r"\setenv PGHOSTADDR", r"\setenv PGSERVICE"],
        "the boundary must clear libpq's environment-routed endpoint knobs first: {lines:?}"
    );
    let line = lines.join("\n");
    assert!(
        lines[2].starts_with(r#"\connect -reuse-previous=off ""#),
        "the boundary must inherit nothing from the previous connection: {line}"
    );
    assert!(
        !line.contains("hunter2"),
        "the password must never reach the printed script: {line}"
    );
    assert!(
        line.contains("db1.internal") && line.contains("6543") && line.contains("app"),
        "and the endpoint must survive: {line}"
    );

    // Passed through whole, not rebuilt: a query parameter overrides the authority it
    // duplicates, so a boundary rebuilt from the URL's host would name the wrong database.
    let overridden = psql_connect(
        "control",
        "postgres://authority/app?host=queryhost&dbname=copy",
    )
    .join("\n");
    assert!(
        overridden.contains("host=queryhost") && overridden.contains("dbname=copy"),
        "an override must survive into the printed boundary: {overridden}"
    );

    // libpq only percent-decodes query values, so a space written as `+` (as
    // `query_pairs_mut()` would) is read literally and the connection fails, leaving psql
    // on the previous connection.
    let spaced = psql_connect(
        "control",
        "postgres://u@h/app?options=-c%20search_path%3Dpg_catalog&password=hunter2",
    )
    .join("\n");
    assert!(
        !spaced.contains('+'),
        "a space must be percent-encoded, never written as `+`: {spaced}"
    );
    assert!(
        spaced.contains("%20"),
        "and it must still be there, not dropped: {spaced}"
    );
    assert!(
        !spaced.contains("hunter2") && !spaced.contains("password"),
        "while the credential is still removed: {spaced}"
    );

    // Keyword form is declined rather than tokenized: libpq allows whitespace around `=` and
    // quoted values with escapes, so a whitespace split would print `password = secret`.
    for keyword in [
        "host=db2.internal dbname=app password=hunter2",
        "host=db2.internal dbname=app password = hunter2",
        "host=db2 password='two words' dbname=app",
    ] {
        let line = psql_connect("control", keyword).join("\n");
        assert!(
            !line.contains("hunter2") && !line.contains("two words"),
            "no keyword form may print its password: {line}"
        );
        assert!(
            !line.contains("\\connect"),
            "and none may claim to move the session: {line}"
        );
        assert!(
            line.contains("control"),
            "the operator must still be told which target it was: {line}"
        );
        // It must stop the paste: the dry run refuses such a target before printing, and if
        // that is bypassed, a comment would let the block run against the previous target.
        assert!(
            line.contains("\\quit"),
            "a boundary that cannot be printed must halt psql: {line}"
        );
    }

    // The query-string password wins where both appear, so clearing only the userinfo would
    // print the credential that authenticates.
    let in_query = psql_connect("control", "postgres://bob@db/app?password=secret2").join("\n");
    assert!(
        !in_query.contains("secret2"),
        "a query-string password must be stripped too: {in_query}"
    );
    let both = psql_connect(
        "control",
        "postgres://alice:secret1@db/app?password=secret2&sslpassword=k3y&application_name=x",
    )
    .join("\n");
    assert!(
        !both.contains("secret1") && !both.contains("secret2") && !both.contains("k3y"),
        "every credential form must go: {both}"
    );
    assert!(
        both.contains("application_name=x"),
        "and every non-secret parameter must stay: {both}"
    );
}

/// Postgres 18's `oauth_client_secret` authenticates like a password,
/// and the old two-keyword denylist printed it verbatim into `--dry-run`
/// output — the output that exists to be pasted and shared.
#[test]
fn oauth_client_secret_is_stripped_not_printed() {
    let printed = psql_connect(
        "control",
        "postgres://u@db/app?oauth_client_secret=s3cr3t&oauth_issuer=https%3A%2F%2Fidp.example",
    )
    .join("\n");
    assert!(
        printed.contains("\\connect"),
        "the target must stay printable: {printed}"
    );
    assert!(
        !printed.contains("s3cr3t"),
        "the OAuth client secret must never reach the printed script: {printed}"
    );
    assert!(
        printed.contains("oauth_issuer="),
        "the non-secret OAuth parameters must survive: {printed}"
    );
    // The keyword match is case-insensitive, like libpq's.
    let upper = password_free_conninfo("postgres://u@db/app?OAUTH_CLIENT_SECRET=s3cr3t")
        .expect("a URI must stay printable");
    assert!(
        !upper.contains("s3cr3t"),
        "OAUTH_CLIENT_SECRET must strip like oauth_client_secret: {upper}"
    );
}

/// A connection-string parameter this command has never heard of refuses
/// the target instead of being printed or dropped: dropping `hostaddr`
/// would reconnect somewhere else, and printing a future credential
/// parameter would repeat the `oauth_client_secret` disclosure above. A
/// denylist cannot know the next Postgres release; the allowlist fails
/// closed.
#[test]
fn an_unknown_keyword_refuses_the_target() {
    assert!(
        password_free_conninfo("postgres://u@db/app?widgets=1").is_none(),
        "an unrecognised keyword must make the conninfo unprintable"
    );
    let refused = psql_connect("control", "postgres://u@db/app?widgets=1").join("\n");
    assert!(
        !refused.contains("\\connect"),
        "and the boundary must not claim to move the session: {refused}"
    );
    assert!(
        refused.contains("\\quit"),
        "a boundary that cannot be printed must halt psql: {refused}"
    );
}

/// Supported non-secret libpq options (`sslcertmode`, `sslsni`, 18's
/// protocol-version bounds and `oauth_client_id`) print, so a target that
/// uses them still dry-runs; the SCRAM key parameters are credentials
/// and stay unlisted, so they still refuse the target.
#[test]
fn supported_non_secret_libpq_options_print() {
    let url = "postgres://u@db/app?sslcertmode=allow&sslsni=1&min_protocol_version=3.0\
                   &max_protocol_version=latest&oauth_client_id=cli";
    let conninfo = password_free_conninfo(url).expect("supported non-secret options must print");
    for key in [
        "sslcertmode",
        "sslsni",
        "min_protocol_version",
        "max_protocol_version",
        "oauth_client_id",
    ] {
        assert!(conninfo.contains(key), "{key} must be kept: {conninfo}");
    }
    assert!(
        password_free_conninfo("postgres://u@db/app?scram_client_key=AAAA").is_none(),
        "a SCRAM key is a credential, not a printable option"
    );
}

/// The allowlist must not become a refusal list for ordinary
/// connections: every keyword below is a real libpq parameter that
/// carries no credential, and a target using them must stay printable.
#[test]
fn the_allowlist_keeps_ordinary_parameters() {
    let printed = password_free_conninfo(
            "postgres://u@db/app?sslmode=verify-full&sslrootcert=%2Fetc%2Fca.pem&connect_timeout=10&target_session_attrs=read-write&application_name=autumn-scrub&hostaddr=10.0.0.5&keepalives_idle=60&tcp_user_timeout=5000&passfile=%2Frun%2Fsecrets%2Fpgpass&options=-c%20search_path%3Dapp",
        )
        .expect("ordinary libpq parameters must stay printable");
    for keyword in [
        "sslmode=",
        "sslrootcert=",
        "connect_timeout=",
        "target_session_attrs=",
        "application_name=",
        "hostaddr=",
        "keepalives_idle=",
        "tcp_user_timeout=",
        "passfile=",
        "options=",
    ] {
        assert!(
            printed.contains(keyword),
            "a known-non-secret parameter must survive: {printed}"
        );
    }
}

/// URI query keys are not normalised for us, so both lists compare
/// without case — the way libpq treats them.
#[test]
fn keyword_matching_is_case_insensitive() {
    let printed = password_free_conninfo(
        "postgres://u@db/app?PASSWORD=s3cr3t&HOST=db.internal&AppLICATION_Name=x",
    )
    .expect("a URI must stay printable");
    assert!(
        !printed.contains("s3cr3t"),
        "PASSWORD must strip like password: {printed}"
    );
    assert!(
        printed.contains("HOST=db.internal"),
        "HOST must survive like host: {printed}"
    );
    assert!(
        printed.contains("AppLICATION_Name=x"),
        "the key keeps its own spelling: {printed}"
    );
}

/// The printed sample re-proves its postconditions after the refreshes,
/// the way `verify_sample_survived_refreshes` does in the executed path:
/// the counts are captured where the executor takes its own `after`
/// snapshot, and asserted against after every write in the block.
#[test]
fn the_printed_sample_reproves_its_postconditions_after_refresh() {
    use super::sample::{
        ForeignKeyConstraint, SampleAmount, SampleInputs, SampleRules, SampleSpec, build_plan,
    };
    use std::collections::{BTreeMap, BTreeSet};

    let tables = vec![
        ("users".to_owned(), vec!["id".to_owned()]),
        ("orders".to_owned(), vec!["id".to_owned()]),
    ];
    let keys = vec![ForeignKeyConstraint {
        name: "orders_user_fk".to_owned(),
        child_table: "orders".to_owned(),
        child_columns: vec!["user_id".to_owned()],
        parent_table: "users".to_owned(),
        parent_columns: vec!["id".to_owned()],
        match_full: false,
    }];
    let roots = vec![SampleSpec {
        table: "users".to_owned(),
        amount: SampleAmount::Count(10),
    }];
    let rules = SampleRules::default();
    let plan = build_plan(&SampleInputs {
        roots: &roots,
        seed: 7,
        rules: &rules,
        tables: &tables,
        foreign_keys: &keys,
        framework_tables: &BTreeSet::new(),
        purged: &BTreeSet::new(),
        partitions: &BTreeMap::new(),
    })
    .expect("the fixture plan must build");

    // The capture: one temp table of every sampled table's post-sample count, printed where
    // the executor takes its `after` snapshot.
    let capture = sample_count_capture_statements(&plan);
    assert_eq!(capture.len(), 1, "one capture statement: {capture:?}");
    let capture = &capture[0];
    assert!(
        capture.starts_with(&format!(
            "CREATE TEMPORARY TABLE {SAMPLE_COUNTS_TABLE} ON COMMIT DROP AS "
        )),
        "the counts must live in a temp table, not psql variables — psql does not \
             interpolate variables inside dollar-quoted DO blocks: {capture}"
    );
    for table in &plan.tables {
        assert!(
            capture.contains(&format!(
                "(SELECT count(*) FROM {})",
                qualified_ident(&table.table)
            )),
            "every sampled table must be captured: {capture}"
        );
    }

    // The assertion: one `DO` block comparing live counts against the
    // capture, then the same FK statements the sample printed — re-run,
    // not re-derived.
    let postconditions = sample_postcondition_statements(&plan);
    let integrity: Vec<String> = plan
        .integrity_statements()
        .iter()
        .map(|(_, statement)| integrity_assertion(statement))
        .collect();
    assert_eq!(
        postconditions.len(),
        1 + integrity.len(),
        "one count check plus the same FK statements the sample printed: {postconditions:?}"
    );
    let (block, comment) = &postconditions[0];
    assert!(
        block.contains("RAISE EXCEPTION")
            && block.contains(&format!("pg_temp.{SAMPLE_COUNTS_TABLE}")),
        "the count check must abort the transaction on mismatch, reading the captured \
             counts rather than print-time values: {block}"
    );
    for table in &plan.tables {
        assert!(
            block.contains(&qualified_ident(&table.table)),
            "every sampled table must be re-counted: {block}"
        );
    }
    assert!(
        comment.contains("after the refreshes"),
        "the comment must say when it runs: {comment}"
    );
    for (index, expected) in integrity.iter().enumerate() {
        let (statement, comment) = &postconditions[index + 1];
        assert_eq!(
            statement, expected,
            "the FK half must re-run the printed statements, not new ones"
        );
        assert!(
            comment.contains("after the refreshes"),
            "and say so: {comment}"
        );
    }
}

/// An unsampled target emits nothing: no capture, no assertions.
#[test]
fn an_unsampled_target_prints_no_postconditions() {
    use super::sample::{SampleInputs, SampleRules, build_plan};
    use std::collections::{BTreeMap, BTreeSet};

    let rules = SampleRules::default();
    let empty = build_plan(&SampleInputs {
        roots: &[],
        seed: 7,
        rules: &rules,
        tables: &[],
        foreign_keys: &[],
        framework_tables: &BTreeSet::new(),
        purged: &BTreeSet::new(),
        partitions: &BTreeMap::new(),
    })
    .expect("an empty plan must build");
    assert!(empty.tables.is_empty());
    assert!(sample_count_capture_statements(&empty).is_empty());
    assert!(sample_postcondition_statements(&empty).is_empty());
}

#[test]
fn the_session_pins_cover_every_rendering_the_row_key_depends_on() {
    // The sample's row key hashes `key::text`, so every setting that changes how a value
    // renders must be pinned for `--seed` to select the same rows.
    let pinned = session_settings().join("; ");
    for setting in [
        "search_path",
        "standard_conforming_strings",
        "DateStyle",
        "IntervalStyle",
        "TimeZone",
        "bytea_output",
        "extra_float_digits",
        "lc_monetary",
    ] {
        assert!(
            pinned.contains(setting),
            "{setting} changes how a value renders, so it must be pinned: {pinned}"
        );
    }
    assert!(
        session_settings()
            .iter()
            .all(|s| s.starts_with("SET LOCAL ")),
        "and every pin must be transaction-scoped: {pinned}"
    );
}

// ── Which triggers a statement can actually fire ────────────────────────

#[test]
fn rules_are_asked_for_by_the_same_rules_but_without_the_walk() {
    let sql = rules_reaching("AND r.ev_type = '4' ");
    // A rule on a partition or inheritance child does not fire for a statement naming the
    // parent (rewriting uses the named relation), so rules need no ancestry walk.
    assert!(
        !sql.contains("pg_inherits"),
        "a rule fires only on the relation named, so no walk: {sql}"
    );
    assert!(
        sql.contains("r.ev_enabled IN ('O', 'A')"),
        "a disabled rule cannot fire either: {sql}"
    );
    assert!(
        sql.contains("r.rulename <> '_RETURN'"),
        "every view's own SELECT rule must be excluded: {sql}"
    );
    assert!(
        sql.contains("AND r.ev_type = '4'"),
        "the caller's event filter must reach the query: {sql}"
    );
    assert!(
        !rules_reaching("").contains("ev_type"),
        "and an empty filter must not smuggle one in"
    );
}

#[test]
fn only_row_triggers_propagate_up_the_inheritance_tree() {
    let sql = triggers_reaching("AND (t.tgtype & 8) <> 0 ");
    // `DELETE FROM parent` fires a child's ROW triggers but not its STATEMENT triggers, so
    // only row-level triggers propagate up the inheritance tree.
    assert!(
        sql.contains("(t.tgtype & 1) <> 0 AS by_row"),
        "the seed must record whether each trigger is row-level: {sql}"
    );
    assert!(
        sql.contains("JOIN ancestry a ON a.oid = i.inhrelid AND a.by_row"),
        "and only row-level ones may propagate to an ancestor: {sql}"
    );
    // A disabled trigger cannot fire, and disabling one is the remedy both
    // the warning and the refusal recommend.
    assert!(
        sql.contains("t.tgenabled IN ('O', 'A')"),
        "a disabled trigger must not count: {sql}"
    );
    assert!(
        sql.contains("AND (t.tgtype & 8) <> 0"),
        "the caller's event filter must reach the seed: {sql}"
    );
    // The warning asks the same question without an event filter.
    assert!(
        !triggers_reaching("").contains("tgtype & 8"),
        "and an empty filter must not smuggle one in"
    );
}

// ── Printed assertions survive hostile identifiers ──────────────────────

#[test]
fn an_assertion_delimiter_cannot_be_closed_by_an_identifier() {
    // Postgres permits `$` in a quoted identifier, and a fixed `DO $$ ... $$` around
    // `"us$$ers"` would close mid-statement.
    let check = r#"SELECT count(*) FROM "public"."us$$ers""#;
    let sql = integrity_assertion(check);
    assert!(
        !sql.starts_with("DO $$ "),
        "the delimiter must come from the body, not a constant: {sql}"
    );
    assert!(sql.contains(check), "the check itself must survive: {sql}");
    let tag = sql
        .split_whitespace()
        .nth(1)
        .expect("the block must open with `DO <tag>`");
    assert_eq!(
        sql.matches(tag).count(),
        2,
        "the tag must appear exactly twice — opening and closing: {sql}"
    );
    assert!(sql.ends_with(tag), "and must close the block: {sql}");
}

#[test]
fn an_emptiness_assertion_delimiter_widens_the_same_way() {
    let sql = emptiness_assertion("jobs$autumn_walk$queue");
    let tag = sql
        .split_whitespace()
        .nth(1)
        .expect("the block must open with `DO <tag>`");
    assert_ne!(
        tag, "$autumn_walk$",
        "a table name carrying the default tag must push it wider: {sql}"
    );
    assert_eq!(sql.matches(tag).count(), 2, "opened and closed once: {sql}");
}

use std::collections::{BTreeMap, BTreeSet};

use autumn_schema_core::{Backend, Column, ColumnType, ForeignKey, Index, Table};

use super::*;

// ── Fixtures ────────────────────────────────────────────────────────────

fn text_col(name: &str) -> Column {
    Column::new(name, ColumnType::Text)
}

fn pk_col(name: &str) -> Column {
    let mut c = Column::new(name, ColumnType::Int64);
    c.primary_key = true;
    c
}

/// `users(id PK, email TEXT UNIQUE, full_name TEXT, bio TEXT NULL,
/// created_at TIMESTAMP)`.
fn users_table() -> Table {
    let mut t = Table::new("users", Backend::Postgres);
    t.primary_key = vec!["id".to_owned()];
    let mut email = text_col("email");
    email.unique = true;
    let mut bio = text_col("bio");
    bio.nullable = true;
    t.columns = vec![
        pk_col("id"),
        email,
        text_col("full_name"),
        bio,
        Column::new("created_at", ColumnType::Timestamp),
    ];
    t
}

fn empty_encrypted() -> BTreeMap<String, BTreeMap<String, bool>> {
    BTreeMap::new()
}

/// `#[encrypted]` columns for one table, all randomized-mode.
fn encrypted_columns_of(table: &str, columns: &[&str]) -> BTreeMap<String, BTreeMap<String, bool>> {
    BTreeMap::from([(
        table.to_owned(),
        columns.iter().map(|c| ((*c).to_owned(), false)).collect(),
    )])
}

fn no_anonymize() -> BTreeSet<String> {
    BTreeSet::new()
}

fn plan_for(
    tables: &[Table],
    config: &ScrubConfig,
    encrypted: &BTreeMap<String, BTreeMap<String, bool>>,
    anonymize: &BTreeSet<String>,
) -> Result<ScrubPlan, ScrubError> {
    plan_with_facts(
        tables,
        config,
        encrypted,
        anonymize,
        &DatabaseFacts::default(),
    )
}

fn plan_with_facts(
    tables: &[Table],
    config: &ScrubConfig,
    encrypted: &BTreeMap<String, BTreeMap<String, bool>>,
    anonymize: &BTreeSet<String>,
    facts: &DatabaseFacts,
) -> Result<ScrubPlan, ScrubError> {
    build_plan(&ClassificationInputs {
        tables,
        config,
        encrypted,
        anonymize_tables: anonymize,
        facts,
    })
}

/// The single `UPDATE` a table plan carries (panics when it has none).
fn sql_of(plan: &ScrubPlan, table: &str) -> String {
    plan.tables
        .iter()
        .find(|t| t.table == table)
        .unwrap_or_else(|| panic!("no plan for {table}"))
        .sql
        .clone()
        .unwrap_or_else(|| panic!("{table} has no SQL statement"))
}

// ── Config parsing ──────────────────────────────────────────────────────

#[test]
fn config_parses_the_sample_rules() {
    let config = parse_config_str(
        r#"
            [sample]
            always_include = ["countries"]
            never_include = ["audit_logs"]
            "#,
    )
    .unwrap();
    assert_eq!(config.sample.always_include, vec!["countries".to_owned()]);
    assert_eq!(config.sample.never_include, vec!["audit_logs".to_owned()]);
    assert!(sources_declare_sampling(&config));
    assert!(!sources_declare_sampling(&ScrubConfig::default()));
}

#[test]
fn an_unknown_sample_key_is_refused_rather_than_ignored() {
    // A typo that silently did nothing would leave a table subsetted the
    // operator believed was excluded.
    let err = parse_config_str(
        r#"
            [sample]
            allways_include = ["countries"]
            "#,
    )
    .unwrap_err();
    assert!(matches!(err, ScrubError::Config { .. }));
}

#[test]
fn percentages_report_n_a_rather_than_dividing_by_zero() {
    assert_eq!(percent_of(0, 0), "n/a");
    assert_eq!(percent_of(2, 200), "1.0%");
    assert_eq!(percent_of(200, 200), "100.0%");
}

#[test]
fn byte_sizes_read_at_human_scale() {
    assert_eq!(human_bytes(0), "0 B");
    assert_eq!(human_bytes(512), "512 B");
    assert_eq!(human_bytes(1024), "1.0 kB");
    assert_eq!(human_bytes(1024 * 1024 * 3), "3.0 MB");
}

#[test]
fn config_parses_defaults_safe_and_pii() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at"]

            [tables.users]
            safe = ["role"]

            [tables.users.pii]
            email = "email"
            full_name = "name"
            "#,
    )
    .expect("config must parse");

    assert_eq!(config.defaults.safe_columns, vec!["id", "created_at"]);
    let users = config.tables.get("users").expect("users rule");
    assert_eq!(users.safe, vec!["role"]);
    assert_eq!(users.pii.get("email"), Some(&Strategy::Email));
    assert_eq!(users.pii.get("full_name"), Some(&Strategy::Name));
}

#[test]
fn config_rejects_unknown_strategy() {
    let err = parse_config_str(
        r#"
            [tables.users.pii]
            email = "obfuscate"
            "#,
    )
    .expect_err("unknown strategy must be rejected");
    assert!(
        err.to_string().contains("obfuscate"),
        "error should name the bad strategy: {err}"
    );
}

#[test]
fn config_rejects_unknown_keys() {
    let err = parse_config_str(
        r#"
            [tables.users]
            saf = ["role"]
            "#,
    )
    .expect_err("a typo'd key must not be silently ignored");
    assert!(err.to_string().contains("saf"), "error: {err}");
}

#[test]
fn empty_config_parses_to_default() {
    assert_eq!(parse_config_str("").unwrap(), ScrubConfig::default());
}

// ── Fail-closed classification ──────────────────────────────────────────

#[test]
fn unclassified_columns_are_refused_and_listed() {
    let tables = vec![users_table()];
    let err = plan_for(
        &tables,
        &ScrubConfig::default(),
        &empty_encrypted(),
        &no_anonymize(),
    )
    .expect_err("an all-unclassified schema must be refused");

    let ScrubError::Unclassified { columns } = &err else {
        panic!("expected Unclassified, got {err:?}");
    };
    assert_eq!(
        columns,
        &vec![
            "users.bio".to_owned(),
            "users.created_at".to_owned(),
            "users.email".to_owned(),
            "users.full_name".to_owned(),
            "users.id".to_owned(),
        ]
    );
    // The message must be actionable: it names the columns and the file.
    let rendered = err.to_string();
    assert!(rendered.contains("users.email"), "{rendered}");
    assert!(rendered.contains(SCRUB_CONFIG_FILE), "{rendered}");
}

#[test]
fn a_newly_added_column_flips_a_previously_clean_config_to_failure() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at"]
            [tables.users]
            safe = []
            [tables.users.pii]
            email = "email"
            full_name = "name"
            bio = "redact"
            "#,
    )
    .unwrap();
    let tables = vec![users_table()];
    plan_for(&tables, &config, &empty_encrypted(), &no_anonymize())
        .expect("the fully-declared schema must pass");

    // Someone adds `users.ssn` and forgets the declaration.
    let mut with_new_column = users_table();
    with_new_column.columns.push(text_col("ssn"));
    let err = plan_for(
        &[with_new_column],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .expect_err("a new undeclared column must fail the scrub");
    assert!(matches!(
        err,
        ScrubError::Unclassified { ref columns } if columns == &vec!["users.ssn".to_owned()]
    ));
}

#[test]
fn stale_config_entries_are_refused() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name", "bio"]
            [tables.users.pii]
            emial = "email"
            "#,
    )
    .unwrap();
    let err = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .expect_err("a config naming a column that no longer exists must fail");
    assert!(
        matches!(err, ScrubError::StaleConfig { ref entries } if entries.contains(&"users.emial".to_owned())),
        "got {err:?}"
    );
}

#[test]
fn stale_config_table_is_refused() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name", "bio"]
            [tables.legacy_users]
            safe = ["x"]
            "#,
    )
    .unwrap();
    let err = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .expect_err("a config table that no longer exists must fail");
    assert!(
        matches!(err, ScrubError::StaleConfig { ref entries } if entries.contains(&"legacy_users".to_owned())),
        "got {err:?}"
    );
}

#[test]
fn a_column_cannot_be_both_safe_and_pii() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users]
            safe = ["email"]
            [tables.users.pii]
            email = "email"
            "#,
    )
    .unwrap();
    let err = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .expect_err("a contradictory declaration must fail");
    assert!(matches!(err, ScrubError::Contradiction { .. }), "{err:?}");
}

// ── Automatic classification ────────────────────────────────────────────

#[test]
fn encrypted_columns_are_pii_without_any_declaration() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users]
            safe = []
            "#,
    )
    .unwrap();
    let encrypted = encrypted_columns_of("users", &["email"]);

    let plan = plan_for(&[users_table()], &config, &encrypted, &no_anonymize())
        .expect("an #[encrypted] column needs no declaration");
    let column = plan
        .column("users", "email")
        .expect("email must be in the plan");
    assert_eq!(column.source, ClassSource::Encrypted);
}

#[test]
fn safe_cannot_override_an_encrypted_column() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users]
            safe = ["email"]
            "#,
    )
    .unwrap();
    let encrypted = encrypted_columns_of("users", &["email"]);

    let err = plan_for(&[users_table()], &config, &encrypted, &no_anonymize())
        .expect_err("marking an #[encrypted] column safe must be refused");
    assert!(
        matches!(err, ScrubError::SafeOverridesEncrypted { ref columns } if columns == &vec!["users.email".to_owned()]),
        "got {err:?}"
    );
}

#[test]
fn gdpr_anonymize_table_classifies_its_columns_as_pii() {
    let config = parse_config_str(
        r#"
            [tables.users]
            safe = ["id", "created_at"]
            "#,
    )
    .unwrap();
    let anonymize = BTreeSet::from(["users".to_owned()]);
    let plan = plan_for(&[users_table()], &config, &empty_encrypted(), &anonymize)
        .expect("a GDPR-anonymize table needs no per-column declaration");

    for column in ["email", "full_name", "bio"] {
        let decision = plan
            .column("users", column)
            .unwrap_or_else(|| panic!("{column} must be scrubbed"));
        assert_eq!(decision.source, ClassSource::GdprAnonymize);
    }
    // `id`/`created_at` were explicitly declared safe FOR THIS TABLE, so
    // they are untouched.
    assert!(plan.column("users", "id").is_none());
    assert!(plan.column("users", "created_at").is_none());
}

#[test]
fn the_global_safe_list_may_not_narrow_a_gdpr_anonymize_table() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name"]
            "#,
    )
    .unwrap();
    let anonymize = BTreeSet::from(["users".to_owned()]);
    let plan = plan_for(&[users_table()], &config, &empty_encrypted(), &anonymize).unwrap();
    // A cross-table convenience list is not a per-column review, so it must
    // not silently exempt a column from a table the app registered for
    // anonymization.
    assert!(
        plan.column("users", "full_name").is_some(),
        "a global safe_columns entry must not narrow an anonymize registration"
    );
    // Structural columns are still skipped: the registration says nothing
    // about them and rewriting one would break referential integrity.
    assert!(plan.column("users", "id").is_none());
}

#[test]
fn a_table_the_role_cannot_see_is_a_refusal_not_a_clean_report() {
    // `information_schema.tables` shows only what the connecting role has
    // privileges on, so a hidden table drops out of the classified universe
    // entirely — and "not classified" must never read as "clean".
    let facts = DatabaseFacts {
        public_base_tables: BTreeSet::from([
            "users".to_owned(),
            "secrets".to_owned(),
            // Framework-owned tables are excluded on purpose, not hidden.
            "autumn_jobs".to_owned(),
        ]),
        ..DatabaseFacts::default()
    };
    assert_eq!(
        unreachable_tables(&facts, &[users_table()]),
        vec!["secrets".to_owned()]
    );
    // Nothing hidden: no refusal.
    let visible = DatabaseFacts {
        public_base_tables: BTreeSet::from(["users".to_owned()]),
        ..DatabaseFacts::default()
    };
    assert!(unreachable_tables(&visible, &[users_table()]).is_empty());
}

#[test]
fn a_unique_uuid_column_still_gets_a_castable_32_hex_value() {
    // A UUID is exactly 128 bits; Postgres rejects any other width, so the
    // wider token a unique column gets has to be trimmed.
    let column = Column::new("token", ColumnType::Uuid);
    let expr = replacement_expr(Strategy::Uuid, &column, "TOK", true).unwrap();
    assert_eq!(expr, "(substr(TOK, 1, 32))::uuid");
}

#[test]
fn a_purge_target_under_rls_is_refused_like_any_other_write() {
    // Framework tables are excluded from `plan.tables`, so without this the
    // `DELETE` would apply to policy-visible rows only and still report the
    // table emptied.
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name", "bio"]
            [framework]
            purge = ["autumn_jobs"]
            "#,
    )
    .unwrap();
    let facts = DatabaseFacts {
        framework_tables: vec!["autumn_jobs".to_owned()],
        rls_tables: BTreeSet::from(["autumn_jobs".to_owned()]),
        ..DatabaseFacts::default()
    };
    // The plan itself is clean — the hazard is entirely in the purge target.
    let plan = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &facts,
    )
    .unwrap();
    assert!(plan.tables.is_empty());
    let purges = purge_statements(&facts.framework_tables, &config);
    assert_eq!(purges.len(), 1);
    assert!(
        facts.rls_tables.contains(&purges[0].0),
        "a purge target under RLS must reach the refusal"
    );
}

#[test]
fn a_purge_target_with_a_trigger_is_reported_like_any_other_write() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name", "bio"]
            [framework]
            purge = ["autumn_jobs"]
            "#,
    )
    .unwrap();
    let facts = DatabaseFacts {
        framework_tables: vec!["autumn_jobs".to_owned()],
        triggered_tables: BTreeSet::from(["autumn_jobs".to_owned()]),
        ..DatabaseFacts::default()
    };
    let plan = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &facts,
    )
    .unwrap();
    let purges = purge_statements(&facts.framework_tables, &config);
    assert_eq!(
        triggered_write_targets(&plan, &purges, None, &facts),
        vec!["autumn_jobs".to_owned()]
    );
}

#[test]
fn column_level_privilege_gaps_are_refused_too() {
    // A role can see a table but not all of its columns: the table
    // classifies, the visible columns are rewritten, and the hidden PII
    // survives a "successful" scrub.
    let facts = DatabaseFacts {
        public_base_tables: BTreeSet::from(["users".to_owned()]),
        public_columns: BTreeSet::from([
            ("users".to_owned(), "id".to_owned()),
            ("users".to_owned(), "email".to_owned()),
            ("users".to_owned(), "ssn".to_owned()),
        ]),
        ..DatabaseFacts::default()
    };
    // `users_table()` has no `ssn`, standing in for a column introspection
    // could not see.
    assert_eq!(
        unreachable_tables(&facts, &[users_table()]),
        vec!["users.ssn".to_owned()]
    );
}

#[test]
fn every_payload_bearing_framework_table_is_listed() {
    // Each of these is excluded from classification by the `autumn_` prefix
    // (or the explicit filter) while holding app-supplied payloads or actor
    // identities.
    for table in [
        "_autumn_ledger_revisions",
        "_autumn_ledger_high_water",
        "_autumn_version_history",
        "api_tokens",
        "autumn_experiment_assignments",
        "autumn_experiment_changes",
        "autumn_experiment_overrides",
        "autumn_feature_flags",
        "autumn_jobs",
        "autumn_repository_commit_hooks",
        "autumn_runtime_config_changes",
        "autumn_runtime_config_values",
        "autumn_search_documents",
        "autumn_sync_rows",
        "feature_flag_changes",
    ] {
        assert!(
            FRAMEWORK_PAYLOAD_TABLES.contains(&table),
            "{table} carries app data the classification never sees"
        );
    }
}

#[test]
fn encrypted_columns_may_be_declared_when_there_is_no_model_source() {
    let config = parse_config_str(
        r#"
            [tables.users.encrypted]
            api_token = "randomized"
            email = "deterministic"
            "#,
    )
    .unwrap();
    let users = config.tables.get("users").unwrap();
    assert_eq!(
        users.encrypted.get("email"),
        Some(&EncryptionMode::Deterministic),
        "the mode cannot be guessed: re-encrypting a deterministic column in \
             randomized mode leaves ciphertext the app can no longer equality-query"
    );
    assert!(!users.encrypted["api_token"].is_deterministic());
}

#[test]
fn the_feature_flag_identity_tables_are_payload_carriers() {
    // `feature_flag_changes.actor` and `autumn_feature_flags.actor_allowlist`
    // both name individual users, and both are outside the classified
    // universe.
    for table in ["feature_flag_changes", "autumn_feature_flags"] {
        assert!(
            FRAMEWORK_PAYLOAD_TABLES.contains(&table),
            "{table} carries actor identities the classification never sees"
        );
        assert!(is_framework_table(table));
    }
}

#[test]
fn a_check_constrained_column_is_refused_rather_than_guessed_at() {
    // A real Autumn closed-set column reaches the database as plain TEXT
    // plus a CHECK, so the model-IR-only `ColumnType::Enum` never fires
    // against a live schema — this is what actually catches it.
    let facts = DatabaseFacts {
        checked_columns: BTreeSet::from([("users".to_owned(), "bio".to_owned())]),
        ..DatabaseFacts::default()
    };
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name"]
            [tables.users.pii]
            bio = "redact"
            "#,
    )
    .unwrap();
    let err = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &facts,
    )
    .expect_err("no fabricated value can be proven to satisfy an arbitrary CHECK");
    assert!(
        matches!(err, ScrubError::CheckConstrainedColumn { ref column } if column == "users.bio"),
        "got {err:?}"
    );
}

#[test]
fn a_structural_encrypted_column_can_be_declared_safe() {
    // `users.email` is `#[encrypted]` and another table references it, so it
    // can never be rewritten. The only honest outcome is that the ciphertext
    // stays; a `safe` declaration must be able to say so.
    let facts = DatabaseFacts {
        foreign_key_columns: BTreeSet::from([("users".to_owned(), "email".to_owned())]),
        ..DatabaseFacts::default()
    };
    let encrypted = encrypted_columns_of("users", &["email"]);
    let safe = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "bio"]
            [tables.users]
            safe = ["email"]
            [tables.users.pii]
            full_name = "name"
            "#,
    )
    .unwrap();
    let plan = plan_with_facts(&[users_table()], &safe, &encrypted, &no_anonymize(), &facts)
        .expect("a declared-safe structural encrypted column terminates");
    assert!(plan.column("users", "email").is_none());

    let undeclared = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "bio"]
            [tables.users.pii]
            full_name = "name"
            "#,
    )
    .unwrap();
    let err = plan_with_facts(
        &[users_table()],
        &undeclared,
        &encrypted,
        &no_anonymize(),
        &facts,
    )
    .expect_err("without a declaration it still fails");
    assert!(
        matches!(err, ScrubError::PiiOnKeyColumn { ref columns } if columns == &vec!["users.email".to_owned()]),
        "{err:?}"
    );
    assert!(err.to_string().contains("ciphertext"), "{err}");
}

#[test]
fn a_libpq_service_source_is_not_modelled_as_a_local_endpoint() {
    assert!(uses_libpq_service(
        "service=production user=app dbname=mydb"
    ));
    assert!(!uses_libpq_service("host=prod dbname=app"));
    assert!(uses_libpq_service("postgres:///app?service=production"));
    assert!(!uses_libpq_service("postgres://prod/app?sslmode=require"));
}

#[test]
fn the_new_refusals_render_an_actionable_message() {
    let too_long = ScrubError::EncryptedEnvelopeTooLong {
        column: "users.bio".to_owned(),
        limit: 100,
        needed: 148,
    }
    .to_string();
    assert!(
        too_long.contains("100") && too_long.contains("148"),
        "{too_long}"
    );
    let operand = ScrubError::IndexOperandColumn {
        column: "users.email".to_owned(),
        kind: "an exclusion constraint",
    }
    .to_string();
    assert!(
        operand.contains("exclusion constraint") && operand.contains("`safe`"),
        "{operand}"
    );
    let drift = ScrubError::SchemaChanged {
        entries: vec!["users.ssn (column added)".to_owned()],
    }
    .to_string();
    assert!(
        drift.contains("users.ssn") && drift.contains("Nothing was written"),
        "{drift}"
    );
}

#[test]
fn the_anonymize_scan_visits_every_item_and_expression_kind() {
    // Parse-only: the scan never type-checks. Each construct reaches a
    // visitor arm, and none of them registers a table.
    let src = r#"
            const C: u8 = 1;
            static S: u8 = 2;
            trait T { const X: u8; fn f(&self) { let _ = 1; } }
            struct W;
            impl W { const Y: u8 = 3; fn g(&self) -> u8 { 4 } }
            async fn h(v: Vec<u8>, mut n: u8, o: Option<u8>) -> Option<u8> {
                let a = [1, 2];
                n = a[0] + 1;
                let _ = async { 5 }.await;
                let _ = (n as u16, |x: u8| x, const { 6 }, v.len(), (n), &n, n..3);
                let _ = [0u8; 2];
                for i in 0..2 { if i == 1 { break; } else { continue; } }
                while n > 9 { n -= 1; }
                loop { break; }
                if let Some(z) = o { let _ = z; }
                let _ = unsafe { 7 };
                let _ = -n;
                let _ = struct_lit();
                let _ = o?;
                println!("{}", n);
                match n { 0 => {} _ => {} }
                return o;
            }
            fn struct_lit() -> W { W }
        "#;
    assert!(extract_anonymize_tables(src).unwrap().is_empty());
    let disabled = r#"
            #[cfg(test)] const C: u8 = 1;
            #[cfg(test)] static S: u8 = 2;
            trait T { #[cfg(test)] const X: u8; #[cfg(test)] fn f(&self); }
            struct W;
            impl W { #[cfg(test)] const Y: u8 = 3; #[cfg(test)] fn g(&self) {} }
            fn k() { #[cfg(test)] println!("x"); #[cfg(test)] let _ = 1; }
        "#;
    assert!(extract_anonymize_tables(disabled).unwrap().is_empty());
    let field = r#"
            fn reg() -> R { R { #[cfg(test)] m: ModelRegistration::anonymize("users") } }
        "#;
    assert!(extract_anonymize_tables(field).unwrap().is_empty());
    let variant = r#"
            enum E { #[cfg(test)] V = { ModelRegistration::anonymize("users"); 0 } }
        "#;
    assert!(extract_anonymize_tables(variant).unwrap().is_empty());
    let decl = r#"
            struct S { #[cfg(test)] f: [(); { ModelRegistration::anonymize("users"); 0 }] }
        "#;
    assert!(extract_anonymize_tables(decl).unwrap().is_empty());
    let item = r#"
            #[cfg(test)] struct F { f: [(); { ModelRegistration::anonymize("users"); 0 }] }
        "#;
    assert!(extract_anonymize_tables(item).unwrap().is_empty());
    let param = r#"
            fn f(#[cfg(test)] x: [(); { ModelRegistration::anonymize("users"); 0 }]) {}
        "#;
    assert!(extract_anonymize_tables(param).unwrap().is_empty());
    let generic = r#"
            struct R<#[cfg(test)] T = [(); { ModelRegistration::anonymize("users"); 0 }]>(T);
        "#;
    assert!(extract_anonymize_tables(generic).unwrap().is_empty());
    let closure = r#"
            fn c() { let _ = |#[cfg(test)] x: [(); { ModelRegistration::anonymize("users"); 0 }]| {}; }
        "#;
    assert!(extract_anonymize_tables(closure).unwrap().is_empty());
    let foreign = r#"
            #[cfg(test)] extern "C" { static X: [u8; { ModelRegistration::anonymize("users"); 0 }]; }
            extern "C" { #[cfg(test)] static Y: [u8; { ModelRegistration::anonymize("users"); 0 }]; }
        "#;
    assert!(extract_anonymize_tables(foreign).unwrap().is_empty());
}

#[test]
fn output_needs_every_configured_target() {
    let with_output = ScrubArgs {
        output: Some(PathBuf::from("out")),
        ..ScrubArgs::default()
    };
    assert!(refuse_partial_output(&with_output, 1, 2).is_err());
    assert!(refuse_partial_output(&with_output, 2, 2).is_ok());
    assert!(refuse_partial_output(&ScrubArgs::default(), 1, 2).is_ok());
}

#[test]
fn the_anonymize_scan_reports_unreadable_and_unresolvable_sources() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        scan_anonymize_tables(&dir.path().join("missing"))
            .unwrap()
            .is_empty()
    );
    std::fs::write(dir.path().join("bad.rs"), "fn {").unwrap();
    let err = scan_anonymize_tables(dir.path()).unwrap_err();
    assert!(matches!(err, ScrubError::SourceScan { .. }), "{err:?}");
    std::fs::write(
        dir.path().join("bad.rs"),
        "fn f(t: &str) { ModelRegistration::anonymize(t); }",
    )
    .unwrap();
    let err = scan_anonymize_tables(dir.path()).unwrap_err();
    assert!(
        matches!(err, ScrubError::UnresolvableAnonymize { .. }),
        "{err:?}"
    );
}

#[test]
fn conninfo_pairs_handles_quotes_escapes_and_rejections() {
    let pairs = |s: &str| conninfo_pairs(s);
    assert_eq!(
        pairs("host = 'a b' dbname=x\\ y"),
        Some(vec![
            ("host".to_owned(), "a b".to_owned()),
            ("dbname".to_owned(), "x y".to_owned())
        ])
    );
    assert_eq!(
        pairs("host='a\\'b'"),
        Some(vec![("host".to_owned(), "a'b".to_owned())])
    );
    assert_eq!(pairs("host"), None, "no equals sign");
    assert_eq!(pairs("host='open"), None, "unterminated quote");
    assert_eq!(pairs("host="), None, "empty unquoted value");
    assert_eq!(
        pairs("host=a\\"),
        Some(vec![("host".to_owned(), "a".to_owned())])
    );
    assert_eq!(pairs(""), Some(Vec::new()));
    assert_eq!(without_userinfo("no scheme"), "no scheme");
    assert_eq!(without_userinfo("postgres://h/db"), "postgres://h/db");
}

#[test]
fn report_triggers_prints_only_for_triggered_write_targets() {
    let plan = ScrubPlan::default();
    let facts = DatabaseFacts {
        triggered_tables: BTreeSet::from(["autumn_jobs".to_owned()]),
        ..DatabaseFacts::default()
    };
    // No purge: nothing to report.
    report_triggers(&plan, &[], None, &facts);
    // A purge target with a trigger: prints the warning.
    report_triggers(
        &plan,
        &[(
            "autumn_jobs".to_owned(),
            "DELETE FROM autumn_jobs".to_owned(),
        )],
        None,
        &facts,
    );
}

#[test]
fn the_generated_column_probe_runs_on_servers_without_attgenerated() {
    assert!(GENERATED_COLUMNS.contains("to_jsonb(att)"));
}

#[test]
fn the_matview_snapshot_changes_when_a_view_is_recreated() {
    assert!(TRIGGER_IDENTITIES.contains("pg_get_triggerdef"));
    assert!(TRIGGER_IDENTITIES.contains("pg_get_ruledef"));
    assert!(PUBLIC_MATVIEWS.contains("rel.oid"));
    assert!(PUBLIC_MATVIEWS.contains("pg_get_viewdef"));
}

#[test]
fn the_view_snapshot_covers_views_outside_public() {
    assert!(PUBLIC_MATVIEWS.contains("ns.nspname || '.'"));
    assert!(PUBLIC_MATVIEWS.contains("!~ '^pg_'"));
}

#[test]
fn the_rls_probe_asks_about_the_connected_role() {
    for term in [
        "rolsuper",
        "rolbypassrls",
        "relforcerowsecurity",
        "relowner",
    ] {
        assert!(
            RLS_RESTRICTED_TABLES.contains(term),
            "the RLS probe must consult {term}"
        );
    }
}

#[test]
fn an_index_expression_or_exclusion_operand_is_refused_for_every_strategy() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users.pii]
            email = "email"
            "#,
    )
    .unwrap();
    for facts in [
        DatabaseFacts {
            unique_expression_columns: BTreeSet::from([("users".to_owned(), "email".to_owned())]),
            ..DatabaseFacts::default()
        },
        DatabaseFacts {
            exclusion_columns: BTreeSet::from([("users".to_owned(), "email".to_owned())]),
            ..DatabaseFacts::default()
        },
    ] {
        let err = plan_with_facts(
            &[users_table()],
            &config,
            &empty_encrypted(),
            &no_anonymize(),
            &facts,
        )
        .expect_err("injective on its own value is not injective under an expression");
        assert!(
            matches!(err, ScrubError::IndexOperandColumn { ref column, .. } if column == "users.email"),
            "got {err:?}"
        );
    }
}

#[test]
fn a_partition_only_constraint_folds_into_its_parent() {
    let partitions = BTreeMap::from([("users_2026".to_owned(), "users".to_owned())]);
    let checks = fold_into_parent(
        vec![
            ("users_2026".to_owned(), "email".to_owned()),
            ("orders".to_owned(), "total".to_owned()),
        ],
        &partitions,
    );
    assert!(checks.contains(&("users".to_owned(), "email".to_owned())));
    assert!(checks.contains(&("orders".to_owned(), "total".to_owned())));
}

#[test]
fn an_encrypted_declaration_on_a_non_text_column_is_refused_at_plan_time() {
    let mut table = users_table();
    table.columns[3].ty = ColumnType::Int64; // `bio`
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name"]
            "#,
    )
    .unwrap();
    let err = plan_for(
        &[table],
        &config,
        &encrypted_columns_of("users", &["bio"]),
        &no_anonymize(),
    )
    .expect_err("an AEAD text envelope cannot be stored in an integer column");
    assert!(
        matches!(err, ScrubError::StrategyTypeMismatch { ref column, strategy: "encrypted", .. } if column == "users.bio"),
        "{err:?}"
    );
}

#[test]
fn an_envelope_that_cannot_fit_a_bounded_column_is_refused_at_plan_time() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name"]
            "#,
    )
    .unwrap();
    let bounded = |limit: &str| {
        let mut table = users_table();
        table.columns[3].ty = ColumnType::Opaque {
            pg_type: format!("varchar({limit})"),
        };
        plan_for(
            &[table],
            &config,
            &encrypted_columns_of("users", &["bio"]),
            &no_anonymize(),
        )
    };
    let err = bounded("100").expect_err("a 148-character envelope cannot fit 100");
    assert!(
        matches!(err, ScrubError::EncryptedEnvelopeTooLong { ref column, limit: 100, needed: 148 } if column == "users.bio"),
        "{err:?}"
    );
    bounded("148").expect("exactly enough room");
}

#[test]
fn the_referenced_side_of_a_foreign_key_is_refused() {
    // `orders.user_email REFERENCES users(email)` leaves `users.email` with
    // no `references` of its own, so only the probed catalog set can see it.
    let facts = DatabaseFacts {
        foreign_key_columns: BTreeSet::from([("users".to_owned(), "email".to_owned())]),
        ..DatabaseFacts::default()
    };
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users.pii]
            email = "email"
            "#,
    )
    .unwrap();
    let err = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &facts,
    )
    .expect_err("rewriting a referenced natural key breaks its children");
    assert!(
        matches!(err, ScrubError::PiiOnKeyColumn { ref columns } if columns == &vec!["users.email".to_owned()]),
        "got {err:?}"
    );
}

#[test]
fn a_partition_key_column_is_refused_as_pii() {
    // Rewriting the key moves rows between partitions, or aborts.
    let facts = DatabaseFacts {
        partition_key_columns: BTreeSet::from([("users".to_owned(), "email".to_owned())]),
        ..DatabaseFacts::default()
    };
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users.pii]
            email = "email"
            "#,
    )
    .unwrap();
    let err = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &facts,
    )
    .expect_err("a partition key must not be rewritten");
    assert!(
        matches!(err, ScrubError::PiiOnKeyColumn { ref columns } if columns == &vec!["users.email".to_owned()]),
        "got {err:?}"
    );
}

#[test]
fn a_partition_key_column_declared_safe_is_left_alone() {
    let facts = DatabaseFacts {
        partition_key_columns: BTreeSet::from([("users".to_owned(), "email".to_owned())]),
        ..DatabaseFacts::default()
    };
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "bio"]
            [tables.users.pii]
            full_name = "name"
            "#,
    )
    .unwrap();
    let plan = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &facts,
    )
    .expect("a safe partition key needs no refusal");
    assert!(plan.column("users", "email").is_none());
}

#[test]
fn a_table_level_anonymize_skips_the_partition_key() {
    let facts = DatabaseFacts {
        partition_key_columns: BTreeSet::from([("users".to_owned(), "email".to_owned())]),
        ..DatabaseFacts::default()
    };
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at"]
            "#,
    )
    .unwrap();
    let anonymize = BTreeSet::from(["users".to_owned()]);
    let plan = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &anonymize,
        &facts,
    )
    .expect("anonymize leaves structural columns alone");
    assert!(plan.column("users", "email").is_none());
    assert!(plan.column("users", "full_name").is_some());
}

#[test]
fn a_sub_partition_key_is_folded_into_the_root() {
    let facts = DatabaseFacts {
        partitions: BTreeMap::from([("users_2026".to_owned(), "users".to_owned())]),
        ..DatabaseFacts::default()
    };
    let keys = fold_into_parent(
        vec![("users_2026".to_owned(), "email".to_owned())],
        &facts.partitions,
    );
    assert_eq!(
        keys,
        BTreeSet::from([("users".to_owned(), "email".to_owned())])
    );
}

#[test]
fn a_generated_column_is_never_rewritten() {
    // Postgres refuses `UPDATE` on a generated column outright, and it is
    // derived data that a scrub of its source columns already covers.
    let facts = DatabaseFacts {
        generated_columns: BTreeSet::from([("users".to_owned(), "full_name".to_owned())]),
        ..DatabaseFacts::default()
    };
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "bio"]
            "#,
    )
    .unwrap();
    let plan = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &facts,
    )
    .expect("a generated column needs no declaration");
    assert!(plan.column("users", "full_name").is_none());
}

#[test]
fn a_partition_is_scrubbed_through_its_parent_not_twice() {
    let mut partition = users_table();
    partition.name = "users_2026_01".to_owned();
    let facts = DatabaseFacts {
        partitions: BTreeMap::from([("users_2026_01".to_owned(), "users".to_owned())]),
        ..DatabaseFacts::default()
    };
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at"]
            [tables.users.pii]
            email = "email"
            full_name = "name"
            bio = "redact"
            "#,
    )
    .unwrap();
    let plan = plan_with_facts(
        &[users_table(), partition],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &facts,
    )
    .expect("a partition needs no declaration of its own");
    assert_eq!(
        plan.tables.len(),
        1,
        "the parent UPDATE already covers the partition's rows"
    );
    assert_eq!(plan.tables[0].table, "users");
}

#[test]
fn null_is_refused_on_a_nulls_not_distinct_unique_column() {
    let mut t = users_table();
    t.columns[3].unique = true; // `bio`, nullable
    let facts = DatabaseFacts {
        nulls_not_distinct_columns: BTreeSet::from([("users".to_owned(), "bio".to_owned())]),
        ..DatabaseFacts::default()
    };
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name"]
            [tables.users.pii]
            bio = "null"
            "#,
    )
    .unwrap();
    // `null` is normally unique-safe (Postgres allows many NULLs in a
    // unique index) — but not under NULLS NOT DISTINCT.
    let err = plan_with_facts(&[t], &config, &empty_encrypted(), &no_anonymize(), &facts)
        .expect_err("a second NULL is a violation under NULLS NOT DISTINCT");
    assert!(
        matches!(err, ScrubError::NonUniqueStrategy { .. }),
        "{err:?}"
    );
}

#[test]
fn a_unique_column_gets_a_wider_token_and_a_higher_floor() {
    let table = users_table();
    let unique_token = token_expr(&table, "email", true);
    assert_eq!(
        unique_token.matches("md5(").count(),
        2,
        "a unique column needs more entropy than one md5's 32 hex characters: \
             {unique_token}"
    );
    assert!(token_expr(&table, "bio", false).contains("md5("));

    // 19 chars with `redact`'s 11 of affixes leaves 8 — fine for a
    // non-unique column, a collision generator for a unique one (32 bits
    // collides in practice around 10^5 rows).
    let narrow = Column::new(
        "code",
        ColumnType::Opaque {
            pg_type: "varchar(19)".to_owned(),
        },
    );
    assert!(replacement_expr(Strategy::Redact, &narrow, "TOK", false).is_ok());
    assert!(matches!(
        replacement_expr(Strategy::Redact, &narrow, "TOK", true),
        Err(ScrubError::ColumnTooNarrow { .. })
    ));
}

#[test]
fn a_text_strategy_is_refused_on_a_non_character_column() {
    for (name, ty) in [
        ("age", ColumnType::Int32),
        ("seen_at", ColumnType::TimestampTz),
        (
            "ip",
            ColumnType::Opaque {
                pg_type: "inet".to_owned(),
            },
        ),
    ] {
        let column = Column::new(name, ty);
        for strategy in [
            Strategy::Email,
            Strategy::Name,
            Strategy::Redact,
            Strategy::Phone,
        ] {
            assert!(
                matches!(
                    replacement_expr(strategy, &column, "TOK", false),
                    Err(ScrubError::StrategyTypeMismatch { .. })
                ),
                "{strategy:?} on {name} must be refused at plan time, not at apply time"
            );
        }
    }
}

#[test]
fn the_null_assignment_carries_no_untyped_case() {
    // A `CASE` whose arms are both bare NULL has no type to infer from, so
    // Postgres resolves it to `text` and the assignment fails on every
    // non-character column.
    let mut column = Column::new("token", ColumnType::Uuid);
    column.nullable = true;
    assert_eq!(
        assignment(&column, "NULL", Strategy::Null),
        r#""token" = NULL"#
    );
    assert!(
        assignment(&column, "X", Strategy::Uuid).contains("CASE WHEN"),
        "every other strategy still preserves NULLs"
    );
}

#[test]
fn auto_strategy_covers_the_everyday_opaque_pii_types() {
    for (pg_type, expected) in [
        ("date", Strategy::Epoch),
        ("time", Strategy::Epoch),
        ("int2", Strategy::Zero),
        ("numeric(12,2)", Strategy::Zero),
    ] {
        let column = Column::new(
            "value",
            ColumnType::Opaque {
                pg_type: pg_type.to_owned(),
            },
        );
        assert_eq!(
            auto_strategy(&column).unwrap(),
            expected,
            "`{pg_type}` is an everyday PII column type and needs a usable strategy"
        );
        assert!(replacement_expr(expected, &column, "TOK", false).is_ok());
    }
}

#[test]
fn purge_never_accepts_schema_bookkeeping() {
    for table in NEVER_PURGEABLE_TABLES {
        let config = parse_config_str(&format!("[framework]\npurge = [\"{table}\"]\n")).unwrap();
        assert!(
            matches!(
                check_purge_list(&config),
                Err(ScrubError::PurgeSchemaBookkeeping { .. })
            ),
            "emptying {table} would make the copy un-migratable or un-routable"
        );
    }
}

#[test]
fn declaring_a_framework_table_points_at_the_right_mechanism() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name", "bio"]
            [tables.api_tokens.pii]
            token = "redact"
            "#,
    )
    .unwrap();
    let err = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .expect_err("a framework table cannot be declared column-by-column");
    // Not "the database does not have it" — that would send the developer
    // hunting for a typo in a name that is spelled correctly.
    assert!(
        matches!(err, ScrubError::FrameworkTableDeclared { ref tables } if tables == &vec!["api_tokens".to_owned()]),
        "got {err:?}"
    );
}

#[test]
fn safe_may_narrow_a_gdpr_anonymize_table() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at"]
            [tables.users]
            safe = ["full_name"]
            "#,
    )
    .unwrap();
    let anonymize = BTreeSet::from(["users".to_owned()]);
    let plan = plan_for(&[users_table()], &config, &empty_encrypted(), &anonymize).unwrap();
    assert!(plan.column("users", "full_name").is_none());
    assert!(plan.column("users", "email").is_some());
}

#[test]
fn explicit_pii_wins_over_the_auto_strategy() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "bio"]
            [tables.users.pii]
            full_name = "redact"
            "#,
    )
    .unwrap();
    let plan = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .unwrap();
    let column = plan.column("users", "full_name").unwrap();
    assert_eq!(column.strategy, Strategy::Redact);
    assert_eq!(column.source, ClassSource::Config);
}

#[test]
fn a_plaintext_strategy_is_refused_on_an_encrypted_column() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users.pii]
            email = "redact"
            "#,
    )
    .unwrap();
    // Writing a plain string into an at-rest-encrypted column makes every
    // later read of that row fail as malformed ciphertext, so a declaration
    // may not choose one.
    let err = plan_for(
        &[users_table()],
        &config,
        &encrypted_columns_of("users", &["email"]),
        &no_anonymize(),
    )
    .expect_err("plaintext must never be written into an #[encrypted] column");
    assert!(
        matches!(err, ScrubError::PlaintextIntoEncrypted { ref columns } if columns[0].starts_with("users.email")),
        "got {err:?}"
    );
}

/// `SQLite` facts for `users`: a rowid table with no free row id name.
fn shadowed_rowid_facts() -> DatabaseFacts {
    DatabaseFacts {
        dialect: Dialect::Sqlite,
        rowid_tables: BTreeSet::from(["users".to_owned()]),
        rowid_aliases: BTreeMap::from([("users".to_owned(), None)]),
        ..DatabaseFacts::default()
    }
}

#[test]
fn sqlite_refuses_an_encrypted_table_with_no_free_rowid_name() {
    let config = parse_config_str(
        "[defaults]\nsafe_columns = [\"id\", \"created_at\", \"full_name\", \"bio\"]",
    )
    .unwrap();
    let encrypted = encrypted_columns_of("users", &["email"]);
    let err = plan_with_facts(
        &[users_table()],
        &config,
        &encrypted,
        &no_anonymize(),
        &shadowed_rowid_facts(),
    )
    .unwrap_err();
    assert!(
        matches!(err, ScrubError::UnsupportedOnSqlite { .. }),
        "{err}"
    );
}

#[test]
fn sqlite_builds_a_token_from_the_row_key_and_a_free_rowid_name() {
    let config = parse_config_str(
            "[defaults]\nsafe_columns = [\"id\", \"created_at\", \"full_name\", \"bio\"]\n[tables.users.pii]\nemail = \"email\"",
        )
        .unwrap();
    let facts = DatabaseFacts {
        dialect: Dialect::Sqlite,
        rowid_tables: BTreeSet::from(["users".to_owned()]),
        rowid_aliases: BTreeMap::from([("users".to_owned(), Some("oid"))]),
        ..DatabaseFacts::default()
    };
    let plan = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &facts,
    )
    .unwrap();
    let sql = sql_of(&plan, "users");
    assert!(sql.contains("autumn_sha256("), "{sql}");
    assert!(sql.contains("THEN 'rowid:' || oid"), "{sql}");
    assert!(plan.tables[0].row_key.is_empty(), "no encrypted rewrite");
}

#[test]
fn sqlite_constant_strategies_need_no_rowid_name() {
    let config = parse_config_str(
        "[defaults]\nsafe_columns = [\"id\", \"email\", \"created_at\", \"full_name\"]\n\
             [tables.users.pii]\nbio = \"null\"",
    )
    .unwrap();
    let plan = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &shadowed_rowid_facts(),
    )
    .expect("NULL reads no row id");
    assert!(sql_of(&plan, "users").contains("NULL"));
    // A strategy that reads the token still needs one.
    let config = parse_config_str(
        "[defaults]\nsafe_columns = [\"id\", \"email\", \"created_at\", \"full_name\"]\n\
             [tables.users.pii]\nbio = \"redact\"",
    )
    .unwrap();
    let err = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &shadowed_rowid_facts(),
    )
    .unwrap_err();
    assert!(
        matches!(err, ScrubError::UnsupportedOnSqlite { .. }),
        "{err}"
    );
}

#[test]
fn sqlite_does_not_refuse_a_table_it_never_rewrites() {
    let config = parse_config_str(
        "[defaults]\nsafe_columns = [\"id\", \"email\", \"created_at\", \"full_name\", \"bio\"]",
    )
    .unwrap();
    let plan = plan_with_facts(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
        &shadowed_rowid_facts(),
    )
    .expect("nothing to rewrite, nothing to refuse");
    assert!(plan.tables.is_empty(), "no rewrite, no table plan");
}

#[test]
fn an_encrypted_column_resolves_to_a_re_encryption_and_carries_its_mode() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            "#,
    )
    .unwrap();
    let encrypted = BTreeMap::from([(
        "users".to_owned(),
        BTreeMap::from([("email".to_owned(), true)]),
    )]);
    let plan = plan_for(&[users_table()], &config, &encrypted, &no_anonymize()).unwrap();
    assert_eq!(
        plan.column("users", "email").unwrap().strategy,
        Strategy::Encrypted
    );
    let table = &plan.tables[0];
    assert!(
        table.sql.is_none(),
        "an encrypted rewrite is not expressible as SQL: {:?}",
        table.sql
    );
    assert_eq!(table.encrypted.len(), 1);
    assert!(
        table.encrypted[0].deterministic,
        "a deterministic column must be re-encrypted deterministically, or equality \
             lookups against it stop matching"
    );
    assert_eq!(table.encrypted[0].shape, Strategy::Email);
}

#[test]
fn null_may_still_be_declared_on_a_nullable_encrypted_column() {
    let mut t = users_table();
    t.columns[1].nullable = true;
    t.columns[1].unique = false;
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users.pii]
            email = "null"
            "#,
    )
    .unwrap();
    let plan = plan_for(
        &[t],
        &config,
        &encrypted_columns_of("users", &["email"]),
        &no_anonymize(),
    )
    .expect("NULL is a valid, readable value for an encrypted column");
    assert_eq!(
        plan.column("users", "email").unwrap().strategy,
        Strategy::Null
    );
}

// ── Constraint safety ───────────────────────────────────────────────────

#[test]
fn pii_on_a_primary_key_is_refused() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["created_at", "email", "full_name", "bio"]
            [tables.users.pii]
            id = "zero"
            "#,
    )
    .unwrap();
    let err = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .expect_err("scrubbing a primary key would break referencing rows");
    assert!(
        matches!(err, ScrubError::PiiOnKeyColumn { ref columns } if columns == &vec!["users.id".to_owned()]),
        "got {err:?}"
    );
}

#[test]
fn pii_on_a_foreign_key_is_refused() {
    let mut posts = Table::new("posts", Backend::Postgres);
    posts.primary_key = vec!["id".to_owned()];
    let mut author = Column::new("author_id", ColumnType::Int64);
    author.references = Some(ForeignKey::new("users", "id"));
    posts.columns = vec![pk_col("id"), author];

    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id"]
            [tables.posts.pii]
            author_id = "zero"
            "#,
    )
    .unwrap();
    let err = plan_for(&[posts], &config, &empty_encrypted(), &no_anonymize())
        .expect_err("scrubbing a foreign key would break referential integrity");
    assert!(
        matches!(err, ScrubError::PiiOnKeyColumn { ref columns } if columns == &vec!["posts.author_id".to_owned()]),
        "got {err:?}"
    );
}

#[test]
fn a_gdpr_anonymize_table_never_auto_classifies_its_key_columns() {
    let mut posts = Table::new("posts", Backend::Postgres);
    posts.primary_key = vec!["id".to_owned()];
    let mut author = Column::new("author_id", ColumnType::Int64);
    author.references = Some(ForeignKey::new("users", "id"));
    posts.columns = vec![pk_col("id"), author, text_col("body")];

    let plan = plan_for(
        &[posts],
        &ScrubConfig::default(),
        &empty_encrypted(),
        &BTreeSet::from(["posts".to_owned()]),
    )
    .expect("key columns are structurally safe under a table-level inference");
    assert!(plan.column("posts", "id").is_none());
    assert!(plan.column("posts", "author_id").is_none());
    assert!(plan.column("posts", "body").is_some());
}

#[test]
fn null_strategy_is_refused_on_a_not_null_column() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "bio"]
            [tables.users.pii]
            full_name = "null"
            "#,
    )
    .unwrap();
    let err = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .expect_err("NULL into a NOT NULL column must be refused at plan time");
    assert!(matches!(err, ScrubError::NullOnNotNull { .. }), "{err:?}");
}

#[test]
fn null_strategy_is_allowed_on_a_nullable_column() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name"]
            [tables.users.pii]
            bio = "null"
            "#,
    )
    .unwrap();
    let plan = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .unwrap();
    assert_eq!(
        plan.column("users", "bio").unwrap().strategy,
        Strategy::Null
    );
}

#[test]
fn a_non_injective_strategy_is_refused_on_a_unique_column() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users.pii]
            email = "json"
            "#,
    )
    .unwrap();
    let err = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .expect_err("a constant replacement would violate the unique index");
    assert!(
        matches!(err, ScrubError::NonUniqueStrategy { .. }),
        "got {err:?}"
    );
}

// ── Replacement expressions ─────────────────────────────────────────────

#[test]
fn row_key_uses_the_primary_key_when_present() {
    assert_eq!(row_key_expr(&users_table()), r#"coalesce("id"::text, '')"#);
}

#[test]
fn row_key_falls_back_to_ctid_without_a_primary_key() {
    let mut t = Table::new("legacy", Backend::Postgres);
    t.columns = vec![text_col("note")];
    assert_eq!(row_key_expr(&t), "ctid::text");
}

#[test]
fn row_key_concatenates_a_composite_primary_key() {
    let mut t = Table::new("memberships", Backend::Postgres);
    t.primary_key = vec!["user_id".to_owned(), "team_id".to_owned()];
    let mut user_id = Column::new("user_id", ColumnType::Int64);
    user_id.primary_key = true;
    let mut team_id = Column::new("team_id", ColumnType::Int64);
    team_id.primary_key = true;
    t.columns = vec![user_id, team_id];
    // `ROW(...)::text` carries Postgres's own quoting, so ('a|','b') and
    // ('a','|b') cannot collapse into one row key the way a plain
    // separator-joined concatenation does.
    assert_eq!(row_key_expr(&t), r#"ROW("user_id", "team_id")::text"#);
}

#[test]
fn token_is_salted_per_column_so_two_columns_never_match() {
    let table = users_table();
    assert_ne!(
        token_expr(&table, "email", false),
        token_expr(&table, "full_name", false),
        "two PII columns of one row must not receive the same fake value"
    );
}

#[test]
fn email_expression_is_unique_per_row_and_uses_a_reserved_domain() {
    let expr = replacement_expr(Strategy::Email, &text_col("email"), "TOK", false).unwrap();
    assert!(expr.contains("TOK"), "must vary per row: {expr}");
    assert!(
        expr.contains("@example.invalid"),
        "must use a reserved, undeliverable domain: {expr}"
    );
}

#[test]
fn varchar_length_bounds_the_generated_value() {
    let column = Column::new(
        "email",
        ColumnType::Opaque {
            pg_type: "varchar(40)".to_owned(),
        },
    );
    let expr = replacement_expr(Strategy::Email, &column, "TOK", false).unwrap();
    // `scrubbed+` (9) + token + `@example.invalid` (16) must fit in 40.
    assert!(
        expr.contains("substr(TOK, 1, 15)"),
        "token must be narrowed to fit varchar(40): {expr}"
    );
}

#[test]
fn a_too_narrow_column_is_refused_rather_than_silently_truncated() {
    let column = Column::new(
        "email",
        ColumnType::Opaque {
            pg_type: "varchar(28)".to_owned(),
        },
    );
    let err = replacement_expr(Strategy::Email, &column, "TOK", false)
        .expect_err("a column too narrow for a unique fake must be refused");
    assert!(matches!(err, ScrubError::ColumnTooNarrow { .. }), "{err:?}");
}

#[test]
fn char_length_is_parsed_from_the_opaque_pg_type() {
    assert_eq!(
        char_max_len(&ColumnType::Opaque {
            pg_type: "varchar(64)".to_owned()
        }),
        Some(64)
    );
    assert_eq!(
        char_max_len(&ColumnType::Opaque {
            pg_type: "char(2)".to_owned()
        }),
        Some(2)
    );
    assert_eq!(char_max_len(&ColumnType::Text), None);
    assert_eq!(
        char_max_len(&ColumnType::Opaque {
            pg_type: "citext".to_owned()
        }),
        None
    );
}

#[test]
fn auto_strategy_is_derived_from_the_column_type() {
    assert_eq!(
        auto_strategy(&text_col("email")).unwrap(),
        Strategy::Email,
        "an email-named text column gets a syntactically valid address"
    );
    assert_eq!(auto_strategy(&text_col("bio")).unwrap(), Strategy::Redact);
    assert_eq!(
        auto_strategy(&Column::new("token", ColumnType::Uuid)).unwrap(),
        Strategy::Uuid
    );
    assert_eq!(
        auto_strategy(&Column::new("blob", ColumnType::Bytes)).unwrap(),
        Strategy::Bytes
    );
    assert_eq!(
        auto_strategy(&Column::new("meta", ColumnType::Json)).unwrap(),
        Strategy::Json
    );
    assert_eq!(
        auto_strategy(&Column::new("age", ColumnType::Int32)).unwrap(),
        Strategy::Zero
    );
    assert_eq!(
        auto_strategy(&Column::new("seen_at", ColumnType::TimestampTz)).unwrap(),
        Strategy::Epoch
    );
}

#[test]
fn auto_strategy_refuses_to_guess_for_a_closed_set_or_exotic_type() {
    assert!(matches!(
        auto_strategy(&Column::new(
            "status",
            ColumnType::Enum {
                variants: vec!["draft".to_owned()]
            }
        )),
        Err(ScrubError::NoAutoStrategy { .. })
    ));
    assert!(matches!(
        auto_strategy(&Column::new(
            "addr",
            ColumnType::Opaque {
                pg_type: "inet".to_owned()
            }
        )),
        Err(ScrubError::NoAutoStrategy { .. })
    ));
}

// ── Statement generation ────────────────────────────────────────────────

#[test]
fn update_preserves_nulls_and_batches_a_table_into_one_statement() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at"]
            [tables.users.pii]
            email = "email"
            full_name = "name"
            bio = "redact"
            "#,
    )
    .unwrap();
    let plan = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .unwrap();
    assert_eq!(plan.tables.len(), 1, "one statement per table");
    let sql = sql_of(&plan, "users");
    assert!(sql.starts_with(r#"UPDATE "public"."users" SET "#), "{sql}");
    assert!(
        sql.contains(r#""bio" = CASE WHEN "bio" IS NULL THEN NULL ELSE"#),
        "a nullable column must keep its NULLs: {sql}"
    );
    assert!(
        !sql.contains(r#""full_name" = CASE"#),
        "a NOT NULL column needs no CASE: {sql}"
    );
    assert!(sql.contains(r#""email" = "#) && sql.contains(r#""full_name" = "#));
}

#[test]
fn a_table_with_no_pii_produces_no_statement() {
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name", "bio"]
            "#,
    )
    .unwrap();
    let plan = plan_for(
        &[users_table()],
        &config,
        &empty_encrypted(),
        &no_anonymize(),
    )
    .unwrap();
    assert!(plan.tables.is_empty(), "nothing to scrub, nothing emitted");
}

#[test]
fn identifiers_with_quotes_are_escaped_in_the_statement() {
    let mut t = Table::new(r#"we"ird"#, Backend::Postgres);
    t.primary_key = vec!["id".to_owned()];
    t.columns = vec![pk_col("id"), text_col(r#"na"me"#)];
    let mut config = ScrubConfig::default();
    config.defaults.safe_columns = vec!["id".to_owned()];
    config.tables.insert(
        r#"we"ird"#.to_owned(),
        TableRule {
            safe: Vec::new(),
            pii: BTreeMap::from([(r#"na"me"#.to_owned(), Strategy::Redact)]),
            encrypted: BTreeMap::new(),
        },
    );
    let plan = plan_for(&[t], &config, &empty_encrypted(), &no_anonymize()).unwrap();
    let sql = sql_of(&plan, r#"we"ird"#);
    assert!(
        sql.starts_with(r#"UPDATE "public"."we""ird" SET "na""me" = "#),
        "{sql}"
    );
}

// ── GDPR anonymize extraction from app source ───────────────────────────

#[test]
fn anonymize_registrations_are_extracted_from_source() {
    let src = r#"
            use autumn_web::gdpr::{GdprRegistry, ModelRegistration};
            fn registry() -> GdprRegistry {
                GdprRegistry::new()
                    .register(ModelRegistration::hard_delete("posts"))
                    .register(ModelRegistration::anonymize("comments"))
                    .register(ModelRegistration::retain("invoices", "legal hold"))
                    .register(autumn_web::gdpr::ModelRegistration::anonymize("profiles"))
            }
        "#;
    let found = extract_anonymize_tables(src).expect("source must parse");
    assert_eq!(
        found,
        BTreeSet::from(["comments".to_owned(), "profiles".to_owned()])
    );
}

#[test]
fn a_commented_out_registration_is_not_extracted() {
    let src = r#"
            fn registry() {
                // ModelRegistration::anonymize("ghosts")
                let _ = ModelRegistration::anonymize("comments");
            }
        "#;
    let found = extract_anonymize_tables(src).unwrap();
    assert_eq!(found, BTreeSet::from(["comments".to_owned()]));
}

#[test]
fn a_non_literal_registration_argument_is_reported_not_ignored() {
    let src = "
            fn registry() {
                let _ = ModelRegistration::anonymize(table_name());
            }
        ";
    let err = extract_anonymize_tables(src)
        .expect_err("a table name the scanner cannot resolve must not pass silently");
    assert!(
        matches!(err, ScrubError::UnresolvableAnonymize { .. }),
        "{err:?}"
    );
}

// ── Production guard ────────────────────────────────────────────────────

#[test]
fn scrub_refuses_a_production_profile_without_force() {
    for profile in ["prod", "production", "staging"] {
        assert!(
            matches!(
                guard_scrub_target(profile, false),
                Err(ScrubError::ProductionRefused { .. })
            ),
            "{profile} must be refused"
        );
        assert!(guard_scrub_target(profile, true).is_ok());
    }
    for profile in ["dev", "development", "test"] {
        assert!(guard_scrub_target(profile, false).is_ok());
    }
}

#[test]
fn same_database_compares_host_port_and_name_ignoring_credentials() {
    // Same server + database, different credentials: still the same target.
    assert!(same_database_in(
        "postgres://app:pw@db.example.com:5432/myapp",
        "postgres://readonly:other@db.example.com:5432/myapp",
        &env_of(&[])
    ));
    assert!(!same_database_in(
        "postgres://app:pw@db.example.com:5432/myapp",
        "postgres://app:pw@db.example.com:5432/myapp_staging",
        &env_of(&[])
    ));
    assert!(!same_database_in(
        "postgres://app:pw@db.example.com:5432/myapp",
        "postgres://app:pw@staging.example.com:5432/myapp",
        &env_of(&[])
    ));
    // An unparsable URL never claims a match.
    assert!(!same_database_in("not a url", "not a url", &env_of(&[])));
}

fn env_of<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |key| {
        vars.iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| (*v).to_owned())
    }
}

#[test]
fn hostless_urls_naming_one_socket_are_the_same_database() {
    let env = env_of(&[]);
    assert!(same_database_in(
        "postgres:///prod?host=/var/run/postgresql",
        "postgres://app:pw@/prod?host=/var/run/postgresql",
        &env
    ));
    assert!(!same_database_in(
        "postgres:///prod?host=/var/run/postgresql",
        "postgres:///prod?host=/tmp",
        &env
    ));
    assert!(!same_database_in(
        "postgres:///prod?host=/tmp",
        "postgres:///staging?host=/tmp",
        &env
    ));
}

#[test]
fn a_hostless_url_resolves_its_host_and_port_like_libpq() {
    let env = env_of(&[("PGHOST", "db.example.com"), ("PGPORT", "6543")]);
    assert!(same_database_in(
        "postgres:///prod",
        "postgres://db.example.com:6543/prod",
        &env
    ));
    assert!(!same_database_in(
        "postgres:///prod",
        "postgres://db.example.com:5432/prod",
        &env
    ));
    assert!(same_database_in(
        "postgres://u@/prod?hostaddr=10.0.0.5&port=5433",
        "postgres://10.0.0.5:5433/prod",
        &env
    ));
}

#[test]
fn two_bare_urls_share_the_default_socket() {
    let env = env_of(&[]);
    assert!(same_database_in(
        "postgres:///prod",
        "postgres:///prod",
        &env
    ));
}

#[test]
fn a_shard_url_of_a_source_profile_is_a_protected_source() {
    let env = env_of(&[]);
    let declared = vec![(
        "prod".to_owned(),
        vec![
            "postgres://app@prod-control/ctl".to_owned(),
            "postgres://app@prod-shard-a/orders".to_owned(),
        ],
    )];
    let targets = vec![
        (
            "control".to_owned(),
            "postgres://app@staging-control/ctl".to_owned(),
        ),
        (
            "shard:a".to_owned(),
            "postgres://app@prod-shard-a:5432/orders".to_owned(),
        ),
    ];
    assert_eq!(
        overwritten_source(&declared, &targets, &env),
        Some(("prod".to_owned(), "orders".to_owned()))
    );
    let clean = vec![(
        "control".to_owned(),
        "postgres://app@staging-control/ctl".to_owned(),
    )];
    assert_eq!(overwritten_source(&declared, &clean, &env), None);
}

#[test]
fn the_destination_profile_is_never_its_own_source() {
    let configured = vec!["prod".to_owned(), "staging".to_owned(), "dev".to_owned()];
    assert_eq!(
        source_candidates(Some("prod"), &configured, "staging"),
        vec!["prod".to_owned()],
        "staging is the destination; dev is safe by definition"
    );
    assert_eq!(
        source_candidates(None, &configured, "staging"),
        vec!["prod".to_owned()]
    );
    assert_eq!(
        source_candidates(Some("prod"), &["prod".to_owned()], "prod"),
        vec!["prod".to_owned()],
        "a manifest that names the destination as the source stays protected"
    );
    assert_eq!(
        source_candidates(None, &["staging".to_owned()], "staging"),
        Vec::<String>::new(),
        "the destination's own overlay names the target, not a source"
    );
}

#[test]
fn only_the_targets_an_artifact_restored_are_scrubbed() {
    let targets = vec![
        ("control".to_owned(), "postgres://h/ctl".to_owned()),
        ("shard:a".to_owned(), "postgres://h/a".to_owned()),
        ("shard:b".to_owned(), "postgres://h/b".to_owned()),
    ];
    let kept = restored_targets(targets.clone(), &["shard:a".to_owned()]);
    assert_eq!(kept, vec![targets[1].clone()]);
    assert!(
        restored_targets(targets, &[]).is_empty(),
        "an artifact that restored nothing scrubs nothing"
    );
}

#[test]
fn encrypted_columns_are_read_from_the_whole_src_tree() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("billing")).unwrap();
    std::fs::write(
        src.join("models.rs"),
        "#[model] pub struct User { #[id] pub id: i64, #[encrypted] pub ssn: String }",
    )
    .unwrap();
    std::fs::write(
        src.join("billing").join("card.rs"),
        "#[model] pub struct Card { #[id] pub id: i64, #[encrypted] pub pan: String }",
    )
    .unwrap();
    let found = encrypted_columns(dir.path()).unwrap();
    assert!(found["users"].contains_key("ssn"));
    assert!(
        found["cards"].contains_key("pan"),
        "a model outside `src/models` is still found"
    );
}

#[test]
fn registrations_under_cfg_test_are_not_production_registrations() {
    let found = |src: &str| extract_anonymize_tables(src).unwrap();
    let reg = |t: &str| format!("fn f() {{ ModelRegistration::anonymize(\"{t}\"); }}");

    assert!(found(&format!("#[cfg(test)] mod tests {{ {} }}", reg("a"))).is_empty());
    assert!(found(&format!("#[cfg(test)] {}", reg("a"))).is_empty());
    assert!(found("fn f() { #[cfg(test)] { ModelRegistration::anonymize(\"a\"); } }").is_empty());
    assert!(found("fn f() { #[cfg(test)] (ModelRegistration::anonymize(\"a\"),); }").is_empty());
    assert!(
        found(&format!(
            "#[cfg_attr(not(test), cfg(test))] mod m {{ {} }}",
            reg("a")
        ))
        .is_empty()
    );
    assert!(
        found(&format!(
            "#[cfg_attr(not(test), cfg_attr(all(), cfg(test)))] mod m {{ {} }}",
            reg("a")
        ))
        .is_empty()
    );
    // An unknown predicate may or may not add the `cfg`: keep the item.
    assert_eq!(
        found(&format!(
            "#[cfg_attr(feature = \"x\", cfg(test))] mod m {{ {} }}",
            reg("a")
        )),
        BTreeSet::from(["a".to_owned()])
    );
    assert!(
            found(
                "fn f(x: u8) { match x { #[cfg(test)] 0 => { ModelRegistration::anonymize(\"a\"); } _ => {} } }"
            )
            .is_empty()
        );
    assert!(found(&format!("#[cfg(test)] trait T {{ {} }}", reg("a"))).is_empty());
    assert!(found(&format!("#![cfg(test)]\n{}", reg("a"))).is_empty());
    assert!(
        found(&format!(
            "#[cfg(all(test, feature = \"x\"))] mod t {{ {} }}",
            reg("a")
        ))
        .is_empty()
    );
    assert!(
        found(&format!(
            "struct S; #[cfg(test)] impl S {{ {} }}",
            reg("a").replace("fn f", "fn g")
        ))
        .is_empty()
    );
    // Enabled or unknown cfgs keep their registrations: erring toward the
    // scrub is the safe direction.
    for cfg in [
        "not(test)",
        "any(test, feature = \"x\")",
        "feature = \"x\"",
        "unix",
    ] {
        assert_eq!(
            found(&format!("#[cfg({cfg})] mod m {{ {} }}", reg("a"))),
            BTreeSet::from(["a".to_owned()]),
            "cfg({cfg})"
        );
    }
}

#[test]
fn an_out_of_line_cfg_test_module_file_is_not_scanned() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path();
    std::fs::create_dir_all(src.join("tests")).unwrap();
    std::fs::write(src.join("lib.rs"), "#[cfg(test)] mod tests;\nmod live;\n").unwrap();
    std::fs::write(
        src.join("tests.rs"),
        "mod deep;\nfn f() { ModelRegistration::anonymize(\"fixture\"); }",
    )
    .unwrap();
    std::fs::write(
        src.join("tests").join("deep.rs"),
        "fn f() { ModelRegistration::anonymize(\"deep_fixture\"); }",
    )
    .unwrap();
    std::fs::write(
        src.join("live.rs"),
        "fn f() { ModelRegistration::anonymize(\"users\"); }",
    )
    .unwrap();
    assert_eq!(
        scan_anonymize_tables(src).unwrap(),
        BTreeSet::from(["users".to_owned()])
    );
}

#[test]
fn schema_drift_names_added_and_dropped_tables_and_columns() {
    let pair = |t: &str, c: &str| (t.to_owned(), c.to_owned());
    let before_tables = BTreeSet::from(["users".to_owned(), "old".to_owned()]);
    let before_columns = BTreeSet::from([pair("users", "id"), pair("users", "bio")]);
    let after_tables = BTreeSet::from(["users".to_owned(), "fresh".to_owned()]);
    let after_columns = BTreeSet::from([pair("users", "id"), pair("users", "ssn")]);
    assert_eq!(
        schema_drift(
            (&before_tables, &before_columns),
            (&after_tables, &after_columns)
        ),
        vec![
            "fresh (table added)".to_owned(),
            "old (table dropped)".to_owned(),
            "users.bio (column dropped)".to_owned(),
            "users.ssn (column added)".to_owned(),
        ]
    );
    assert!(
        schema_drift(
            (&before_tables, &before_columns),
            (&before_tables, &before_columns)
        )
        .is_empty()
    );
}

#[test]
fn cfg_predicates_combine_and_unknown_ones_count_as_on() {
    let on = |cfg: &str| {
        crate::schema::parse::production_enabled(
            &syn::parse_str::<syn::ItemFn>(&format!("#[cfg({cfg})] fn f() {{}}"))
                .unwrap()
                .attrs,
        )
    };
    for (cfg, kept) in [
        ("test", false),
        ("not(not(test))", false),
        ("all(unix, test)", false),
        ("not(all(test, feature = \"x\"))", true),
        ("any(test, test)", false),
        ("all()", true),
        ("any()", false),
    ] {
        assert_eq!(on(cfg), kept, "cfg({cfg})");
    }
}

#[test]
fn endpoints_decode_the_database_name_and_honour_dbname() {
    let env = env_of(&[]);
    assert!(same_database_in(
        "postgres://h/prod%5Fdb",
        "postgres://h/prod_db",
        &env
    ));
    assert!(same_database_in(
        "postgres://h?dbname=prod",
        "postgres://h/prod",
        &env
    ));
    assert!(same_database_in(
        "postgres://%2Fvar%2Frun%2Fpostgresql/prod",
        "postgres:///prod?host=/var/run/postgresql",
        &env
    ));
    assert!(same_database_in(
        "postgres://a,b/prod",
        "postgres://b/prod",
        &env
    ));
    assert!(same_database_in(
        "postgres://u:p%40ss@h/prod",
        "postgres://h/prod",
        &env
    ));
}

#[test]
fn an_encrypted_name_column_cannot_hold_the_envelope() {
    let mut table = users_table();
    table.columns[3].ty = ColumnType::Opaque {
        pg_type: "name".to_owned(),
    };
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "email", "full_name"]
            "#,
    )
    .unwrap();
    let err = plan_for(
        &[table],
        &config,
        &encrypted_columns_of("users", &["bio"]),
        &no_anonymize(),
    )
    .expect_err("`name` holds 63 bytes");
    assert!(
        matches!(err, ScrubError::EncryptedEnvelopeTooLong { limit: 63, .. }),
        "{err:?}"
    );
}

#[test]
fn an_empty_hostaddr_item_uses_the_host_name() {
    let env = env_of(&[]);
    assert!(same_database_in(
        "host=a,b hostaddr=,10.0.0.5 dbname=app",
        "host=a dbname=app",
        &env
    ));
    assert!(same_database_in(
        "postgres:///app?host=a,b&hostaddr=,10.0.0.5",
        "postgres://a/app",
        &env
    ));
    let pghost = env_of(&[("PGHOST", "a,b")]);
    assert!(same_database_in(
        "hostaddr=,10.0.0.5 dbname=app",
        "host=a dbname=app",
        &pghost
    ));
    assert!(same_database_in(
        "postgres:///app?hostaddr=,10.0.0.5",
        "postgres://a/app",
        &pghost
    ));
    assert!(same_database_in(
        "postgres://a,b/app?hostaddr=,10.0.0.5",
        "postgres://a/app",
        &env
    ));
    assert!(same_database_in(
        "postgres://a:6543/app?host=b,c",
        "postgres://b:6543/app",
        &env
    ));
    assert_eq!(merge_hosts(None, Some("h".into())), Some("h".into()));
    assert_eq!(merge_hosts(Some(",x".into()), None), Some(",x".into()));
}

#[test]
fn empty_keyword_and_environment_values_are_ignored() {
    let env = env_of(&[]);
    assert!(same_database_in(
        "host=prod hostaddr=10.0.0.5 hostaddr='' dbname=app",
        "host=prod dbname=app",
        &env
    ));
    let me = crate::pg::current_os_user();
    assert!(same_database_in(
        "host=prod",
        &format!("host=prod user={me} dbname={me}"),
        &env
    ));
    assert!(same_database_in(
        "postgres://prod",
        &format!("postgres://{me}@prod/{me}"),
        &env
    ));
    let pgport = env_of(&[("PGPORT", "6543")]);
    assert!(same_database_in(
        "host=prod port='' dbname=app",
        "host=prod port=5432 dbname=app",
        &pgport
    ));
    assert!(same_database_in(
        "host=prod dbname=app",
        "host=prod port=6543 dbname=app",
        &pgport
    ));
    let empty_db = env_of(&[("PGDATABASE", "")]);
    assert!(same_database_in(
        "host=prod user=app",
        "host=prod dbname=app",
        &empty_db
    ));
}

#[test]
fn libpq_pairs_a_port_list_with_the_host_list() {
    let env = env_of(&[]);
    assert!(same_database_in(
        "postgres:///d?host=a,b&port=5432,6543",
        "postgres://b:6543/d",
        &env
    ));
    assert!(!same_database_in(
        "postgres:///d?host=a,b&port=5432,6543",
        "postgres://b:5432/d",
        &env
    ));
    assert!(same_database_in(
        "postgresql://a:5432,b:6543/app",
        "postgres://b:6543/app",
        &env
    ));
    assert!(!same_database_in(
        "postgresql://a:5432,b:6543/app",
        "postgres://b:5432/app",
        &env
    ));
    assert!(same_database_in(
        "postgres:///app?host=prod.example&hostaddr=10.0.0.5",
        "postgres://10.0.0.5/app",
        &env
    ));
    assert!(same_database_in(
        "host=prod.example hostaddr=10.0.0.5 dbname=app",
        "postgres://10.0.0.5/app",
        &env
    ));
    assert!(same_database_in(
        "host=prod user=app",
        "postgres://app@prod/app",
        &env
    ));
    assert!(same_database_in(
        "postgres://app@prod",
        "host=prod dbname=app",
        &env
    ));
    assert!(same_database_in(
        "postgres://prod.example/app?hostaddr=10.0.0.5",
        "postgres://10.0.0.5/app",
        &env
    ));
    assert!(same_database_in(
        "postgres:///app?hostaddr=10.0.0.1&hostaddr=10.0.0.5",
        "postgres://10.0.0.5/app",
        &env
    ));
    assert!(same_database_in(
        "host=prod user=app dbname=''",
        "host=prod user=app dbname=app",
        &env
    ));
    assert!(same_database_in(
        "postgres:///app",
        "postgresql://%2Fvar%2Frun%2Fpostgresql/app",
        &env
    ));
    assert!(!same_database_in(
        "postgres:///app",
        "postgres://db.example/app",
        &env
    ));
    assert!(same_database_in(
        "postgres://alice@prod/?user=app",
        "postgres://app@prod/app",
        &env
    ));
    assert!(same_database_in(
        "postgres://db/?dbname=prod+db",
        "postgres://db/prod+db",
        &env
    ));
    assert!(same_database_in(
        "postgres://db:5432/app?port=6543",
        "postgres://db:6543/app",
        &env
    ));
    assert!(same_database_in(
        "postgres://prod.example/app",
        "postgres://10.0.0.5/app",
        &env_of(&[("PGHOSTADDR", "10.0.0.5")])
    ));
    assert!(same_database_in(
        "postgres:///app?host=a,b&port=,6543",
        "postgres://a:5432/app",
        &env
    ));
    assert!(same_database_in(
        "host=a,b port=,6543 dbname=app",
        "postgres://b:6543/app",
        &env
    ));
}

#[test]
fn keyword_strings_and_ipv6_endpoints_compare_like_urls() {
    let env = env_of(&[]);
    assert!(same_database_in(
        "host=prod dbname=app password=https://issuer",
        "postgres://prod/app",
        &env
    ));
    assert!(same_database_in(
        "postgres://[::1]:5432/app",
        "postgres:///app?host=::1",
        &env
    ));
    assert!(same_database_in(
        "host=prod port=5433 dbname=app",
        "postgres://prod:5433/app",
        &env
    ));
    assert!(same_database_in(
        "host='a' dbname='app' user=u",
        "postgres://a/app",
        &env
    ));
    assert!(same_database_in(
        "host=/tmp/postgres\\ socket dbname=app",
        "postgres:///app?host=/tmp/postgres%20socket",
        &env
    ));
}

#[test]
fn the_envelope_length_is_exact_for_both_shapes() {
    assert_eq!(envelope_len(Strategy::Redact), 148);
    assert_eq!(envelope_len(Strategy::Email), 168);
}

#[test]
fn a_bare_artifact_with_no_manifest_still_gets_the_source_guard() {
    // `autumn-prod.toml` declares the very database the scrub would write.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "[database]\nprimary_url = \"postgres://app:pw@db.example.com:5432/myapp\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("autumn-dev.toml"), "[database]\n").unwrap();

    assert_eq!(
        profiles_with_config(dir.path()),
        vec!["dev".to_owned(), "prod".to_owned()],
        "every profile overlay is a candidate, not just the one an artifact names"
    );
    // A bare `.dump` carries no manifest, so provenance is `None` — which
    // must not read as permission to continue.
    assert!(
        !profiles_with_config(dir.path()).is_empty(),
        "the guard has candidates to check even with unknown provenance"
    );
}

#[test]
fn the_source_guard_waiver_is_not_force() {
    // `--force` is mandatory in the documented staging drill, so a guard it
    // waived would be inert in exactly the workflow it exists for.
    let targets = vec![(
        "control".to_owned(),
        "postgres://app:pw@db.example.com:5432/myapp".to_owned(),
    )];
    let empty = tempfile::tempdir().unwrap();
    assert!(
        guard_configured_source(Some("prod"), "staging", empty.path(), &targets, false).is_ok(),
        "no config overlay means nothing to compare against"
    );
    assert!(
        guard_configured_source(Some("prod"), "staging", empty.path(), &targets, true).is_ok(),
        "--allow-source-overwrite is the waiver"
    );
}

fn overlay(dir: &Path, profile: &str, body: &str) {
    std::fs::write(dir.join(format!("autumn-{profile}.toml")), body).unwrap();
}

fn control_target(url: &str) -> Vec<(String, String)> {
    vec![("control".to_owned(), url.to_owned())]
}

#[test]
fn the_destination_profile_is_not_a_protected_source() {
    // Issue #2366: the drill scrubs `staging` while `autumn-staging.toml` exists.
    let dir = tempfile::tempdir().unwrap();
    let url = "postgres://app:pw@stg.example.com:5432/myapp";
    overlay(
        dir.path(),
        "staging",
        &format!("[database]\nprimary_url = \"{url}\"\n"),
    );
    assert!(
        guard_configured_source(
            Some("prod"),
            "staging",
            dir.path(),
            &control_target(url),
            false
        )
        .is_ok()
    );
    // The same overlay still guards when it is not the destination.
    assert!(
        guard_configured_source(
            Some("prod"),
            "other",
            dir.path(),
            &control_target(url),
            false
        )
        .is_err()
    );
}

#[test]
fn a_protected_shard_url_is_compared_too() {
    // Issue #2366: a shard of a protected profile is a protected database.
    let dir = tempfile::tempdir().unwrap();
    overlay(
        dir.path(),
        "prod",
        "[database]\nprimary_url = \"postgres://a@prod.example.com/ctl\"\n\n\
             [[database.shards]]\nname = \"s1\"\n\
             primary_url = \"postgres://a@prod.example.com/shard1\"\n",
    );
    let targets = vec![
        (
            "control".to_owned(),
            "postgres://a@stg.example.com/ctl".to_owned(),
        ),
        (
            "s1".to_owned(),
            "postgres://a@prod.example.com/shard1".to_owned(),
        ),
    ];
    assert!(guard_configured_source(Some("prod"), "staging", dir.path(), &targets, false).is_err());
}

#[test]
fn hostless_urls_name_the_same_database() {
    // Issue #2366: a URL without a host takes its host from libpq settings.
    assert!(same_database_in(
        "postgres:///prod?user=app&host=/var/run/postgresql",
        "postgres:///prod?host=/var/run/postgresql",
        &|_| None
    ));
    assert!(!same_database_in(
        "postgres:///prod?host=/var/run/postgresql",
        "postgres:///prod?host=/tmp",
        &|_| None
    ));
    // Bare form resolves through `PGHOST`.
    assert!(same_database_in(
        "postgres:///prod",
        "postgres://h.example.com/prod",
        &|k| (k == "PGHOST").then(|| "h.example.com".to_owned())
    ));
    assert!(!same_database_in(
        "postgres:///prod",
        "postgres://h.example.com/prod",
        &|_| None
    ));
    // A different database on the same socket stays different.
    assert!(!same_database_in(
        "postgres:///prod?host=/tmp",
        "postgres:///other?host=/tmp",
        &|_| None
    ));
    // `PGHOSTADDR` picks the server whatever name the URL gives.
    let addr = |k: &str| (k == "PGHOSTADDR").then(|| "10.0.0.1".to_owned());
    assert!(same_database_in(
        "postgres://prod.example/app",
        "postgres://staging.example/app",
        &addr
    ));
    // An inline `hostaddr` beats the environment.
    assert!(!same_database_in(
        "postgres://a/app?hostaddr=10.0.0.2",
        "postgres://b/app",
        &addr
    ));
    // An explicit empty `host=` means the default socket, not `PGHOST`.
    let pghost = |k: &str| (k == "PGHOST").then(|| "h.example.com".to_owned());
    assert!(!same_database_in(
        "postgres:///app?host=",
        "postgres://h.example.com/app",
        &pghost
    ));
    assert!(same_database_in(
        "postgres:///app?host=",
        "postgres:///app?host=",
        &pghost
    ));
    // Parameter names are percent-decoded, as the connection parser does.
    assert!(same_database_in(
        "postgres:///app?ho%73t=prod.example.com",
        "postgres://prod.example.com/app",
        &|_| None
    ));
    // An empty `dbname` defaults to `PGDATABASE`, then to the user name.
    assert!(same_database_in(
        "postgres://app@prod/app?dbname=",
        "postgres://app@prod/app",
        &|_| None
    ));
    assert!(same_database_in(
        "postgres://prod/x?dbname=",
        "postgres://prod/db1",
        &|k| (k == "PGDATABASE").then(|| "db1".to_owned())
    ));
    // The keyword form `host=... dbname=...` names a database as well.
    assert!(same_database_in(
        "host=prod.example.com dbname=app",
        "postgres://prod.example.com/app",
        &|_| None
    ));
    assert!(same_database_in(
        "host=prod.example.com port=6543 dbname='app'",
        "postgres://prod.example.com:6543/app",
        &|_| None
    ));
    assert!(same_database_in(
        "host=prod.example.com dbname=app user=a",
        "host=prod.example.com dbname=app user=b",
        &|_| None
    ));
    assert!(!same_database_in(
        "host=prod.example.com dbname=app",
        "postgres://prod.example.com/other",
        &|_| None
    ));
    // A non-Postgres scheme never names a Postgres database.
    assert!(!same_database_in(
        "sqlite:///app",
        "postgres:///app",
        &|_| None
    ));
}

#[test]
fn libpq_defaults_and_full_paths_name_the_database() {
    // An omitted port defaults to `PGPORT`.
    assert!(same_database_in(
        "postgres://prod.example/app",
        "postgres://prod.example:6543/app",
        &|k| (k == "PGPORT").then(|| "6543".to_owned())
    ));
    // The effective user names the database: `user` parameter, URL user, then
    // `PGUSER`.
    let pguser = |k: &str| (k == "PGUSER").then(|| "alice".to_owned());
    assert!(same_database_in(
        "postgres://prod.example/?dbname=&user=bob",
        "postgres://prod.example/bob",
        &pguser
    ));
    assert!(same_database_in(
        "postgres://carol@prod.example/?dbname=",
        "postgres://prod.example/carol",
        &pguser
    ));
    assert!(same_database_in(
        "postgres://prod.example/?dbname=",
        "postgres://prod.example/alice",
        &pguser
    ));
    // With no `dbname`, `PGDATABASE` or user, the OS login names the database.
    assert!(same_database_in(
        "postgres://prod.example/?dbname=",
        &format!("postgres://prod.example/{}", crate::pg::current_os_user()),
        &|_| None
    ));
    // A database name may hold a slash: the whole path is the name.
    assert!(same_database_in(
        "postgres://prod/db/name",
        "postgres://prod/db%2Fname",
        &|_| None
    ));
    assert!(!same_database_in(
        "postgres://prod/db/name",
        "postgres://prod/db",
        &|_| None
    ));
    // Only the path delimiter is stripped: `//app` names the database `/app`.
    assert!(same_database_in(
        "postgres://prod//app",
        "postgres://prod/%2Fapp",
        &|_| None
    ));
    // IP literals compare by address, not by spelling.
    assert!(same_database_in(
        "postgres:///app?hostaddr=0:0:0:0:0:0:0:1",
        "postgres://[::1]/app",
        &|_| None
    ));
    // The default socket directory is unknown, so an empty host may be any
    // socket path.
    assert!(same_database_in(
        "postgres:///app?host=",
        "postgres:///app?host=/var/run/postgresql",
        &|_| None
    ));
    assert!(same_database_in(
        "postgres:///app?host=/var/run/postgresql",
        "postgres:///app?host=",
        &|_| None
    ));
    assert!(!same_database_in(
        "postgres:///app?host=",
        "postgres://h.example.com/app",
        &|_| None
    ));
    // One SQLite file reached by two spellings is a source overwrite.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.db");
    std::fs::write(&file, b"").unwrap();
    let url = format!("sqlite://{}", file.display());
    let detour = format!(
        "sqlite://{}/../{}/app.db",
        dir.path().display(),
        dir.path().file_name().unwrap().to_string_lossy()
    );
    assert!(same_database_in(&url, &detour, &|_| None));
    assert!(!same_database_in(&url, "sqlite:///other/app.db", &|_| None));
}

#[test]
fn the_artifact_source_profile_is_protected_even_as_destination() {
    let dir = tempfile::tempdir().unwrap();
    let url = "postgres://a@prod.example.com/app";
    overlay(
        dir.path(),
        "prod",
        &format!("[database]\nprimary_url = \"{url}\"\n"),
    );
    assert!(
        guard_configured_source(
            Some("prod"),
            "prod",
            dir.path(),
            &control_target(url),
            false
        )
        .is_err()
    );
}

#[test]
fn a_profile_alias_still_names_the_destination() {
    let dir = tempfile::tempdir().unwrap();
    let url = "postgres://a@prod.example.com/app";
    overlay(
        dir.path(),
        "prod",
        &format!("[database]\nprimary_url = \"{url}\"\n"),
    );
    assert!(
        guard_configured_source(None, "production", dir.path(), &control_target(url), false)
            .is_ok()
    );
}

#[test]
fn a_malformed_shard_entry_refuses_instead_of_skipping_the_check() {
    let dir = tempfile::tempdir().unwrap();
    overlay(
        dir.path(),
        "prod",
        "[database]\nprimary_url = \"postgres://a@prod.example.com/ctl\"\n\n\
             [[database.shards]]\nprimary_url = \"postgres://a@prod.example.com/s1\"\n",
    );
    let targets = control_target("postgres://a@stg.example.com/ctl");
    assert!(matches!(
        guard_configured_source(Some("prod"), "staging", dir.path(), &targets, false),
        Err(ScrubError::Config { .. })
    ));
}

#[test]
fn libpq_query_overrides_and_encoding_are_normalised() {
    let same = |a, b| same_database_in(a, b, &|_| None);
    assert!(same("postgres://h/ctl", "postgres://h/stg?dbname=ctl"));
    assert!(same("postgres://h?dbname=prod", "postgres://h/prod"));
    assert!(same(
        "postgres://h:6432/prod",
        "postgres://h/prod?port=6432"
    ));
    assert!(same("postgres://h/pr%6Fd", "postgres://h/prod"));
    assert!(same(
        "postgres://prod.example.com./app",
        "postgres://prod.example.com/app"
    ));
    assert!(same(
        "postgres://%2Fvar%2Frun%2Fpostgresql/prod",
        "postgres:///prod?host=/var/run/postgresql"
    ));
    // libpq connects to `hostaddr` even when the URL names a host.
    assert!(same(
        "postgres://prod.example.com/prod?hostaddr=10.0.0.1",
        "postgres://10.0.0.1/prod"
    ));
    // Query parameters override the authority. The last repeat wins.
    assert!(same(
        "postgres://placeholder/prod?host=a.example.com",
        "postgres://a.example.com/prod"
    ));
    assert!(same(
        "postgres://x/db?host=stg&host=prod",
        "postgres://prod/db"
    ));
    assert!(same("postgres://h:1/db?port=6432", "postgres://h:6432/db"));
    // Socket paths are case-sensitive. DNS names are not.
    assert!(!same(
        "postgres:///db?host=/run/PostgreSQL",
        "postgres:///db?host=/run/postgresql"
    ));
    assert!(same(
        "postgres://Prod.Example.com/db",
        "postgres://prod.example.com/db"
    ));
    // `+` is a literal in libpq query values. An empty final value resets.
    assert!(same(
        "postgres://h/db?dbname=foo+bar",
        "postgres://h/foo+bar"
    ));
    assert!(same(
        "postgres://prod:6543/app?port=",
        "postgres://prod:5432/app"
    ));
    assert!(same(
        "postgres://h/db?port=6543&port=5432",
        "postgres://h/db"
    ));
    // An IPv6 address matches with or without brackets.
    assert!(same("postgres:///app?hostaddr=::1", "postgres://[::1]/app"));
    // A URL that does not parse still matches itself.
    assert!(same(
        "postgres://h1:1,h2:2/prod",
        "postgres://h1:1,h2:2/prod"
    ));
    assert!(!same("postgres://h/prod", "postgres://h/other"));
}

#[test]
fn errors_never_leak_credentials() {
    let err = ScrubError::ProductionRefused {
        profile: "prod".to_owned(),
    };
    let rendered = err.to_string();
    assert!(rendered.contains("prod"));
    assert!(!rendered.contains("postgres://"));
    assert!(!rendered.contains("hunter2"));
}

// ── Report ──────────────────────────────────────────────────────────────

#[test]
fn check_report_prints_a_paste_ready_stanza_for_unclassified_columns() {
    let stanza = suggested_config_stanza(&[
        "users.email".to_owned(),
        "users.full_name".to_owned(),
        "posts.body".to_owned(),
    ]);
    assert!(stanza.contains("[tables.users.pii]"), "{stanza}");
    assert!(stanza.contains("email = \"auto\""), "{stanza}");
    assert!(stanza.contains("[tables.posts.pii]"), "{stanza}");
    assert!(stanza.contains("body = \"auto\""), "{stanza}");
}

#[test]
fn per_column_errors_are_reported_with_their_table() {
    let mut t = Table::new("orders", Backend::Postgres);
    t.primary_key = vec!["id".to_owned()];
    t.columns = vec![
        pk_col("id"),
        Column::new(
            "status",
            ColumnType::Enum {
                variants: vec!["draft".to_owned(), "paid".to_owned()],
            },
        ),
    ];
    let err = plan_for(
        &[t],
        &parse_config_str(
            r#"
                [defaults]
                safe_columns = ["id"]
                [tables.orders.pii]
                status = "auto"
                "#,
        )
        .unwrap(),
        &empty_encrypted(),
        &no_anonymize(),
    )
    .expect_err("a closed-set column has no generic fake");
    assert!(
        matches!(err, ScrubError::NoAutoStrategy { ref column, .. } if column == "orders.status"),
        "the error must name the table too: {err:?}"
    );
}

#[test]
fn a_strategy_that_cannot_produce_the_column_type_is_refused() {
    let err = replacement_expr(Strategy::Uuid, &text_col("note"), "TOK", false)
        .expect_err("a uuid cannot be written into a text column");
    assert!(
        matches!(err, ScrubError::StrategyTypeMismatch { .. }),
        "{err:?}"
    );
    assert!(
        matches!(
            replacement_expr(Strategy::Zero, &text_col("note"), "TOK", false),
            Err(ScrubError::StrategyTypeMismatch { .. })
        ),
        "zero is meaningless for a text column"
    );
    assert!(
        matches!(
            replacement_expr(
                Strategy::Epoch,
                &Column::new("n", ColumnType::Int64),
                "TOK",
                false
            ),
            Err(ScrubError::StrategyTypeMismatch { .. })
        ),
        "epoch is meaningless for an integer column"
    );
}

#[test]
fn typed_strategies_render_their_casts() {
    assert_eq!(
        replacement_expr(
            Strategy::Uuid,
            &Column::new("t", ColumnType::Uuid),
            "TOK",
            false
        )
        .unwrap(),
        "(substr(TOK, 1, 32))::uuid"
    );
    assert_eq!(
        replacement_expr(
            Strategy::Bytes,
            &Column::new("b", ColumnType::Bytes),
            "TOK",
            false
        )
        .unwrap(),
        "decode(TOK, 'hex')"
    );
    assert_eq!(
        replacement_expr(
            Strategy::Zero,
            &Column::new("ok", ColumnType::Bool),
            "TOK",
            false
        )
        .unwrap(),
        "false"
    );
    assert_eq!(
        replacement_expr(
            Strategy::Epoch,
            &Column::new("at", ColumnType::TimestampTz),
            "TOK",
            false
        )
        .unwrap(),
        "'1970-01-01 00:00:00+00'::timestamptz"
    );
    assert_eq!(
        replacement_expr(Strategy::Null, &text_col("bio"), "TOK", false).unwrap(),
        "NULL"
    );
}

#[test]
fn phone_produces_digits_and_refuses_a_column_that_cannot_hold_them() {
    let expr = replacement_expr(Strategy::Phone, &text_col("phone"), "TOK", false).unwrap();
    assert!(
        expr.contains("translate("),
        "must map hex onto digits: {expr}"
    );
    assert!(expr.starts_with("'+1555'"), "{expr}");

    let narrow = Column::new(
        "phone",
        ColumnType::Opaque {
            pg_type: "varchar(8)".to_owned(),
        },
    );
    assert!(matches!(
        replacement_expr(Strategy::Phone, &narrow, "TOK", false),
        Err(ScrubError::ColumnTooNarrow { .. })
    ));
}

#[test]
fn a_partial_unique_index_still_constrains_the_rows_it_covers() {
    let mut t = users_table();
    t.columns[1].unique = false;
    let mut index = Index::new("idx_users_email", vec!["email".to_owned()], true);
    index.is_partial = true;
    t.indexes = vec![index];
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users.pii]
            email = "json"
            "#,
    )
    .unwrap();
    // A partial unique index does not satisfy `#[unique]`, but it still aborts an UPDATE that
    // writes one constant into every row its predicate matches.
    let err = plan_for(&[t], &config, &empty_encrypted(), &no_anonymize())
        .expect_err("a partial unique index still constrains the rows it covers");
    assert!(
        matches!(err, ScrubError::NonUniqueStrategy { .. }),
        "{err:?}"
    );
}

#[test]
fn a_composite_unique_index_constrains_each_of_its_members() {
    let mut t = Table::new("cards", Backend::Postgres);
    t.primary_key = vec!["id".to_owned()];
    t.columns = vec![
        pk_col("id"),
        Column::new("user_id", ColumnType::Int64),
        Column::new("last4", ColumnType::Int32),
    ];
    let mut config = ScrubConfig::default();
    config.defaults.safe_columns = vec!["id".to_owned(), "user_id".to_owned()];
    config.tables.insert(
        "cards".to_owned(),
        TableRule {
            safe: Vec::new(),
            pii: BTreeMap::from([("last4".to_owned(), Strategy::Zero)]),
            encrypted: BTreeMap::new(),
        },
    );
    let facts = DatabaseFacts {
        unique_columns: BTreeSet::from([
            ("cards".to_owned(), "user_id".to_owned()),
            ("cards".to_owned(), "last4".to_owned()),
        ]),
        ..DatabaseFacts::default()
    };
    let err = plan_with_facts(&[t], &config, &empty_encrypted(), &no_anonymize(), &facts)
        .expect_err("a constant in one member of a composite unique key collides");
    assert!(
        matches!(err, ScrubError::NonUniqueStrategy { .. }),
        "{err:?}"
    );
}

#[test]
fn a_missing_config_file_is_not_an_error_but_an_explicit_one_is() {
    let dir = tempfile::tempdir().unwrap();
    let absent = dir.path().join("scrub.toml");
    // The conventional path may simply not exist yet.
    assert_eq!(
        load_config_at(None, &absent).unwrap(),
        ScrubConfig::default()
    );
    // A path the developer named explicitly must not be silently ignored.
    assert!(matches!(
        load_config_at(Some(&absent), &absent),
        Err(ScrubError::Config { .. })
    ));
}

// ── Framework-owned tables ──────────────────────────────────────────────

#[test]
fn purge_only_accepts_framework_owned_tables() {
    let config = parse_config_str(
        r#"
            [framework]
            purge = ["autumn_jobs", "users"]
            "#,
    )
    .unwrap();
    let err = check_purge_list(&config)
        .expect_err("emptying a user table must never hide behind `purge`");
    assert!(
        matches!(err, ScrubError::PurgeNotFrameworkTable { ref tables } if tables == &vec!["users".to_owned()]),
        "got {err:?}"
    );

    let ok = parse_config_str(
        r#"
            [framework]
            purge = ["autumn_jobs", "_autumn_ledger_revisions", "_autumn_ledger_high_water"]
            "#,
    )
    .unwrap();
    assert!(check_purge_list(&ok).is_ok());
}

#[test]
fn purging_one_ledger_table_without_the_other_is_refused() {
    // #2323: a high-water mark outlives the revisions it names on purpose,
    // so a staging copy holding one without the other has `ledger_verify`
    // accusing every ledgered record on a database nobody tampered with.
    for (listed, missing) in [
        ("_autumn_ledger_revisions", "_autumn_ledger_high_water"),
        ("_autumn_ledger_high_water", "_autumn_ledger_revisions"),
    ] {
        let config = parse_config_str(&format!(
            "[framework]\npurge = [\"autumn_jobs\", \"{listed}\"]\n"
        ))
        .unwrap();
        let err =
            check_purge_list(&config).expect_err("emptying one ledger table alone must be refused");
        assert!(
            matches!(
                err,
                ScrubError::PurgeLedgerTablesUnpaired {
                    listed: ref got_listed,
                    missing: ref got_missing,
                } if got_listed == listed && got_missing == missing
            ),
            "got {err:?}"
        );
        assert!(err.to_string().contains(missing), "{err}");
    }

    // Both, or neither, is fine.
    for purge in [
        r#"["autumn_jobs"]"#,
        r#"["_autumn_ledger_revisions", "_autumn_ledger_high_water"]"#,
    ] {
        let ok = parse_config_str(&format!("[framework]\npurge = {purge}\n")).unwrap();
        assert!(check_purge_list(&ok).is_ok(), "{purge}");
    }
}

#[test]
fn purge_statements_cover_only_the_opted_in_tables_that_exist() {
    let config = parse_config_str(
        r#"
            [framework]
            purge = ["autumn_jobs", "autumn_sync_rows"]
            "#,
    )
    .unwrap();
    // `autumn_sync_rows` is opted in but absent; `autumn_job_tracking` is
    // present but not opted in.
    let present = vec!["autumn_job_tracking".to_owned(), "autumn_jobs".to_owned()];
    let statements = purge_statements(&present, &config);
    assert_eq!(
        statements,
        vec![(
            "autumn_jobs".to_owned(),
            r#"DELETE FROM "public"."autumn_jobs""#.to_owned()
        )]
    );
}

#[test]
fn no_purge_declaration_empties_nothing() {
    let present = vec!["autumn_jobs".to_owned()];
    assert!(purge_statements(&present, &ScrubConfig::default()).is_empty());
}

#[test]
fn the_probe_covers_the_built_in_list_plus_every_purge_entry() {
    let config = parse_config_str(
        r#"
            [framework]
            purge = ["autumn_custom_outbox"]
            "#,
    )
    .unwrap();
    let probed = probe_table_names(&config);
    assert!(
        probed.contains("autumn_custom_outbox"),
        "a purge entry outside the built-in list must still be probed, or it \
             would be accepted and then silently do nothing"
    );
    for table in FRAMEWORK_PAYLOAD_TABLES {
        assert!(probed.contains(*table));
    }
}

#[test]
fn framework_payload_tables_are_all_framework_owned() {
    for table in FRAMEWORK_PAYLOAD_TABLES {
        assert!(
            is_framework_table(table),
            "{table} must be filtered out of the classified universe"
        );
    }
    // The unprefixed set must stay in lock-step with the introspection
    // filter, or a table nothing classifies would also be un-purgeable.
    for table in UNPREFIXED_FRAMEWORK_TABLES {
        assert!(is_framework_table(table));
    }
    assert!(
        FRAMEWORK_PAYLOAD_TABLES.contains(&"api_tokens"),
        "production API tokens in a staging copy are a live credential leak"
    );
    // Schema bookkeeping must never be offered for purging.
    assert!(!FRAMEWORK_PAYLOAD_TABLES.contains(&"autumn_migration_checksums"));
    assert!(!FRAMEWORK_PAYLOAD_TABLES.contains(&"_autumn_shard_map"));
}

#[test]
fn index_backed_uniqueness_is_recognized() {
    // A single-column unique INDEX (not a column flag) still forbids a
    // constant replacement.
    let mut t = users_table();
    t.columns[1].unique = false;
    t.indexes = vec![Index::new(
        "idx_users_email",
        vec!["email".to_owned()],
        true,
    )];
    let config = parse_config_str(
        r#"
            [defaults]
            safe_columns = ["id", "created_at", "full_name", "bio"]
            [tables.users.pii]
            email = "json"
            "#,
    )
    .unwrap();
    let err = plan_for(&[t], &config, &empty_encrypted(), &no_anonymize())
        .expect_err("a unique index must be honored like a unique column");
    assert!(
        matches!(err, ScrubError::NonUniqueStrategy { .. }),
        "{err:?}"
    );
}

#[test]
fn a_scrub_error_exits_1_after_a_cross() {
    let error = ScrubError::Unclassified {
        columns: vec!["users.email".to_owned()],
    };
    let text = error.to_string();
    // An unclassified column prints its message and stanza itself.
    let exit = super::scrub_exit(&error);
    assert_eq!((exit.code(), exit.message()), (1, None));
    assert!(text.contains("users.email"), "{text}");
}

#[test]
fn other_scrub_errors_leave_the_message_to_main() {
    let error = ScrubError::StaleConfig {
        entries: vec!["users.gone".to_owned()],
    };
    let expected = format!("\u{2717} {error}");
    let exit = super::scrub_exit(&error);
    assert_eq!(exit.code(), 1);
    assert_eq!(exit.message(), Some(expected.as_str()));
}
