//! Guards that refuse a scrub of the wrong database.

use std::collections::BTreeMap;
use std::path::Path;

use crate::migrate;

use super::error::ScrubError;
use super::{ScrubArgs, sqlite};

// ─── Guards ─────────────────────────────────────────────────────────────────

/// Refuse a scrub against a production profile without `--force` — the identical
/// protocol as `autumn db drop` (AC #5).
///
/// # Errors
///
/// Returns [`ScrubError::ProductionRefused`] for any profile outside
/// `dev`/`test` when `force` is not set.
pub(super) fn guard_scrub_target(profile: &str, force: bool) -> Result<(), ScrubError> {
    crate::db::guard_destructive(profile, force).map_err(|_| ScrubError::ProductionRefused {
        profile: profile.to_owned(),
    })
}

/// Whether two connection strings address the same database: same host, same
/// port, same database name. Credentials are deliberately ignored — a read-only
/// role pointed at production is still production. `env` supplies `PGHOST` /
/// `PGPORT` for hostless URLs.
///
/// An unparsable URL never claims a match (the guard errs toward "different",
/// leaving the profile guard as the enforcement).
pub(super) fn same_database_in(a: &str, b: &str, env: &dyn Fn(&str) -> Option<String>) -> bool {
    if let (Some(a), Some(b)) = (sqlite::database_file(a), sqlite::database_file(b)) {
        return a == b;
    }
    match (database_endpoint(a, env), database_endpoint(b, env)) {
        (Some((ends_a, name_a)), Some((ends_b, name_b))) => {
            name_a == name_b
                && ends_a
                    .iter()
                    .any(|a| ends_b.iter().any(|b| same_endpoint(a, b)))
        }
        _ => false,
    }
}

/// Whether two `(host, port)` endpoints can be one server. An empty host is the
/// compiled-in default socket directory, which this guard cannot name, so it
/// also matches any explicit socket path on the same port. That errs toward
/// refusing.
pub(super) fn same_endpoint(a: &(String, u16), b: &(String, u16)) -> bool {
    let socket = |h: &str| h.starts_with('/');
    a == b || (a.1 == b.1 && ((a.0.is_empty() && socket(&b.0)) || (b.0.is_empty() && socket(&a.0))))
}

/// The `(host, port)` endpoints and database a URL reaches, resolved as libpq does.
///
/// A hostless URL (`postgres:///db?host=/run/postgresql`) names its host in the
/// `host` or `hostaddr` query parameter, else in `PGHOST`, else it uses the
/// default local socket (an empty host). The port follows the same order.
pub(super) fn database_endpoint(
    raw: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<(Vec<(String, u16)>, String)> {
    // The same test tokio-postgres uses: only these prefixes start a URL, so a
    // keyword string with `password=https://…` is not one.
    if !(raw.starts_with("postgres://") || raw.starts_with("postgresql://")) {
        return conninfo_endpoint(raw, env);
    }
    let user = url_user(raw);
    let stripped = without_userinfo(raw);
    let (scheme, rest) = stripped.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    // The authority can list several `host:port` pairs, which `url::Url`
    // rejects. Read them here and parse the rest behind a placeholder.
    let listed = authority_endpoints(&rest[..end])?;
    let parsed = url::Url::parse(&format!("{scheme}://placeholder{}", &rest[end..])).ok()?;
    let pairs = raw_query_pairs(parsed.query().unwrap_or_default());
    // The last repeat of a parameter wins, even when empty. An empty value is
    // the default and does not fall back to the environment.
    let query = |key: &str| {
        pairs
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    };
    let query_set = |key: &str| query(key).filter(|v| !v.is_empty());
    // An explicit `dbname` replaces the path, even when empty. The whole path is
    // the name, so it may hold a slash.
    let path_name =
        percent_encoding::percent_decode_str(parsed.path().strip_prefix('/').unwrap_or_default())
            .decode_utf8_lossy()
            .into_owned();
    let name = Some(query("dbname").unwrap_or(path_name))
        .filter(|n| !n.is_empty())
        .or_else(|| env("PGDATABASE").filter(|n| !n.is_empty()))
        .or_else(|| query_set("user"))
        .or(user)
        .or_else(|| env("PGUSER").filter(|n| !n.is_empty()))
        .unwrap_or_else(crate::pg::current_os_user);
    // Named query parameters apply after the authority, so they win. `hostaddr`
    // is the network address libpq connects to; `host` is then only a name.
    let addr = query("hostaddr").or_else(|| env("PGHOSTADDR").filter(|v| !v.is_empty()));
    let fallback_hosts = query("host").or_else(|| {
        if listed.is_empty() {
            env("PGHOST").filter(|v| !v.is_empty())
        } else if addr.is_some() {
            // The authority hosts name the empty `hostaddr` items.
            Some(
                listed
                    .iter()
                    .map(|(host, _)| host.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            )
        } else {
            None
        }
    });
    let merged = merge_hosts(addr, fallback_hosts);
    let (hosts, own_ports): (Vec<String>, Vec<Option<u16>>) = if let Some(list) = merged {
        let hosts: Vec<String> = list.split(',').map(normalize_host).collect();
        let ports = if listed.len() == hosts.len() {
            listed.iter().map(|(_, p)| *p).collect()
        } else if let [(_, port)] = listed.as_slice() {
            // One port applies to every host.
            vec![*port; hosts.len()]
        } else {
            vec![None; hosts.len()]
        };
        (hosts, ports)
    } else if listed.is_empty() {
        let list = env("PGHOST").filter(|v| !v.is_empty()).unwrap_or_default();
        let hosts: Vec<String> = list.split(',').map(normalize_host).collect();
        let none = vec![None; hosts.len()];
        (hosts, none)
    } else {
        listed.into_iter().unzip()
    };
    // A named `port` overrides the authority's port, as the host does.
    let query_port = query("port");
    let own_ports = if query_port.is_some() {
        vec![None; hosts.len()]
    } else {
        own_ports
    };
    Some((pair_endpoints(hosts, own_ports, query_port, env), name))
}

/// Pair hosts with ports as libpq does. A port list matches the host list by
/// position, one port applies to every host, and an empty item or a missing
/// port is the default port (`PGPORT`, else 5432).
pub(super) fn pair_endpoints(
    hosts: Vec<String>,
    own_ports: Vec<Option<u16>>,
    port_list: Option<String>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<(String, u16)> {
    // An explicit empty port is the compiled-in default, not `PGPORT`.
    let fallback = if port_list.is_some() {
        5432
    } else {
        env("PGPORT").and_then(|p| p.parse().ok()).unwrap_or(5432)
    };
    let items: Vec<Option<u16>> = port_list
        .filter(|l| !l.is_empty())
        .map(|l| l.split(',').map(|v| v.trim().parse().ok()).collect())
        .unwrap_or_default();
    hosts
        .into_iter()
        .zip(own_ports)
        .enumerate()
        .map(|(i, (host, own))| {
            let port = own
                .or_else(|| {
                    if items.len() == 1 {
                        items[0]
                    } else {
                        items.get(i).copied().flatten()
                    }
                })
                .unwrap_or(fallback);
            (host, port)
        })
        .collect()
}

pub(super) fn normalize_host(host: &str) -> String {
    let host = percent_encoding::percent_decode_str(host.trim())
        .decode_utf8_lossy()
        .into_owned();
    // A socket directory is case-sensitive. A DNS name is not, and an IP
    // literal has one canonical spelling.
    if host.starts_with(['/', '@']) {
        return host.trim_end_matches('/').to_owned();
    }
    let name = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    name.parse::<std::net::IpAddr>()
        .map_or(name, |ip| ip.to_string())
}

/// The `host[:port]` pairs of a URI authority, comma separated. Empty for an
/// empty authority; `None` for a port that is not a number.
pub(super) fn authority_endpoints(authority: &str) -> Option<Vec<(String, Option<u16>)>> {
    if authority.is_empty() {
        return Some(Vec::new());
    }
    authority
        .split(',')
        .map(|item| {
            let (host, port) = if let Some(inner) = item.strip_prefix('[') {
                let (host, after) = inner.split_once(']')?;
                (host, after.strip_prefix(':'))
            } else if let Some((host, port)) = item.rsplit_once(':') {
                (host, Some(port))
            } else {
                (item, None)
            };
            let port = match port {
                Some("") | None => None,
                Some(p) => Some(p.parse().ok()?),
            };
            Some((normalize_host(host), port))
        })
        .collect()
}

/// Parse libpq `key = value` pairs the way `crates/autumn-web/src/pg_conn_str.rs` does:
/// whitespace around `=`, single-quoted values, and `\` escaping the next
/// character inside and outside quotes. `None` for a string it rejects.
pub(super) fn conninfo_pairs(s: &str) -> Option<Vec<(String, String)>> {
    let mut pairs = Vec::new();
    let mut it = s.chars().peekable();
    loop {
        while it.next_if(|c| c.is_whitespace()).is_some() {}
        let mut key = String::new();
        while let Some(&c) = it.peek() {
            if c.is_whitespace() || c == '=' {
                break;
            }
            key.push(c);
            it.next();
        }
        if key.is_empty() {
            return Some(pairs);
        }
        while it.next_if(|c| c.is_whitespace()).is_some() {}
        if it.next() != Some('=') {
            return None;
        }
        while it.next_if(|c| c.is_whitespace()).is_some() {}
        let mut value = String::new();
        if it.next_if_eq(&'\'').is_some() {
            loop {
                match it.next()? {
                    '\'' => break,
                    '\\' => value.push(it.next()?),
                    c => value.push(c),
                }
            }
        } else {
            while let Some(&c) = it.peek() {
                if c.is_whitespace() {
                    break;
                }
                it.next();
                if c == '\\' {
                    match it.next() {
                        Some(escaped) => value.push(escaped),
                        None => break,
                    }
                } else {
                    value.push(c);
                }
            }
            if value.is_empty() {
                return None;
            }
        }
        pairs.push((key, value));
    }
}

/// [`database_endpoint`] for the keyword/value form: `host=h port=5432 dbname=d`.
pub(super) fn conninfo_endpoint(
    raw: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<(Vec<(String, u16)>, String)> {
    // The last repeat of a keyword wins, even when empty. An empty value is the
    // default and does not fall back to the environment.
    let values: BTreeMap<String, String> = conninfo_pairs(raw)?.into_iter().collect();
    let set = |key: &str| values.get(key).filter(|v| !v.is_empty()).cloned();
    let env = |key: &str| env(key).filter(|v| !v.is_empty());
    // The database defaults to the user name when none is given.
    let name = set("dbname")
        .or_else(|| env("PGDATABASE"))
        .or_else(|| set("user"))
        .or_else(|| env("PGUSER"))
        .unwrap_or_else(crate::pg::current_os_user);
    // `hostaddr` is the network address libpq connects to.
    let host_list = merge_hosts(
        values
            .get("hostaddr")
            .cloned()
            .or_else(|| env("PGHOSTADDR")),
        values.get("host").cloned().or_else(|| env("PGHOST")),
    )
    .unwrap_or_default();
    let hosts: Vec<String> = host_list.split(',').map(normalize_host).collect();
    let own = vec![None; hosts.len()];
    let endpoints = pair_endpoints(hosts, own, values.get("port").cloned(), &env);
    Some((endpoints, name))
}

/// Merge `hostaddr` and `host` lists. An empty `hostaddr` item uses the host
/// name at the same position.
pub(super) fn merge_hosts(addr: Option<String>, name: Option<String>) -> Option<String> {
    let Some(addr) = addr else { return name };
    let names: Vec<&str> = name
        .as_deref()
        .map_or_else(Vec::new, |n| n.split(',').collect());
    let merged: Vec<&str> = addr
        .split(',')
        .enumerate()
        .map(|(i, a)| {
            if a.is_empty() {
                names.get(i).copied().unwrap_or_default()
            } else {
                a
            }
        })
        .collect();
    Some(merged.join(","))
}

/// The user name of a URL, percent-decoded. The database defaults to it.
pub(super) fn url_user(raw: &str) -> Option<String> {
    let (_, rest) = raw.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (userinfo, _) = rest[..end].rsplit_once('@')?;
    let user = userinfo.split(':').next()?;
    (!user.is_empty()).then(|| {
        percent_encoding::percent_decode_str(user)
            .decode_utf8_lossy()
            .into_owned()
    })
}

/// The `key=value` pairs of a URI query, percent-decoded only. A `+` stays a
/// plus, as in the connection parser; `url::Url::query_pairs` would read it as
/// a space.
pub(super) fn raw_query_pairs(query: &str) -> Vec<(String, String)> {
    let decode = |text: &str| {
        percent_encoding::percent_decode_str(text)
            .decode_utf8_lossy()
            .into_owned()
    };
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key), decode(value))
        })
        .collect()
}

/// Whether a connection string selects a libpq `service`, as a keyword or as a
/// URI query parameter.
pub(super) fn uses_libpq_service(raw: &str) -> bool {
    if raw.starts_with("postgres://") || raw.starts_with("postgresql://") {
        let query = raw.split_once('?').map_or("", |(_, q)| q);
        let query = query.split('#').next().unwrap_or_default();
        raw_query_pairs(query).iter().any(|(k, _)| k == "service")
    } else {
        conninfo_pairs(raw).is_some_and(|pairs| pairs.iter().any(|(k, _)| k == "service"))
    }
}

/// `raw` with any `user:password@` removed. An empty host with credentials
/// (`postgres://app@/db`) is valid libpq but does not parse as a URL.
pub(super) fn without_userinfo(raw: &str) -> String {
    let Some((scheme, rest)) = raw.split_once("://") else {
        return raw.to_owned();
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    rest[..end].rfind('@').map_or_else(
        || raw.to_owned(),
        |at| format!("{scheme}://{}", &rest[at + 1..]),
    )
}

/// Refuse `--output` when the scrub covers only some configured targets.
pub(super) fn refuse_partial_output(
    args: &ScrubArgs,
    scrubbed: usize,
    configured: usize,
) -> Result<(), ScrubError> {
    if args.output.is_some() && scrubbed < configured {
        return Err(ScrubError::SourceScan {
            detail: "--output needs every configured target, but the artifact restores only some"
                .to_owned(),
        });
    }
    Ok(())
}

/// The write targets an artifact restore actually wrote to.
///
/// A control-only or single-shard artifact leaves every other configured shard
/// live; scrubbing those would anonymize data nobody asked to touch.
pub(super) fn restored_targets(
    targets: Vec<(String, String)>,
    restored: &[String],
) -> Vec<(String, String)> {
    targets
        .into_iter()
        .filter(|(label, _)| restored.contains(label))
        .collect()
}

/// Profiles whose config could name the artifact's source: the artifact's own
/// profile plus every profile with a config overlay, minus the always-safe
/// `dev` and `test`. The destination's own overlay is skipped (it names the
/// target), but a manifest that names the destination as the source stays.
pub(super) fn source_candidates(
    artifact_profile: Option<&str>,
    configured: &[String],
    destination: &str,
) -> Vec<String> {
    let destination = migrate::canonical_profile(destination);
    let mut candidates: Vec<String> = artifact_profile
        .map(str::to_owned)
        .into_iter()
        .chain(
            configured
                .iter()
                .filter(|p| migrate::canonical_profile(p) != destination)
                .cloned(),
        )
        .filter(|p| !crate::db::is_safe_destructive_profile(p))
        .collect();
    candidates.sort();
    candidates.dedup();
    candidates
}

/// The first `(profile, database)` where a declared URL is a write target.
pub(super) fn overwritten_source(
    declared: &[(String, Vec<String>)],
    targets: &[(String, String)],
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<(String, String)> {
    declared.iter().find_map(|(profile, urls)| {
        urls.iter().find_map(|declared_url| {
            targets
                .iter()
                .find(|(_, url)| same_database_in(declared_url, url, env))
                .map(|(_, url)| (profile.clone(), parsed_db_name(url)))
        })
    })
}

/// Refuse to scrub a database that a **config file** declares for a
/// production-ish profile — the "I pointed staging at the production URL"
/// mistake the profile guard alone cannot see.
///
/// Every non-dev/test profile with an `autumn-<profile>.toml` in the project is
/// checked, not just the one an artifact's manifest names. A bare `.dump`/`.sql`
/// artifact carries no manifest at all, so keying the guard off known provenance
/// would silently skip it in exactly the case where the operator knows least
/// about what they are restoring. The destination profile is not a source: its
/// own overlay names the target by definition.
///
/// A profile's control URL and every shard URL are compared, because a restore
/// writes control plus every shard.
///
/// Deliberately reads only `autumn.toml` / `autumn-<profile>.toml`, never the
/// environment for URLs: an env-provided `DATABASE_URL` is shared by every
/// profile resolution, so consulting it would make this guard fire on
/// legitimate scrubs.
///
/// It has its own waiver (`--allow-source-overwrite`) rather than riding on
/// `--force`: the documented staging drill ALWAYS passes `--force` (staging is
/// not `dev`/`test`), so a guard that `--force` waived would be inert in exactly
/// the workflow it exists for.
/// The guard skips the config overlay of `destination_profile`. That overlay
/// names the database you scrub. The artifact profile is always checked.
pub(super) fn guard_configured_source(
    artifact_profile: Option<&str>,
    destination_profile: &str,
    project_root: &Path,
    targets: &[(String, String)],
    allowed: bool,
) -> Result<(), ScrubError> {
    if allowed {
        return Ok(());
    }
    let candidates = source_candidates(
        artifact_profile,
        &profiles_with_config(project_root),
        destination_profile,
    );
    let mut declared: Vec<(String, Vec<String>)> = Vec::new();
    for profile in candidates {
        let table = migrate::read_autumn_toml_table_with_profile_in(project_root, Some(&profile))?;
        let control = migrate::resolve_primary_database_url_from_sources(
            |_| Err(std::env::VarError::NotPresent),
            table.as_ref(),
        );
        // A shard list that does not resolve cannot be compared. Refuse rather
        // than treat it as "no shards".
        let shards = migrate::try_resolve_shard_database_urls_from_sources(
            |_| Err(std::env::VarError::NotPresent),
            table.as_ref(),
        )
        .map_err(|detail| ScrubError::Config {
            path: format!("autumn-{profile}.toml"),
            detail,
        })?;
        let urls: Vec<String> = control
            .into_iter()
            .chain(shards.into_iter().map(|(_, url)| url))
            .collect();
        // A libpq `service` names its host and port in a file this guard does
        // not read. Refuse rather than model it as the default local endpoint.
        // The ambient `PGSERVICE` applies to a string that names none.
        let ambient_service =
            !urls.is_empty() && std::env::var("PGSERVICE").is_ok_and(|service| !service.is_empty());
        if ambient_service || urls.iter().any(|url| uses_libpq_service(url)) {
            return Err(ScrubError::SourceScan {
                detail: format!(
                    "the {profile:?} profile uses a libpq `service`, whose host the source \
                     guard cannot resolve; pass --allow-source-overwrite to continue"
                ),
            });
        }
        if !urls.is_empty() {
            declared.push((profile, urls));
        }
    }
    // A target that names a `service` hides its host the same way.
    if !declared.is_empty() && targets.iter().any(|(_, url)| uses_libpq_service(url)) {
        return Err(ScrubError::SourceScan {
            detail: "a restore target uses a libpq `service`, whose host the source guard \
                     cannot resolve; pass --allow-source-overwrite to continue"
                .to_owned(),
        });
    }
    match overwritten_source(&declared, targets, &|key| std::env::var(key).ok()) {
        Some((profile, database)) => {
            Err(ScrubError::OverwritesConfiguredTarget { profile, database })
        }
        None => Ok(()),
    }
}

/// Profile names that have an `autumn-<profile>.toml` overlay in the project.
pub(super) fn profiles_with_config(project_root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(project_root) else {
        return Vec::new();
    };
    let mut out: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.strip_prefix("autumn-")
                .and_then(|rest| rest.strip_suffix(".toml"))
                .map(str::to_owned)
        })
        .filter(|p| !p.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The database name in a connection URL, for credential-safe reporting.
pub(super) fn parsed_db_name(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next())
                .map(str::to_owned)
        })
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "<unknown>".to_owned())
}
