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
//! Rules (`verification/fleet_replica_key.rs` proves the key rules):
//!
//! - Segments are split on `/`. No segment is empty, `.` or `..`.
//! - `{base}` is the replication root of the fleet. It can only be the
//!   first segment. Without it, the keys do not change with the profile.
//! - The template has one key placeholder, as a full segment: `{tenant}`
//!   for `mode = "tenant"`, `{slot}` (five digits) for `mode = "slot"`.
//! - At least one literal segment comes before the placeholder.
//! - The first segment after `{base}` is not `generations`, `epochs` or
//!   `fleets`, and `{base}/fleet/{tenant}` is refused. These keys belong to
//!   the control database, to named fleets and to the default layout.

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

    /// Check the template against the replication root `base`. A template
    /// without `{base}` can put a root at or above `base`, or in the keys
    /// of the control database.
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
        Ok(())
    }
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
            tpl("{base}/tenants/{tenant}").root("littleguy", &acme),
            "littleguy/tenants/acme"
        );
        assert_eq!(
            tpl("littleguy/tenants/{tenant}").root("any/base", &acme),
            "littleguy/tenants/acme"
        );
        assert_eq!(tpl("{base}/t/{tenant}/db").root("b/", &acme), "b/t/acme/db");
        assert_eq!(tpl("{base}/t/{tenant}/db").listing_prefix("b/"), "b/t/");
        assert_eq!(
            tpl("littleguy/tenants/{tenant}").listing_prefix("x"),
            "littleguy/tenants/"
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
        let t = tpl("littleguy/tenants/{tenant}");
        assert_eq!(
            t.member("b", "littleguy/tenants/acme/generations/g/x"),
            Some("acme")
        );
        assert_eq!(
            t.member("b", "littleguy/tenants/acme/tombstone"),
            Some("acme")
        );
        for not_a_member in [
            "littleguy/tenants/acme",
            "littleguy/tenants/acme/",
            "littleguy/tenants/",
            "littleguy/tenantsx/acme/tombstone",
            "other/tenants/acme/tombstone",
            "littleguy/tenants//tombstone",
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
            "littleguy/tenants/{tenant}",
            "{base}/t/{tenant}/db",
            "{base}/t/{tenant}/generations",
        ] {
            assert_eq!(tpl(raw).as_str(), raw);
        }
    }

    #[test]
    fn a_root_at_or_above_the_base_is_refused() {
        let base = "littleguy/prod";
        assert!(tpl("littleguy/{tenant}").check_base(base).is_err());
        assert!(tpl("littleguy/prod/{tenant}").check_base(base).is_err());
        assert!(
            tpl("littleguy/prod/fleet/{tenant}")
                .check_base(base)
                .is_err()
        );
        assert!(
            tpl("littleguy/prod/generations/{tenant}")
                .check_base(base)
                .is_err()
        );
        assert!(
            tpl("littleguy/prod/epochs/{tenant}")
                .check_base(base)
                .is_err()
        );
        assert!(
            tpl("littleguy/prod/fleets/x/{tenant}")
                .check_base(base)
                .is_err()
        );
        assert!(tpl("littleguy/tenants/{tenant}").check_base(base).is_ok());
        assert!(
            tpl("littleguy/prod/tenants/{tenant}")
                .check_base(base)
                .is_ok()
        );
        assert!(tpl("{base}/tenants/{tenant}").check_base(base).is_ok());
        assert!(
            tpl("littleguy/tenants/{tenant}")
                .check_base("littleguy")
                .is_ok()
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

    fn id() -> impl Strategy<Value = String> {
        "[a-z0-9][a-z0-9_-]{0,12}"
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
