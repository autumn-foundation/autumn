//! The `psql` script that a dry run prints.

use crate::db::quote_literal;

use super::classify::ScrubPlan;
use super::facts::ServerEndpoint;
use super::replace::qualified_ident;
use super::sample;

/// The `psql` meta-command that moves the session to one target.
///
/// A bare `\connect dbname` reuses the host, port and user of the existing
/// connection, so on a fleet whose shards are the same database name on
/// different servers it silently keeps running against the first one — the
/// boundary would look like it switched and would not have.
///
/// The whole connection string is therefore passed as a conninfo, rather than
/// rebuilt from parts. Reconstruction is where this goes wrong: a query
/// parameter overrides the authority it duplicates (`?host=` beats the URL's
/// own host, as `pg::sanitize_db_url` exists to normalise), so an endpoint
/// assembled from `Url::host_str` and friends can name a database the run never
/// touches — and this string is the header on destructive SQL.
///
/// Only the password is removed. If it cannot be removed with certainty the
/// line is not emitted at all: a comment naming the target is a lesser failure
/// than a printed credential.
pub(super) fn psql_connect(label: &str, url: &str) -> Vec<String> {
    password_free_conninfo(url).map_or_else(
        || {
            // Unreachable: the dry run refuses such a target up front. `\quit` rather than a
            // warning, so a bypassed guard stops the paste instead of running this target's block
            // against the previous connection.
            vec![
                format!(
                    "\\echo '{label}: no printable connection string (keyword form) \
                     -- connect to this target yourself, then delete the \\quit below'"
                ),
                "\\quit".to_owned(),
            ]
        },
        |conninfo| {
            vec![
                // Unset these in the PASTING session: libpq reads `PGHOSTADDR` and `PGSERVICE` at
                // connect time, so they could reroute the `\connect` while `:HOST` still reports
                // the conninfo's host and the reconnect proof passes. Unsetting is safe because a
                // target naming `service=` or `hostaddr` is refused before printing.
                "\\setenv PGHOSTADDR".to_owned(),
                "\\setenv PGSERVICE".to_owned(),
                format!(
                    "\\connect -reuse-previous=off {}",
                    quote_psql_arg(&conninfo)
                ),
            ]
        },
    )
}

/// The host and port a conninfo STATES, or `None` where it leaves one to libpq.
///
/// A query pair wins over the authority it duplicates — `?host=` beats the URL's
/// own host, which is why `pg::sanitize_db_url` exists — so both are read and
/// the query is preferred, the same precedence libpq applies.
///
/// Only stated components are returned. A default is deliberately not guessed:
/// `PGPORT` can differ between the machine that planned the run and the one that
/// pastes the script, so asserting `5432` for an omitted port would refuse a
/// CORRECT paste. An omitted component also cannot be what distinguishes two
/// targets — libpq resolves it identically for both, so two conninfos that
/// differ only there are the same endpoint written twice.
/// Whether anything outside `host`/`port` can choose this target's endpoint.
///
/// `hostaddr` selects the endpoint independently of `host`, and psql reports no
/// variable for it, so a printed reconnect proof cannot pin it. It has more than
/// one source, and all of them were measured on `PostgreSQL` 16.13 reaching
/// 127.0.0.1 through a `host` that does not resolve:
///
/// - `hostaddr` in the conninfo itself;
/// - `PGHOSTADDR` in the environment;
/// - a service file, named by `service=` in the conninfo or by `PGSERVICE`,
///   which supplies `hostaddr` for an otherwise explicit URI.
///
/// A service file also cannot be read back reliably (`PGSERVICEFILE`, then
/// `~/.pg_service.conf`, then a build-time system path), so a target that uses
/// one is refused whether or not this run could find the file. See
/// `ScrubError::UnprintableHostaddrTarget`.
pub(super) fn endpoint_can_come_from_elsewhere(conninfo: &str) -> bool {
    if std::env::var("PGHOSTADDR").is_ok_and(|v| !v.is_empty())
        || std::env::var("PGSERVICE").is_ok_and(|v| !v.is_empty())
    {
        return true;
    }
    let Ok(parsed) = url::Url::parse(conninfo) else {
        return false;
    };
    crate::pg::parse_raw_query_pairs(parsed.query().unwrap_or(""))
        .into_iter()
        .any(|(key, value)| (key == "hostaddr" || key == "service") && !value.is_empty())
}

/// Whether the conninfo names more than one endpoint.
///
/// libpq picks a member per connection, so the run's sizing connection and the
/// session that pastes the script need not reach the same database. See
/// `ScrubError::UnprintableMultiHostTarget`.
pub(super) fn states_multiple_endpoints(conninfo: &str) -> bool {
    let (host, port) = stated_host_and_port(conninfo);
    let parts =
        |value: Option<String>| value.map_or(0, |v| v.split(',').filter(|p| !p.is_empty()).count());
    parts(host) > 1 || parts(port) > 1
}

pub(super) fn stated_host_and_port(conninfo: &str) -> (Option<String>, Option<String>) {
    let Ok(parsed) = url::Url::parse(conninfo) else {
        return (None, None);
    };
    let mut host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .map(str::to_owned);
    let mut port = parsed.port().map(|p| p.to_string());
    for (key, value) in crate::pg::parse_raw_query_pairs(parsed.query().unwrap_or("")) {
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "host" => host = Some(value),
            "port" => port = Some(value),
            _ => {}
        }
    }
    (host, port)
}

/// The psql-level proof that `\connect` actually moved the session, read from
/// psql's OWN connection variables rather than from anything the server reports.
///
/// The in-transaction guard below compares what the server says about itself,
/// and that is not the connection's identity. `inet_server_addr()` and
/// `inet_server_port()` are the address and port the SERVER accepted on, not the
/// endpoint the operator configured — measured through a forwarder, a session
/// connected to `127.0.0.1:15433` reports `127.0.0.1:5433`. So two servers
/// behind different forwards, or in separate container networks with the same
/// private address, report the same pair; add a physical clone's inherited
/// `system_identifier` and a container-local `data_directory` both answer
/// `/var/lib/postgresql/data` to, and every value that guard compares can match
/// on two different databases. (Two colliding networks are not something this
/// container can build, and I am not claiming to have run that half.)
///
/// psql's `:HOST`, `:PORT` and `:DBNAME` are connection-specific in the way the
/// server's answers are not: they describe the conninfo psql resolved, and a
/// failed `\connect` leaves them describing the PREVIOUS one. Measured on psql
/// 16.13 in an interactive session, where `ON_ERROR_STOP` is ignored and a
/// failed `\connect` keeps the old connection: before, `HOST=127.0.0.1
/// PORT=15433 DBNAME=postgres`; after a `\connect` to port 25433 failed,
/// unchanged — and `inet_server_port()` still answered for the old server.
/// A failed `\connect` sets no error flag to fence on instead: measured,
/// `:ERROR` is still unset afterwards and `LAST_ERROR_MESSAGE` is empty.
///
/// The comparison is `pg_catalog`-qualified so a `public.=` cannot answer it,
/// and the flag is cleared first so a `\gset` whose query fails leaves it false.
pub(super) fn psql_connection_terms(conninfo: &str, database: &str) -> String {
    let equals = |variable: &str, value: &str| {
        format!(
            ":'{variable}' OPERATOR(pg_catalog.=) {}",
            quote_literal(value)
        )
    };
    let database_is = equals("DBNAME", database);
    // A conninfo that states no host cannot be proved, so the proof is `false` and the block is
    // skipped. `password_free_conninfo` already refuses such a target; dropping the host term
    // instead would leave the database name alone against a physical clone that shares it.
    let (Some(host), port) = stated_host_and_port(conninfo) else {
        return "false".to_owned();
    };
    let hosts: Vec<&str> = host.split(',').filter(|part| !part.is_empty()).collect();
    let ports: Vec<&str> = port
        .as_deref()
        .map(|p| p.split(',').filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();
    if hosts.is_empty() {
        return "false".to_owned();
    }
    let any_host = || {
        hosts
            .iter()
            .map(|h| equals("HOST", h))
            .collect::<Vec<_>>()
            .join(" OR ")
    };
    // libpq pairs a multi-host list with a multi-port list positionally and broadcasts a single
    // port to every host, so host and port must match as a pair: `a:5433` is not an endpoint of
    // `host=a,b&port=5432,5433`.
    let endpoint = match (ports.len(), hosts.len()) {
        // Unreachable: a conninfo stating no port is refused before printing. Fail closed if
        // that refusal is ever relaxed.
        (0, _) => return "false".to_owned(),
        (1, _) => format!("({}) AND {}", any_host(), equals("PORT", ports[0])),
        (p, h) if p == h => hosts
            .iter()
            .zip(&ports)
            .map(|(host, port)| format!("({} AND {})", equals("HOST", host), equals("PORT", port)))
            .collect::<Vec<_>>()
            .join(" OR "),
        // libpq refuses a host/port count mismatch, so the run could not have connected either.
        _ => return "false".to_owned(),
    };
    format!("{database_is} AND ({endpoint})")
}

/// Those terms as the psql conditional each target's transaction opens with.
pub(super) fn psql_connection_assertion(conninfo: &str, database: &str) -> Vec<String> {
    vec![
        "\\set autumn_ok false".to_owned(),
        format!(
            "SELECT ({}) AS autumn_ok \\gset",
            psql_connection_terms(conninfo, database)
        ),
        "\\if :autumn_ok".to_owned(),
    ]
}

/// Abort the transaction unless the session is on the target this block is for.
///
/// `\connect` does NOT close the old connection when the new one fails. Measured
/// on psql 16.13: a failed `\connect -reuse-previous=off` prints "Previous
/// connection kept" and the session carries on against the PREVIOUS database, so
/// a pasted stream runs this target's `BEGIN` and its deletes against the
/// preceding one. `\set ON_ERROR_STOP on` does not help; measured, an
/// interactive session ignores it and keeps going. It is the likely case rather
/// than a remote one, because the printed conninfo has its password removed on
/// purpose: a password-authenticated target fails to connect exactly this way.
///
/// Identity is the whole endpoint, not the database name. A sharded fleet runs
/// the same name on every shard — the topology in docs/guide/sharding.md names
/// all three `app` — and measured on two clusters both holding `app`, a
/// name-only guard let shard1's block scrub shard0 from 200 users to 100 while
/// the shard it named went untouched.
///
/// Every value is asked of the target connection while planning, never parsed
/// out of its URL. libpq defaults an omitted database name to the user name,
/// which defaults to the OS user: deriving it meant reimplementing those rules,
/// and the version that tried simply emitted NO guard for a URI without one,
/// leaving 19 destructive statements unprotected.
///
/// Every call is `pg_catalog`-qualified, and the caller emits this after the
/// session pins. Unqualified, they are resolved by the pasting session's own
/// `search_path`: measured on a database configured `public, pg_catalog`, a
/// `public.current_database()` returning the intended name answered `app` while
/// `pg_catalog.current_database()` answered the truth, so the guard would have
/// consulted the shadow and passed.
///
/// `IS DISTINCT FROM` rather than `<>`, because address and port are both NULL
/// over a Unix socket and `NULL <> NULL` is NULL, which would let the guard pass
/// by failing to be false.
///
/// Printed and never executed: `execute` opens its own connection to a URL it
/// was given and cannot be on the wrong database.
pub(super) fn target_guard(endpoint: &ServerEndpoint) -> String {
    let literal =
        |value: Option<&String>| value.map_or_else(|| "NULL".to_owned(), |v| quote_literal(v));
    // `RAISE` substitutes bare `%` in argument order; it has no `%1$s` form.
    // Settings are read through `pg_settings`, as introspection read them: a restricted row is
    // omitted there, where `current_setting` would raise inside the guard.
    let setting = |parameter: &str| {
        format!(
            "coalesce((SELECT setting FROM pg_catalog.pg_settings WHERE name = {}), '')",
            quote_literal(parameter),
        )
    };
    let datadir = setting("data_directory");
    let sysid_call = "(SELECT system_identifier::text FROM pg_catalog.pg_control_system())";
    let body = format!(
        " BEGIN IF {mismatch} THEN \
         RAISE EXCEPTION {message}, {name}, {addr}, {port}, {sysid}, {server_port}, \
         {datadir_want}, \
         pg_catalog.current_database(), pg_catalog.inet_server_addr()::text, \
         pg_catalog.inet_server_port()::text, {sysid_seen}, \
         pg_catalog.current_setting('port'), {datadir_seen}; END IF; END ",
        mismatch = endpoint_mismatch(endpoint),
        // A discriminator the planning role could not read is reported as NULL, not queried:
        // `pg_control_system()` raises without EXECUTE, and that error would replace the
        // mismatch message.
        sysid_seen = if endpoint.system_identifier.is_some() {
            sysid_call.to_owned()
        } else {
            "NULL".to_owned()
        },
        datadir_seen = if endpoint.data_directory.is_some() {
            format!("nullif({datadir}, '')")
        } else {
            "NULL".to_owned()
        },
        name = quote_literal(&endpoint.database),
        addr = literal(endpoint.address.as_ref()),
        port = literal(endpoint.port.as_ref()),
        sysid = literal(endpoint.system_identifier.as_ref()),
        server_port = literal(endpoint.server_port.as_ref()),
        datadir_want = literal(endpoint.data_directory.as_ref()),
        message = quote_literal(
            "this block is for % at %:% (cluster %, port %, data directory %), but the \
             session is on % at %:% (cluster %, port %, data directory %) — the \
             \\connect above did not take effect (psql keeps the previous connection \
             when one fails)"
        ),
    );
    let tag = sample::dollar_tag(&body);
    format!("DO {tag}{body}{tag};")
}

/// Abort the transaction unless the pasting session fires the same triggers the
/// plan was built against.
///
/// `session_replication_role` decides which triggers fire: `origin` fires `O`
/// and `A`, `replica` fires `R` and `A`. The run REFUSES to plan from a
/// connection that is not `origin`, because `triggers_reaching` only ever
/// inspected the `O`/`A` set — but the printed script inherits whatever the
/// pasting session is in, and nothing in it said so. An operator already
/// connected to the right endpoint in `replica` can paste a block whose
/// `\connect` fails (the printed conninfo has its password removed on purpose),
/// keep that session, pass both the psql proof and the endpoint guard — every
/// value matches, it IS the right database — and then fire a replica-only
/// trigger on a table the final pass empties, copying `OLD` rows into one the
/// rewrites already scrubbed.
///
/// Asserted rather than pinned, exactly as the command refuses rather than
/// resets: `session_replication_role` is `SUSET`, so a `SET LOCAL` would fail
/// for the ordinary role this script is written for, and silently switching a
/// superuser out of a mode they chose is not this command's call.
pub(super) fn replication_role_assertion() -> String {
    let body = " BEGIN IF pg_catalog.current_setting('session_replication_role') <> 'origin' \
                 THEN RAISE EXCEPTION 'this block was planned against \
                 session_replication_role = origin, but this session is in % — a \
                 replica-only trigger fires here that the plan never inspected'\
                 , pg_catalog.current_setting('session_replication_role'); END IF; END "
        .to_owned();
    let tag = sample::dollar_tag(&body);
    format!("DO {tag}{body}{tag};")
}

/// The boolean that is TRUE when the session is NOT on the endpoint this block
/// was planned for.
///
/// Shared by the in-transaction guard and by the psql conditional that fences
/// the post-`COMMIT` compaction, so the two cannot come to disagree about what
/// counts as the right server.
pub(super) fn endpoint_mismatch(endpoint: &ServerEndpoint) -> String {
    let literal =
        |value: Option<&String>| value.map_or_else(|| "NULL".to_owned(), |v| quote_literal(v));
    // Address and port are compared even when `None`: NULL is the real answer over a Unix
    // socket, and pinning it stops a socket block running against a TCP endpoint.
    let mut terms = vec![
        format!(
            "pg_catalog.current_database() <> {}",
            quote_literal(&endpoint.database)
        ),
        format!(
            "pg_catalog.inet_server_addr()::text IS DISTINCT FROM {}",
            literal(endpoint.address.as_ref())
        ),
        format!(
            "pg_catalog.inet_server_port()::text IS DISTINCT FROM {}",
            literal(endpoint.port.as_ref())
        ),
        format!(
            "pg_catalog.current_setting('port') IS DISTINCT FROM {}",
            literal(endpoint.server_port.as_ref())
        ),
    ];
    // Here `None` means the planning role could not read the value; every server has both.
    // Comparing against it would refuse a correct paste, and `pg_control_system()` without
    // EXECUTE raises and aborts the transaction. The four terms above identify the endpoint.
    if let Some(sysid) = endpoint.system_identifier.as_ref() {
        terms.push(format!(
            "(SELECT system_identifier::text FROM pg_catalog.pg_control_system()) \
             IS DISTINCT FROM {}",
            quote_literal(sysid)
        ));
    }
    if let Some(datadir) = endpoint.data_directory.as_ref() {
        terms.push(format!(
            "nullif(coalesce((SELECT setting FROM pg_catalog.pg_settings \
             WHERE name = 'data_directory'), ''), '') IS DISTINCT FROM {}",
            quote_literal(datadir)
        ));
    }
    terms.join(" OR ")
}

/// The psql predicate that decides whether this target really scrubbed, read by
/// the compaction pass that runs after every target's `COMMIT`.
///
/// `VACUUM (FULL)` cannot run inside a transaction block, so the compaction is
/// the one part of a target's plan the in-transaction guard cannot cover — and
/// measured, that gap was reachable. When a `\connect` fails psql keeps the
/// previous connection; the guard aborts the transaction, every `DELETE` below
/// it is refused, and the printed `COMMIT` then turns that abort into a
/// `ROLLBACK` and clears the aborted state. On a `pg_basebackup` clone pasted
/// at its origin, all 64 destructive statements were refused and six
/// `VACUUM (FULL, ANALYZE)` statements then ran on the ORIGIN — each taking an
/// `ACCESS EXCLUSIVE` lock and rewriting the table.
///
/// So psql decides instead of the server. `\gset` reads the same predicate the
/// guard uses into `autumn_ok`, and the compaction pass `\if`s on it. Both
/// failure modes are closed, measured on psql 16.13: a false value prints
/// `query ignored`, and a `\gset` whose query ERRORED leaves the variable
/// unset, which `\if` reports as `Boolean expected` and still skips.
///
/// The `\if` itself is NOT emitted here. Compaction is printed after every
/// target's transaction rather than inside one, because that is where the
/// executor runs it; this leaves the flag for that pass to read.
///
/// The `search_path` pin is re-applied first because the run's own pins are
/// `SET LOCAL` — they belong to the transaction that just rolled back, so the
/// operators in this predicate would otherwise resolve through whatever the
/// pasting session's path happens to be.
pub(super) fn post_commit_fence(endpoint: &ServerEndpoint) -> Vec<String> {
    vec![
        // First: any query resets psql's `:ERROR`, so only here does it still describe the
        // `COMMIT`. `\set` executes nothing.
        "\\set autumn_commit_error :ERROR".to_owned(),
        "SET search_path = pg_catalog, public;".to_owned(),
        // False first, so a failing `\gset` leaves it false instead of carrying the previous
        // target's success forward.
        "\\set autumn_ok false".to_owned(),
        format!(
            "SELECT (:'autumn_scrubbed'::bool AND NOT :'autumn_commit_error'::bool \
             AND NOT ({})) AS autumn_ok \\gset",
            endpoint_mismatch(endpoint),
        ),
    ]
}

/// Connection-string keywords whose value is a credential, stripped before
/// printing.
///
/// A URI carries these two ways — `postgres://user:secret@host/db` and
/// `postgres://host/db?password=secret` — and the query form wins where both
/// appear, which `pg::sanitize_prefers_query_user_password_dbname_over_url_structure`
/// pins. Clearing only the userinfo therefore prints the effective password.
///
/// `oauth_client_secret` (Postgres 18) authenticates the same way a password
/// does, and the old two-keyword denylist printed it verbatim into `--dry-run`
/// output — the output that exists to be pasted and shared.
pub(super) const SECRET_KEYWORDS: [&str; 3] = ["password", "sslpassword", "oauth_client_secret"];

/// Connection-string keywords known to carry no credential.
///
/// An allowlist, not a denylist: this function's contract is credential-free
/// output, and a denylist fails open the day a Postgres release adds a
/// parameter nobody here has heard of — which is exactly how
/// `oauth_client_secret` arrived above. A keyword on neither list makes the
/// whole conninfo unprintable: the dry run refuses the target
/// (`UnprintableTarget`) rather than guessing about a parameter it cannot
/// vouch for. Dropping the unknown keyword instead would be the worse
/// failure — dropping `hostaddr` reconnects somewhere else, and dropping a
/// future credential parameter prints a conninfo that cannot do what the run
/// did.
///
/// Compared without case, because a URI query key is not normalised for us.
/// `passfile`, `sslcert` and friends name files, not secrets — printing the
/// path does not print the credential — so they stay printable.
pub(super) const PRINTABLE_KEYWORDS: [&str; 47] = [
    "application_name",
    "channel_binding",
    "client_encoding",
    "connect_timeout",
    "dbname",
    "fallback_application_name",
    "gssdelegation",
    "gssencmode",
    "gsslib",
    "host",
    "hostaddr",
    "keepalives",
    "keepalives_count",
    "keepalives_idle",
    "keepalives_interval",
    "krbsrvname",
    "load_balance_hosts",
    "max_protocol_version",
    "min_protocol_version",
    "oauth_client_id",
    "oauth_discovery_url",
    "oauth_issuer",
    "oauth_scope",
    "options",
    "passfile",
    "port",
    "replication",
    "require_auth",
    "requirepeer",
    "requiressl",
    "service",
    "ssl_max_protocol_version",
    "ssl_min_protocol_version",
    "sslcert",
    "sslcertmode",
    "sslcompression",
    "sslcrl",
    "sslcrldir",
    "sslkey",
    "sslkeylogfile",
    "sslmode",
    "sslnegotiation",
    "sslrootcert",
    "sslsni",
    "target_session_attrs",
    "tcp_user_timeout",
    "user",
];

/// `url` with every credential removed, or `None` if that cannot be guaranteed.
///
/// Only the URI form is handled. Keyword form (`host=db password = secret`)
/// looks tokenizable and is not: `libpq` allows whitespace around the `=`, and
/// values may be single-quoted with backslash escapes, so "split on whitespace
/// and drop the secret tokens" has now been wrong twice in a row — once for a
/// quoted value, once for a spaced `=`. Rather than reach for a third
/// tokenizer, that form is declined outright, which makes the promise above
/// true by construction instead of by enumerating the ways it can be written.
///
/// The query half is an allowlist (`PRINTABLE_KEYWORDS`), not a denylist: any
/// keyword that is neither a stripped credential nor known-non-secret refuses
/// the whole conninfo, so a parameter a future Postgres release invents —
/// the way 18's `oauth_client_secret` arrived — cannot slip a credential into
/// printed output.
pub(super) fn password_free_conninfo(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    // `set_password` returns Err only for a URL that cannot have one
    // (`mailto:` and friends), which a connection string is not.
    parsed.set_password(None).ok()?;
    // Parse and re-encode the query the way libpq does. libpq only percent-decodes, so the `+`
    // that `url`'s form-urlencoded `query_pairs_mut()` writes for a space is read literally and
    // the connection fails (`unrecognized configuration parameter "+search_path"`).
    let pairs = crate::pg::parse_raw_query_pairs(parsed.query().unwrap_or(""));
    // Fail closed on a keyword on neither list. Dropping it would be worse: dropping `hostaddr`
    // reconnects elsewhere, and dropping an unknown parameter prints a conninfo that does not do
    // what the run did. The dry run refuses such a target up front (`UnprintableTarget`).
    if pairs
        .iter()
        .any(|(key, _)| !is_secret_keyword(key) && !is_printable_keyword(key))
    {
        return None;
    }
    let kept: Vec<(String, String)> = pairs
        .into_iter()
        .filter(|(key, _)| !is_secret_keyword(key))
        .collect();
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        let query = kept
            .iter()
            .map(|(key, value)| {
                format!(
                    "{}={}",
                    crate::pg::query_value_token(key),
                    crate::pg::query_value_token(value),
                )
            })
            .collect::<Vec<_>>()
            .join("&");
        parsed.set_query(Some(&query));
    }
    Some(parsed.into())
}

/// Whether a connection-string keyword carries a credential. Compared without
/// case, because a URI query key is not normalised for us.
pub(super) fn is_secret_keyword(key: &str) -> bool {
    SECRET_KEYWORDS
        .iter()
        .any(|secret| key.eq_ignore_ascii_case(secret))
}

/// Whether a connection-string keyword is known to carry no credential.
/// Compared without case, like `is_secret_keyword`.
pub(super) fn is_printable_keyword(key: &str) -> bool {
    PRINTABLE_KEYWORDS
        .iter()
        .any(|known| key.eq_ignore_ascii_case(known))
}

/// One `psql` meta-command argument, double-quoted with backslash escapes —
/// `psql` reads them that way inside double quotes, unlike SQL identifiers.
pub(super) fn quote_psql_arg(value: &str) -> String {
    let escaped: String = value
        .chars()
        .flat_map(|c| {
            let escape = matches!(c, '"' | '\\');
            escape.then_some('\\').into_iter().chain(std::iter::once(c))
        })
        .collect();
    format!("\"{escaped}\"")
}

/// The session settings the scrub pins for the whole transaction.
///
/// A role- or database-level `search_path` (tenant schemas) would otherwise
/// redirect an unqualified name — every `md5`, `quote_nullable` and `count` the
/// generated SQL calls — to something the classification never saw, and
/// `quote_literal`'s doubled quotes would mean something else under
/// `standard_conforming_strings = off`.
///
/// Shared with the dry run: printing the statements without them advertises SQL
/// that resolves differently from the command it claims to be, on exactly the
/// targets whose `search_path` made the pinning necessary.
pub(super) fn session_settings() -> Vec<String> {
    [
        "SET LOCAL search_path = pg_catalog, public",
        "SET LOCAL standard_conforming_strings = on",
        // The rest pin how values render: the sample's row key hashes `key::text`, and `--seed`
        // must select the same rows from the same source (a `date` key selects differently
        // under `DateStyle = 'Postgres, DMY'`). `TimeZone` is pinned here rather than relying on
        // the driver's connect default.
        "SET LOCAL DateStyle = 'ISO, YMD'",
        "SET LOCAL IntervalStyle = 'iso_8601'",
        "SET LOCAL TimeZone = 'UTC'",
        "SET LOCAL bytea_output = 'hex'",
        "SET LOCAL lc_monetary = 'C'",
        "SET LOCAL extra_float_digits = 3",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// Every table the run locks, deduplicated and ordered, as `LOCK TABLE` SQL.
///
/// Shared with the dry run: an operator pasting the printed sequence into a
/// target that still takes writes must exclude the same writers the command
/// does, or a row inserted after that table's `DELETE` survives unsampled and
/// unscrubbed — a difference between the advertised SQL and the real one that
/// shows up as data, not as an error.
pub(super) fn lock_statements(
    plan: &ScrubPlan,
    purges: &[(String, String)],
    sampling: Option<&sample::SamplePlan>,
) -> Vec<String> {
    let mut locked: Vec<&str> = plan
        .tables
        .iter()
        .map(|t| t.table.as_str())
        .chain(purges.iter().map(|(table, _)| table.as_str()))
        // Every table the sample reads or empties, too: a row inserted into one
        // after the walk selected from it would survive a run that reports the
        // table subsetted.
        .chain(
            sampling
                .into_iter()
                .flat_map(sample::SamplePlan::locked_tables),
        )
        .collect();
    locked.sort_unstable();
    locked.dedup();
    locked
        .into_iter()
        .map(|table| {
            format!(
                "LOCK TABLE {} IN SHARE ROW EXCLUSIVE MODE",
                qualified_ident(table)
            )
        })
        .collect()
}

/// The SQL that asserts a foreign key re-count found no orphans.
///
/// `execute` reads the count so it can report how many; the dry run prints this,
/// because a bare `SELECT count(*)` in a pasted sequence returns a number and
/// then commits anyway — exactly the run the command refuses.
pub(super) fn integrity_assertion(check: &str) -> String {
    // The dollar-quote tag is derived from the body: `check` holds quoted identifiers, which may
    // contain `$`, and a `$$` inside one would close a fixed-tag block mid-statement.
    let body = format!(
        "BEGIN IF ({check}) > 0 THEN \
         RAISE EXCEPTION 'a foreign key this run checked does not resolve'; \
         END IF; END"
    );
    let tag = sample::dollar_tag(&body);
    format!("DO {tag} {body} {tag}")
}

/// The SQL that asserts a promised-empty table really is empty.
///
/// `execute` runs the equivalent as a counted query so it can name the row
/// count; the dry run prints this, because a printed sequence that commits where
/// the real command aborts is worse than no sequence at all. Emitted as a `DO`
/// block so pasting it actually fails the transaction rather than quietly
/// returning a row. The table name appears only as an identifier — already
/// quoted — so nothing has to be escaped into a string literal.
pub(super) fn emptiness_assertion(table: &str) -> String {
    // Same reason as `integrity_assertion`: the table name is an identifier and
    // may legally contain `$`, so the delimiter comes from the body.
    let body = format!(
        "BEGIN IF EXISTS (SELECT 1 FROM {}) THEN \
         RAISE EXCEPTION 'a table this run promised would be empty still holds rows'; \
         END IF; END",
        qualified_ident(table)
    );
    let tag = sample::dollar_tag(&body);
    format!("DO {tag} {body} {tag}")
}
