use autumn_web::graph::grants::QualifiedName;

use super::{CheckStatus, database_roles_verdict};
use crate::db::grants::{Access, RoleProbe};

fn t(name: &str) -> QualifiedName {
    QualifiedName::new("public", name)
}

fn probe() -> RoleProbe {
    RoleProbe {
        boundary: "marketing".into(),
        role: "marketing".into(),
        connected_as: Ok("marketing".into()),
        allowed: vec![(t("campaigns"), Access::Allowed)],
        denied: vec![
            (t("contacts"), Access::Denied),
            (t("deals"), Access::Denied),
        ],
        ..RoleProbe::default()
    }
}

#[test]
fn a_write_privilege_outside_the_grant_fails() {
    let mut p = probe();
    p.denied[0].1 = Access::Writable;
    p.exceeds_grant = vec![t("accounts")];
    let result = database_roles_verdict(&[p]);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap();
    assert!(
        detail.contains("reads or changes 1 table(s) outside its grant: public.contacts"),
        "{detail}"
    );
    assert!(
        detail.contains(
            "has a right that the grant does not give on 1 `may_read`/`may_write` \
                 table(s): public.accounts"
        ),
        "{detail}"
    );
}

#[test]
fn a_read_all_data_membership_fails() {
    let mut p = probe();
    p.member_of = vec!["pg_read_all_data".into()];
    let result = database_roles_verdict(&[p]);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap();
    assert!(
        detail.contains("is a member of pg_read_all_data, which reaches every table"),
        "{detail}"
    );
}

#[test]
fn create_rights_and_memberships_warn() {
    let mut p = probe();
    p.creates_in = vec!["public".into()];
    p.member_of = vec!["app_owner".into()];
    let result = database_roles_verdict(&[p]);
    assert_eq!(result.status, CheckStatus::Warn);
    let detail = result.detail.unwrap();
    assert!(
        detail.contains("can create objects in schema(s): public"),
        "{detail}"
    );
    assert!(detail.contains("member of role(s) app_owner"), "{detail}");
}

#[test]
fn every_denied_table_refused_passes() {
    let result = database_roles_verdict(&[probe()]);
    assert_eq!(result.status, CheckStatus::Pass);
    assert_eq!(
        result.detail.as_deref(),
        Some("marketing: 1 of 1 granted table(s) readable; 2 of 2 other table(s) denied")
    );
}

#[test]
fn a_readable_table_outside_the_grant_fails() {
    let mut p = probe();
    p.denied[1].1 = Access::Allowed;
    let result = database_roles_verdict(&[p]);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap();
    assert!(
        detail.contains("marketing: reads or changes 1 table(s) outside its grant: public.deals"),
        "{detail}"
    );
}

#[test]
fn connection_and_grant_problems_warn() {
    let mut unreachable = probe();
    unreachable.connected_as = Err("no [database.roles.marketing] in autumn.toml".into());
    let mut wrong_user = probe();
    wrong_user.boundary = "billing".into();
    wrong_user.role = "billing".into();
    wrong_user.connected_as = Ok("postgres".into());
    let mut closed = probe();
    closed.boundary = "core".into();
    closed.allowed[0].1 = Access::Denied;
    closed.denied[0].1 = Access::Error("relation does not exist".into());
    let result = database_roles_verdict(&[unreachable, wrong_user, closed]);
    assert_eq!(result.status, CheckStatus::Warn);
    let detail = result.detail.unwrap();
    for needle in [
        "marketing: cannot connect as `marketing`: no [database.roles.marketing]",
        "billing: connects as `postgres`, not `billing`",
        "core: cannot read 1 table(s) of its grant: public.campaigns",
        "core: could not check 1 table(s): public.contacts",
    ] {
        assert!(detail.contains(needle), "{needle}: {detail}");
    }
}

#[test]
fn a_leak_beats_a_warning() {
    let mut leak = probe();
    leak.denied[0].1 = Access::Allowed;
    let mut unreachable = probe();
    unreachable.connected_as = Err("down".into());
    assert_eq!(
        database_roles_verdict(&[unreachable, leak]).status,
        CheckStatus::Fail
    );
}
