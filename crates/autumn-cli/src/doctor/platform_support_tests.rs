use super::{CheckStatus, check_platform_support_impl};
use crate::platform::{SupportTier, WINDOWS_PREREQUISITES};

#[test]
fn windows_reports_tier_status_and_flags_prerequisites() {
    let detail = check_platform_support_impl("windows")
        .detail
        .expect("a detail line");
    assert!(detail.contains("Tier 1"), "{detail}");
    assert!(detail.contains("Tier 2"), "{detail}");
    // `--passkeys` needs no OpenSSL, so no vcpkg, since `webauthn-rs` 0.6.
    assert!(!detail.contains("vcpkg"), "{detail}");
    assert!(detail.contains("WSL2"), "{detail}");
    for prerequisite in WINDOWS_PREREQUISITES {
        assert!(
            detail.contains(prerequisite.subject),
            "prerequisite `{}` is not reported: {detail}",
            prerequisite.subject
        );
    }
}

#[test]
fn windows_names_every_tier_two_command_so_nothing_is_a_surprise() {
    let detail = check_platform_support_impl("windows")
        .detail
        .expect("a detail line");
    for command in crate::platform::commands_in_tier(SupportTier::Wsl2) {
        assert!(
            detail.contains(command),
            "Tier 2 command `{command}` missing from doctor output: {detail}"
        );
    }
}

#[test]
fn unix_platforms_pass_with_every_journey_native() {
    for os in ["linux", "macos"] {
        let result = check_platform_support_impl(os);
        assert_eq!(result.status, CheckStatus::Pass, "{os} should pass");
        let detail = result.detail.unwrap_or_default();
        assert!(
            detail.contains("natively"),
            "{os} detail should say every journey is native: {detail}"
        );
        assert!(
            !detail.contains("WSL2"),
            "{os} must not mention WSL2: {detail}"
        );
    }
}

#[test]
fn the_check_is_named_so_json_consumers_can_key_on_it() {
    assert_eq!(
        check_platform_support_impl("windows").name,
        "platform_support"
    );
    assert_eq!(
        check_platform_support_impl("linux").name,
        "platform_support"
    );
}

#[test]
fn windows_does_not_fail_doctor_strict() {
    // `--strict` fails on any warning, so Windows must Pass outright: it is a supported platform
    // and `doctor` is itself a Tier 1 command.
    let result = check_platform_support_impl("windows");
    assert_eq!(result.status, CheckStatus::Pass);
    let summary = super::compute_summary(std::slice::from_ref(&result));
    assert_eq!(
        super::exit_code(&summary, true),
        0,
        "platform_support must not fail `doctor --strict` on Windows"
    );
}

#[test]
fn the_windows_detail_carries_the_policy_pointer_itself() {
    // `format_check_line` prints `hint` only on warn/fail, so a passing check's pointer must
    // be in `detail`.
    let detail = check_platform_support_impl("windows")
        .detail
        .expect("a detail line");
    assert!(detail.contains("platform-support.md"), "{detail}");
}
