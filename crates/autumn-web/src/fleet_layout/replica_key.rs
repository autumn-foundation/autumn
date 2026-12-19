//! The replica key of a fleet database: `[database.fleet] replica_key`.
//!
//! A template gives the key prefix (the root) of each database at the
//! replica destination. Each key of the database is under `<root>/`:
//! generations, epochs, the tombstone marker and sidecar scopes.
//!
//! ```toml
//! [database.fleet]
//! replica_key = "{base}/tenants/{tenant}"  # default: "{base}/fleet/tenant/{tenant}"
//! ```
//!
//! The rules follow. `verification/fleet_replica_key.rs` proves that two
//! ids never share a key, and that one listing finds every key.
//!
//! - Segments are split on `/`. No segment is empty, `.` or `..`, and no
//!   segment has a control character, `\` or `:`.
//! - `{base}` is the replication root of the fleet. It can only be the
//!   first segment. Without it, the keys do not change with the profile.
//! - The template has one key placeholder, as a full segment: `{tenant}`
//!   for `mode = "tenant"`, `{slot}` (five digits) for `mode = "slot"`.
//! - At least one literal segment comes before the placeholder.
//! - The first segment after `{base}` is not `generations`, `epochs` or
//!   `fleets`. `{base}/fleet/{tenant}` and `{base}/fleet/{slot}` are refused.
//!   These keys belong to the control database, to named fleets and to the
//!   default layout.
//! - [`ReplicaKeyTemplate::check_base`] refuses a root at or above the
//!   replication root, or in the keys of the control database or of another
//!   fleet. This also applies to a template without `{base}`.

#![allow(
    clippy::literal_string_with_formatting_args,
    reason = "replica key templates use {placeholders}"
)]

use std::fmt;

use super::{FleetDbKey, FleetLayoutError, FleetMode};

/// The base placeholder.
const BASE: &str = "{base}";

/// Segments right after `{base}` that hold the keys of the control database
/// (`generations`, `epochs`) and of named fleets (`fleets`).
const RESERVED_AFTER_BASE: [&str; 3] = ["generations", "epochs", "fleets"];

/// The key placeholder of `mode`.
const fn placeholder(mode: FleetMode) -> &'static str {
    match mode {
        FleetMode::Tenant => "{tenant}",
        FleetMode::Slot => "{slot}",
    }
}

/// A parsed replica key template. See the module docs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicaKeyTemplate {
    raw: String,
    mode: FleetMode,
    /// The template starts with `{base}`.
    base: bool,
    /// The literal segments before the placeholder, after `{base}`.
    before: Vec<String>,
    /// The literal segments after the placeholder.
    after: Vec<String>,
}

impl ReplicaKeyTemplate {
    /// Parse `raw` for a fleet in `mode`.
    ///
    /// # Errors
    ///
    /// [`FleetLayoutError::InvalidReplicaKey`] when `raw` breaks a rule.
    pub fn parse(raw: &str, mode: FleetMode) -> Result<Self, FleetLayoutError> {
        let refuse = |reason: String| {
            Err(FleetLayoutError::InvalidReplicaKey {
                template: raw.to_owned(),
                reason,
            })
        };
        let key = placeholder(mode);
        if raw.is_empty() {
            return refuse("it is empty".to_owned());
        }
        let segments: Vec<&str> = raw.split('/').collect();
        let mut slot = None;
        for (index, segment) in segments.iter().enumerate() {
            if segment.is_empty() {
                return refuse(
                    "a segment is empty: do not start or end with `/`, and do not use `//`"
                        .to_owned(),
                );
            }
            if *segment == "." || *segment == ".." {
                return refuse(format!("the segment {segment:?} is not allowed"));
            }
            if segment.chars().any(char::is_control) {
                return refuse("a segment has a control character".to_owned());
            }
            // A replica destination refuses a key with `\` or `:`: on Windows
            // both are path syntax.
            if segment.contains(['\\', ':']) {
                return refuse(format!(
                    "the segment {segment:?} has `\\` or `:`, which a replica destination refuses"
                ));
            }
            if *segment == BASE {
                if index != 0 {
                    return refuse("`{base}` can only be the first segment".to_owned());
                }
            } else if *segment == key {
                if slot.is_some() {
                    return refuse(format!("`{key}` occurs two times"));
                }
                slot = Some(index);
            } else if segment.contains(['{', '}']) {
                return refuse(format!(
                    "the segment {segment:?} is not a literal, `{{base}}` or `{key}` \
                     (mode = \"{mode}\"); a placeholder fills a full segment"
                ));
            }
        }
        let Some(slot) = slot else {
            return refuse(format!("it has no `{key}` segment (mode = \"{mode}\")"));
        };
        let base = segments.first() == Some(&BASE);
        let before: Vec<String> = segments[usize::from(base)..slot]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let Some(first) = before.first() else {
            return refuse(format!("put a literal segment before `{key}`"));
        };
        if base && RESERVED_AFTER_BASE.contains(&first.as_str()) {
            return refuse(format!(
                "`{{base}}/{first}` holds the keys of the control database or of named fleets"
            ));
        }
        if base && before.len() == 1 && first == "fleet" {
            return refuse(format!(
                "`{{base}}/fleet/{key}` meets the default layout: use \
                 `{{base}}/fleet/{mode}/{key}` or another segment"
            ));
        }
        Ok(Self {
            raw: raw.to_owned(),
            mode,
            base,
            before,
            after: segments[slot + 1..]
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        })
    }

    /// The template as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    /// The mode the template is for.
    #[must_use]
    pub const fn mode(&self) -> FleetMode {
        self.mode
    }

    /// The template starts with `{base}`. Without it, the keys do not
    /// change with the profile.
    #[must_use]
    pub const fn has_base(&self) -> bool {
        self.base
    }

    /// The part before the placeholder, with `{base}` filled in and no `/`
    /// at the end.
    fn prefix(&self, base: &str) -> String {
        let base = base.trim_end_matches('/');
        let mut prefix = String::new();
        if self.base && !base.is_empty() {
            prefix.push_str(base);
        }
        for segment in &self.before {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(segment);
        }
        prefix
    }

    /// The root of `key` under the replication root `base`. A key of the
    /// other mode gets the default root.
    #[must_use]
    pub fn root(&self, base: &str, key: &FleetDbKey) -> String {
        let segment = match (self.mode, key) {
            (FleetMode::Tenant, FleetDbKey::Tenant { id, .. }) => id.as_str().to_owned(),
            (FleetMode::Slot, FleetDbKey::Slot(slot)) => format!("{slot:05}"),
            _ => return default_replica_root(base, key),
        };
        let mut root = format!("{}/{segment}", self.prefix(base));
        for literal in &self.after {
            root.push('/');
            root.push_str(literal);
        }
        root
    }

    /// The prefix that one listing of every database uses: the part before
    /// the placeholder, with a `/` at the end.
    #[must_use]
    pub fn listing_prefix(&self, base: &str) -> String {
        format!("{}/", self.prefix(base))
    }

    /// The tenant id or the slot segment of `key`, when `key` is an object
    /// under the root of a database. The caller checks the value.
    #[must_use]
    pub fn member<'k>(&self, base: &str, key: &'k str) -> Option<&'k str> {
        let rest = key.strip_prefix(&self.listing_prefix(base))?;
        let mut parts = rest.splitn(self.after.len() + 2, '/');
        let id = parts.next().filter(|id| !id.is_empty())?;
        for literal in &self.after {
            if parts.next()? != literal {
                return None;
            }
        }
        parts.next().filter(|object| !object.is_empty())?;
        Some(id)
    }

    /// Check the template against the replication root `base` of the
    /// fleet. A template without `{base}` can put a root at or above
    /// `base`, or in the keys of the control database or of another fleet.
    /// For a named fleet (`<control>/fleets/<name>`), the check also uses
    /// the control root.
    ///
    /// # Errors
    ///
    /// [`FleetLayoutError::InvalidReplicaKey`] for such a template.
    pub fn check_base(&self, base: &str) -> Result<(), FleetLayoutError> {
        let base = base.trim_end_matches('/');
        let prefix = self.prefix(base);
        let refuse = |reason: String| {
            Err(FleetLayoutError::InvalidReplicaKey {
                template: self.raw.clone(),
                reason,
            })
        };
        let under = |dir: &str| prefix == dir || prefix.starts_with(&format!("{dir}/"));
        if base == prefix || base.starts_with(&format!("{prefix}/")) {
            return refuse(format!(
                "the roots go under {prefix:?}, at or above the replication root {base:?}"
            ));
        }
        if prefix == format!("{base}/fleet") {
            return refuse(format!(
                "the roots go under {prefix:?} and meet the default layout"
            ));
        }
        if let Some(reserved) = RESERVED_AFTER_BASE
            .iter()
            .find(|name| under(&format!("{base}/{name}")))
        {
            return refuse(format!(
                "the roots go under {base:?}/{reserved}, which holds the keys of the control \
                 database or of named fleets"
            ));
        }
        // A named fleet: its roots also stay out of the keys of the control
        // database, of the default fleet and of the other named fleets.
        if let Some(control) = control_root(base) {
            let other = ["generations", "epochs", "fleet", "fleets"]
                .iter()
                .map(|name| format!("{control}/{name}"))
                .find(|dir| under(dir) && !prefix.starts_with(&format!("{base}/")));
            if let Some(dir) = other {
                return refuse(format!(
                    "the roots go under {dir:?}, which holds the keys of the control database \
                     or of another fleet"
                ));
            }
        }
        Ok(())
    }
}

/// The control root of `base`, when `base` is the base of a named fleet:
/// `<control>/fleets/<name>`.
fn control_root(base: &str) -> Option<&str> {
    let (rest, name) = base.rsplit_once('/')?;
    let control = rest.strip_suffix("/fleets")?;
    super::FleetName::parse(name).ok().map(|_| control)
}

impl fmt::Display for ReplicaKeyTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

/// The root of `key` in the default layout: `<base>/fleet/tenant/<id>` or
/// `<base>/fleet/slot/<nnnnn>`.
#[must_use]
pub fn default_replica_root(base: &str, key: &FleetDbKey) -> String {
    let base = base.trim_end_matches('/');
    match key {
        FleetDbKey::Tenant { id, .. } => format!("{base}/fleet/tenant/{id}"),
        FleetDbKey::Slot(slot) => format!("{base}/fleet/slot/{slot:05}"),
    }
}

/// The prefix that lists every database of a fleet under `base`, with
/// `template` or with the default layout.
#[must_use]
pub fn replica_listing(base: &str, template: Option<&ReplicaKeyTemplate>) -> String {
    template.map_or_else(
        || format!("{}/fleet/", base.trim_end_matches('/')),
        |template| template.listing_prefix(base),
    )
}

/// Whether one listing prefix starts with the other. Two fleets with such
/// listings can write the same keys.
#[must_use]
pub fn listings_overlap(a: &str, b: &str) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_layout::TenantDbId;
    use proptest::prelude::*;

    fn tenant(id: &str) -> FleetDbKey {
        FleetDbKey::Tenant {
            id: TenantDbId::parse(id).unwrap(),
            slot: 7,
        }
    }

    fn tpl(raw: &str) -> ReplicaKeyTemplate {
        ReplicaKeyTemplate::parse(raw, FleetMode::Tenant).unwrap()
    }

    #[test]
    fn the_default_template_gives_the_default_roots() {
        let t = tpl("{base}/fleet/tenant/{tenant}");
        assert_eq!(
            t.root("app/prod/", &tenant("acme")),
            "app/prod/fleet/tenant/acme"
        );
        assert_eq!(
            t.root("app/prod", &tenant("acme")),
            default_replica_root("app/prod", &tenant("acme"))
        );
        let s = ReplicaKeyTemplate::parse("{base}/fleet/slot/{slot}", FleetMode::Slot).unwrap();
        assert_eq!(
            s.root("app/prod", &FleetDbKey::Slot(42)),
            "app/prod/fleet/slot/00042"
        );
        assert_eq!(t.listing_prefix("app/prod"), "app/prod/fleet/tenant/");
    }

    #[test]
    fn a_custom_template_renders_its_root() {
        let acme = tenant("acme");
        assert_eq!(
            tpl("{base}/tenants/{tenant}").root("legacy", &acme),
            "legacy/tenants/acme"
        );
        assert_eq!(
            tpl("legacy/tenants/{tenant}").root("any/base", &acme),
            "legacy/tenants/acme"
        );
        assert!(tpl("{base}/tenants/{tenant}").has_base());
        assert!(!tpl("legacy/tenants/{tenant}").has_base());
        assert_eq!(tpl("{base}/t/{tenant}/db").root("b/", &acme), "b/t/acme/db");
        assert_eq!(tpl("{base}/t/{tenant}/db").listing_prefix("b/"), "b/t/");
        assert_eq!(
            tpl("legacy/tenants/{tenant}").listing_prefix("x"),
            "legacy/tenants/"
        );
        let slots = ReplicaKeyTemplate::parse("{base}/s/{slot}", FleetMode::Slot).unwrap();
        assert_eq!(slots.root("b", &FleetDbKey::Slot(42)), "b/s/00042");
        assert_eq!(slots.mode(), FleetMode::Slot);
        assert_eq!(slots.to_string(), "{base}/s/{slot}");
    }

    #[test]
    fn a_key_of_the_other_mode_keeps_the_default_root() {
        let t = tpl("{base}/tenants/{tenant}");
        assert_eq!(t.root("b", &FleetDbKey::Slot(3)), "b/fleet/slot/00003");
        let s = ReplicaKeyTemplate::parse("{base}/s/{slot}", FleetMode::Slot).unwrap();
        assert_eq!(s.root("b", &tenant("acme")), "b/fleet/tenant/acme");
    }

    #[test]
    fn member_reads_the_id_of_an_object_under_a_root() {
        let t = tpl("legacy/tenants/{tenant}");
        assert_eq!(
            t.member("b", "legacy/tenants/acme/generations/g/x"),
            Some("acme")
        );
        assert_eq!(t.member("b", "legacy/tenants/acme/tombstone"), Some("acme"));
        for not_a_member in [
            "legacy/tenants/acme",
            "legacy/tenants/acme/",
            "legacy/tenants/",
            "legacy/tenantsx/acme/tombstone",
            "other/tenants/acme/tombstone",
            "legacy/tenants//tombstone",
        ] {
            assert_eq!(t.member("b", not_a_member), None, "{not_a_member}");
        }
        let suffixed = tpl("{base}/t/{tenant}/db");
        assert_eq!(suffixed.member("b", "b/t/acme/db/epochs/1"), Some("acme"));
        assert_eq!(suffixed.member("b", "b/t/acme/other/epochs/1"), None);
        assert_eq!(suffixed.member("b", "b/t/acme/db"), None);
        assert_eq!(suffixed.member("b", "b/t/acme/dbx/epochs/1"), None);
    }

    #[test]
    fn templates_that_break_a_rule_are_refused() {
        for (raw, mode) in [
            ("", FleetMode::Tenant),
            ("{base}", FleetMode::Tenant),
            ("{tenant}", FleetMode::Tenant),
            ("{base}/{tenant}", FleetMode::Tenant),
            ("{base}/generations/{tenant}", FleetMode::Tenant),
            ("{base}/epochs/x/{tenant}", FleetMode::Tenant),
            ("{base}/fleets/{tenant}", FleetMode::Tenant),
            ("{base}/fleet/{tenant}", FleetMode::Tenant),
            ("{base}/fleet/{slot}", FleetMode::Slot),
            ("/a/{tenant}", FleetMode::Tenant),
            ("a//{tenant}", FleetMode::Tenant),
            ("a/./{tenant}", FleetMode::Tenant),
            ("a/../{tenant}", FleetMode::Tenant),
            ("a/{tenant}/", FleetMode::Tenant),
            ("a/{tenant}/{tenant}", FleetMode::Tenant),
            ("a/{slot}", FleetMode::Tenant),
            ("a/{tenant}", FleetMode::Slot),
            ("a/{bucket}/{tenant}", FleetMode::Tenant),
            ("a/x{tenant}", FleetMode::Tenant),
            ("a/{base}/{tenant}", FleetMode::Tenant),
            ("a/b}/{tenant}", FleetMode::Tenant),
            ("a/\n/{tenant}", FleetMode::Tenant),
            ("legacy:tenants/{tenant}", FleetMode::Tenant),
            ("C:/{tenant}", FleetMode::Tenant),
            ("a\\b/{tenant}", FleetMode::Tenant),
            ("a/{tenant}/x:y", FleetMode::Tenant),
            ("a/b", FleetMode::Tenant),
        ] {
            let error = ReplicaKeyTemplate::parse(raw, mode).unwrap_err();
            assert!(
                matches!(error, FleetLayoutError::InvalidReplicaKey { .. }),
                "{raw:?}: {error}"
            );
            assert!(error.to_string().contains("replica_key"), "{error}");
        }
    }

    #[test]
    fn templates_that_follow_the_rules_parse() {
        for raw in [
            "{base}/fleet/tenant/{tenant}",
            "{base}/tenants/{tenant}",
            "legacy/tenants/{tenant}",
            "{base}/t/{tenant}/db",
            "{base}/t/{tenant}/generations",
        ] {
            assert_eq!(tpl(raw).as_str(), raw);
        }
    }

    #[test]
    fn a_root_at_or_above_the_base_is_refused() {
        let base = "legacy/prod";
        assert!(tpl("legacy/{tenant}").check_base(base).is_err());
        assert!(tpl("legacy/prod/{tenant}").check_base(base).is_err());
        assert!(tpl("legacy/prod/fleet/{tenant}").check_base(base).is_err());
        assert!(
            tpl("legacy/prod/generations/{tenant}")
                .check_base(base)
                .is_err()
        );
        assert!(tpl("legacy/prod/epochs/{tenant}").check_base(base).is_err());
        assert!(
            tpl("legacy/prod/fleets/x/{tenant}")
                .check_base(base)
                .is_err()
        );
        assert!(tpl("legacy/tenants/{tenant}").check_base(base).is_ok());
        assert!(tpl("legacy/prod/tenants/{tenant}").check_base(base).is_ok());
        assert!(tpl("{base}/tenants/{tenant}").check_base(base).is_ok());
        assert!(tpl("legacy/tenants/{tenant}").check_base("legacy").is_ok());
    }

    #[test]
    fn a_named_fleet_root_stays_out_of_the_control_keys() {
        let base = "app/prod/fleets/duck";
        for bad in [
            "app/prod/generations/{tenant}",
            "app/prod/epochs/{tenant}",
            "app/prod/fleet/tenant/{tenant}",
            "app/prod/fleet/x/{tenant}",
            "app/prod/fleets/other/x/{tenant}",
        ] {
            assert!(tpl(bad).check_base(base).is_err(), "{bad}");
        }
        for good in [
            "{base}/tenants/{tenant}",
            "app/prod/fleets/duck/t/{tenant}",
            "legacy/tenants/{tenant}",
            "app/prod/tenants/{tenant}",
        ] {
            assert!(tpl(good).check_base(base).is_ok(), "{good}");
        }
        assert!(
            tpl("app/prod/fleets/duck/x/{tenant}")
                .check_base("app/prod")
                .is_err(),
            "the default fleet stays out of named fleets"
        );
    }

    #[test]
    fn the_default_listing_is_the_fleet_directory() {
        assert_eq!(replica_listing("app/prod/", None), "app/prod/fleet/");
        assert_eq!(
            replica_listing("app/prod", Some(&tpl("{base}/tenants/{tenant}"))),
            "app/prod/tenants/"
        );
    }

    #[test]
    fn overlapping_replica_keys_are_refused() {
        assert!(listings_overlap("a/fleet/", "a/fleet/"));
        assert!(listings_overlap("a/", "a/fleet/"));
        assert!(listings_overlap("a/fleet/tenant/", "a/fleet/"));
        assert!(!listings_overlap("a/fleet/", "a/fleets/x/fleet/"));
        assert!(!listings_overlap("a/tenants/", "a/tenant/"));
    }

    /// A valid tenant id. The pattern alone also yields Windows device names
    /// such as `prn` and `con`, which `TenantDbId::parse` refuses, so those
    /// are filtered out rather than left to fail a round trip at random.
    fn id() -> impl Strategy<Value = String> {
        "[a-z0-9][a-z0-9_-]{0,12}"
            .prop_filter("a valid tenant id", |id| TenantDbId::parse(id).is_ok())
    }

    proptest! {
        #[test]
        fn replica_key_roots_are_disjoint(
            a in id(),
            b in id(),
            raw in prop::sample::select(vec![
                "{base}/tenants/{tenant}",
                "x/tenants/{tenant}",
                "{base}/t/{tenant}/db",
                "{base}/fleet/tenant/{tenant}",
            ]),
        ) {
            prop_assume!(a != b);
            let t = tpl(raw);
            let ra = format!("{}/", t.root("b", &tenant(&a)));
            let rb = format!("{}/", t.root("b", &tenant(&b)));
            prop_assert!(!ra.starts_with(&rb) && !rb.starts_with(&ra));
        }

        #[test]
        fn replica_key_slot_roots_round_trip(a in 0u16..16384, b in 0u16..16384) {
            let t = ReplicaKeyTemplate::parse("{base}/s/{slot}/db", FleetMode::Slot).unwrap();
            let root = t.root("b", &FleetDbKey::Slot(a));
            let marker = format!("{root}/tombstone");
            prop_assert_eq!(t.member("b", &marker), Some(&root[4..9]));
            if a != b {
                let other = format!("{}/", t.root("b", &FleetDbKey::Slot(b)));
                let mine = format!("{root}/");
                prop_assert!(!mine.starts_with(&other));
            }
        }

        #[test]
        fn replica_key_member_round_trips(
            a in id(),
            object in "[a-z0-9]{1,8}(/[a-z0-9]{1,8}){0,2}",
            raw in prop::sample::select(vec![
                "{base}/tenants/{tenant}",
                "x/tenants/{tenant}",
                "{base}/t/{tenant}/db",
            ]),
        ) {
            let t = tpl(raw);
            let key = format!("{}/{object}", t.root("b", &tenant(&a)));
            prop_assert!(key.starts_with(&t.listing_prefix("b")));
            prop_assert_eq!(t.member("b", &key), Some(a.as_str()));
        }
    }
}
