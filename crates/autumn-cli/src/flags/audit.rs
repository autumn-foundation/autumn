//! `autumn flags audit`: the flags the code reads against the flags in the
//! store.
//!
//! The store answers "off" for a key it does not hold, so a misspelt key or
//! a flag that was never created hides a feature without an error. In the
//! other direction, a flag that has been on for everyone for months is a
//! branch nobody needs, and a flag that nothing reads is a switch that does
//! nothing. Neither side can see this alone.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::PathBuf;

use super::scan::{Scan, Site, scan_roots};
use crate::exit::Exit;
use crate::pg::{self, ResultExt as _};

const LABEL: &str = "flags audit";

const AUDIT_SQL: &str = "SELECT key, enabled, rollout_pct, \
           actor_allowlist, group_allowlist, \
           GREATEST(FLOOR(EXTRACT(EPOCH FROM NOW() - updated_at) / 86400), 0)::bigint AS days \
    FROM autumn_feature_flags ORDER BY key;";

/// Options for `autumn flags audit`.
pub struct AuditOptions {
    pub paths: Vec<PathBuf>,
    pub stale_days: u32,
    pub ignore: Vec<String>,
    pub strict: bool,
}

/// Who a stored flag is on for, by the order the framework evaluates it in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    Everyone,
    Percent(i16),
    AllowlistOnly,
    Nobody,
}

impl Reach {
    const fn new(enabled: bool, rollout_pct: i16, has_allowlist: bool) -> Self {
        match rollout_pct {
            _ if !enabled => Self::Nobody,
            100.. => Self::Everyone,
            1.. => Self::Percent(rollout_pct),
            _ if has_allowlist => Self::AllowlistOnly,
            _ => Self::Nobody,
        }
    }

    const fn advice(self) -> &'static str {
        match self {
            Self::Everyone => "keep the new code, delete the check",
            Self::Nobody => "delete the code behind it, or turn it on",
            Self::Percent(_) | Self::AllowlistOnly => "finish the rollout, or turn it off",
        }
    }
}

impl std::fmt::Display for Reach {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Everyone => f.write_str("on for everyone"),
            Self::Percent(pct) => write!(f, "on for {pct}%"),
            Self::AllowlistOnly => f.write_str("on for its allowlist"),
            Self::Nobody => f.write_str("off for everyone"),
        }
    }
}

/// One row of the store.
#[derive(Debug, Clone)]
struct StoredFlag {
    key: String,
    reach: Reach,
    /// Whole days since the last change.
    days: i64,
}

/// A flag the code reads that the store does not hold.
#[derive(Debug, PartialEq, Eq)]
struct Missing {
    key: String,
    sites: Vec<Site>,
    /// The code declares a default, so the flag is not simply off.
    has_default: bool,
    /// A stored key close enough to be what was meant.
    meant: Option<String>,
}

#[derive(Debug)]
struct Stale {
    flag: StoredFlag,
    sites: Vec<Site>,
}

#[derive(Debug)]
struct Unread {
    flag: StoredFlag,
    /// Where the code names the key without reading it, such as a seed.
    named: Option<Site>,
}

#[derive(Debug)]
struct Audit {
    stored: usize,
    missing: Vec<Missing>,
    stale: Vec<Stale>,
    unread: Vec<Unread>,
}

impl Audit {
    fn new(scan: &Scan, stored: &[StoredFlag], options: &AuditOptions) -> Self {
        let ignored = |key: &str| options.ignore.iter().any(|ignore| ignore == key);
        let held: BTreeSet<&str> = stored.iter().map(|flag| flag.key.as_str()).collect();
        let missing = scan
            .reads
            .iter()
            .filter(|(key, _)| !held.contains(key.as_str()) && !ignored(key))
            .map(|(key, sites)| Missing {
                key: key.clone(),
                sites: sites.clone(),
                has_default: scan.defaults.contains(key),
                // A key that the code reads elsewhere is a flag of its own.
                meant: crate::schema_org::vocab::closest(
                    key,
                    held.iter()
                        .copied()
                        .filter(|held| !scan.reads.contains_key(*held)),
                )
                .map(str::to_owned),
            })
            .collect();
        let mut audit = Self {
            stored: stored.len(),
            missing,
            stale: Vec::new(),
            unread: Vec::new(),
        };
        for flag in stored.iter().filter(|flag| !ignored(&flag.key)) {
            match scan.reads.get(&flag.key) {
                None => audit.unread.push(Unread {
                    flag: flag.clone(),
                    named: scan.literals.get(&flag.key).cloned(),
                }),
                Some(sites) if flag.days >= i64::from(options.stale_days) => {
                    audit.stale.push(Stale {
                        flag: flag.clone(),
                        sites: sites.clone(),
                    });
                }
                Some(_) => {}
            }
        }
        // The oldest first: those are the safest to clean up.
        audit.stale.sort_by_key(|stale| -stale.flag.days);
        audit.unread.sort_by_key(|unread| -unread.flag.days);
        audit
    }

    /// Whether the findings fail the command.
    fn fails(&self, scan: &Scan, strict: bool) -> bool {
        self.missing.iter().any(|missing| !missing.has_default)
            || strict
                && (!self.missing.is_empty()
                    || !self.stale.is_empty()
                    // A key worked out at run time can be any of these.
                    || (!self.unread.is_empty() && scan.is_complete()))
    }
}

impl Scan {
    /// Whether the scan saw every flag read there is in these files.
    const fn is_complete(&self) -> bool {
        self.unresolved.is_empty() && self.skipped.is_empty()
    }
}

/// `n thing` or `n things`.
fn count(n: usize, thing: &str) -> String {
    format!("{n} {thing}{}", if n == 1 { "" } else { "s" })
}

/// The first place, and how many more there are.
fn places(sites: &[Site]) -> String {
    match sites {
        [] => String::new(),
        [only] => only.to_string(),
        [first, rest @ ..] => format!("{first} (+{} more)", rest.len()),
    }
}

/// Write `rows` under `title`, columns aligned.
fn section(out: &mut String, title: &str, rows: &[[String; 3]]) {
    if rows.is_empty() {
        return;
    }
    let width = |column: usize| {
        rows.iter()
            .map(|row| row[column].chars().count())
            .max()
            .unwrap_or(0)
    };
    let (first, second) = (width(0), width(1));
    let _ = writeln!(out, "\n{title}");
    for [a, b, c] in rows {
        let line = format!("  {a:first$}  {b:second$}  {c}");
        let _ = writeln!(out, "{}", line.trim_end());
    }
}

fn render(audit: &Audit, scan: &Scan, stale_days: u32) -> String {
    let mut out = format!(
        "{} in the store, {} read by the code ({}).\n",
        count(audit.stored, "flag"),
        scan.reads.len(),
        count(scan.files, "file"),
    );
    let missing: Vec<_> = audit
        .missing
        .iter()
        .map(|missing| {
            let note = match (&missing.meant, missing.has_default) {
                (Some(meant), _) => format!("did you mean {meant}?"),
                (None, true) => "uses its declared default".to_owned(),
                (None, false) => String::new(),
            };
            [missing.key.clone(), places(&missing.sites), note]
        })
        .collect();
    section(
        &mut out,
        "Read by the code, but not in the store, so off for everyone unless a default is declared:",
        &missing,
    );
    if !missing.is_empty() {
        out.push_str("  Fix the key, or create the flag: `autumn flags disable <key>` adds it switched off.\n");
    }
    let stale: Vec<_> = audit
        .stale
        .iter()
        .map(|Stale { flag, sites }| {
            let days = usize::try_from(flag.days).unwrap_or(usize::MAX);
            [
                flag.key.clone(),
                format!("{} for {}", flag.reach, count(days, "day")),
                format!("{}: {}", places(sites), flag.reach.advice()),
            ]
        })
        .collect();
    section(
        &mut out,
        &format!(
            "Not changed for {} or more:",
            count(stale_days as usize, "day")
        ),
        &stale,
    );
    if !stale.is_empty() {
        out.push_str("  A flag that is meant to stay, such as a kill switch: `--ignore <key>`.\n");
    }
    let unread: Vec<_> = audit
        .unread
        .iter()
        .map(|Unread { flag, named }| {
            [
                flag.key.clone(),
                flag.reach.to_string(),
                named
                    .as_ref()
                    .map_or_else(String::new, |site| format!("only named at {site}")),
            ]
        })
        .collect();
    section(
        &mut out,
        "In the store, but no read found in the code:",
        &unread,
    );
    if !scan.unresolved.is_empty() {
        let _ = writeln!(
            out,
            "\n{} not judged, because the key is worked out at run time: {}",
            count(scan.unresolved.len(), "read"),
            places(&scan.unresolved),
        );
    }
    if !scan.skipped.is_empty() {
        let _ = writeln!(
            out,
            "\n{} could not be read as Rust: {}",
            count(scan.skipped.len(), "file"),
            scan.skipped.join(", "),
        );
    }
    if !audit.unread.is_empty() && !scan.is_complete() {
        out.push_str("  So a flag listed with no read can still be in use.\n");
    }
    if audit.missing.is_empty() && audit.stale.is_empty() && audit.unread.is_empty() {
        out.push_str("\nNothing to clean up.\n");
    }
    out
}

/// Run `autumn flags audit`.
pub fn run(options: &AuditOptions) -> Result<(), Exit> {
    let scan = scan_roots(&options.paths);
    if scan.files == 0 {
        // No source would report every stored flag as unread.
        let paths: Vec<_> = options.paths.iter().map(|p| p.display()).collect();
        return Err(pg::failure(
            LABEL,
            format!("no Rust source found under {paths:?}; run it in the app or pass --path"),
        ));
    }
    let db_url = super::resolve_database_url()?;
    let stored = pg::block_on_or_exit(LABEL, async {
        let client = pg::connect(LABEL, &db_url).await?;
        let rows = client.query(AUDIT_SQL, &[]).await.pg()?;
        rows.iter()
            .map(|row| {
                let list = |name| row.try_get::<_, String>(name).map(|l| l.trim() != "[]");
                let has_allowlist = list("actor_allowlist")? || list("group_allowlist")?;
                Ok(StoredFlag {
                    key: row.try_get("key")?,
                    reach: Reach::new(
                        row.try_get("enabled")?,
                        row.try_get("rollout_pct")?,
                        has_allowlist,
                    ),
                    days: row.try_get("days")?,
                })
            })
            .collect::<Result<Vec<_>, tokio_postgres::Error>>()
            .pg()
    })?;
    let audit = Audit::new(&scan, &stored, options);
    std::io::stdout()
        .write_all(render(&audit, &scan, options.stale_days).as_bytes())
        .or_else(|error| match error.kind() {
            // `autumn flags audit | head` closed the pipe.
            std::io::ErrorKind::BrokenPipe => Ok(()),
            _ => Err(pg::failure(LABEL, error)),
        })?;
    if audit.fails(&scan, options.strict) {
        return Err(Exit::silent(2));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
