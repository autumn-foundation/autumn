//! The Azure cutover script: ingress and scale rules.

use super::*;

/// The PATCH body that removes the credentials: the last one that sets
/// an identity.
#[cfg(unix)]
pub(super) fn credentials_body(bodies: &str) -> &str {
    bodies
        .lines()
        .rfind(|body| body.contains("\"identity\""))
        .unwrap_or_default()
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_keeps_the_ingress_settings_on_the_first_cutover() {
    // `az containerapp ingress enable` builds a new ingress object and
    // drops custom domains. The script sends the saved ingress back.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let ingress = bodies
        .lines()
        .find(|body| body.contains("\"ingress\""))
        .unwrap_or_else(|| panic!("{bodies}"));
    assert!(ingress.contains("\"www.example.com\""), "{ingress}");
    assert!(ingress.contains("\"external\":true"), "{ingress}");
    assert!(!ingress.contains("fqdn"), "fqdn is read-only: {ingress}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_leaves_open_ingress_alone_on_a_later_deploy() {
    let Some((status, calls, bodies)) =
        run_azure_cutover("acr.azurecr.io/app:t0", "Provisioned", false, 0, &[])
    else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(!bodies.contains("\"ingress\""), "{bodies}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_until_the_ingress_is_external() {
    // The ingress is internal-only. A stale GET still shows it after the
    // PATCH, so the script must wait until it shows external = true.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[("STUB_INGRESS_INTERNAL", "1"), ("STUB_PATCH_PENDING", "2")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let ingress_at = calls
        .find("az ingress-patch external=true")
        .unwrap_or_else(|| panic!("{calls}"));
    assert!(
        calls[ingress_at..]
            .matches("az containerapp show --name app --resource-group rg --output json")
            .count()
            >= 3,
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_on_a_custom_scale_rule_before_the_first_cutover() {
    // Without ingress, only a custom scale rule can start the placeholder
    // again. Then zero replicas is no proof, so the script stops first.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_SCALE_SECRET_REF", "queue-connection")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("az rest --method patch"), "{calls}");
    assert!(!calls.contains("ingress disable"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_checks_the_scale_rules_of_the_active_revision() {
    // The template has only the HTTP rule now, but the active placeholder
    // revision still has the custom rule. That rule can start it again.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_ACTIVE_SCALE_RULE", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(
        calls.contains("--revision app--old --query properties.template.scale --output json"),
        "{calls}"
    );
    assert!(!calls.contains("az rest --method patch"), "{calls}");
    assert!(!calls.contains("ingress disable"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_uses_the_acr_registry_identity() {
    // The job lists an operator-added registry before the ACR. The app
    // must get the identity of the ACR registry.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_JOB_EXTRA_REGISTRY", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let cutover = bodies.lines().next().unwrap_or_default();
    assert!(!cutover.contains("/other-id"), "{cutover}");
    assert!(
        cutover.contains("\"server\":\"acr.azurecr.io\",\"identity\":\"/subscriptions/s/resourceGroups/rg/providers/Microsoft.ManagedIdentity/userAssignedIdentities/id\""),
        "{cutover}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_rollback_keeps_external_ingress_that_was_open() {
    // The placeholder had external ingress before the cutover. The
    // rollback restores it as it was.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Failed",
        false,
        0,
        &[("STUB_INGRESS_EXTERNAL", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    let last = bodies.lines().last().unwrap_or_default();
    assert!(last.contains("\"external\":true"), "{last}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_rollback_waits_for_its_own_cleanup_before_the_ingress() {
    // Azure accepted the cutover PATCH, but the response was lost, and
    // the first reads after each PATCH still show the state before it:
    // the placeholder without credentials. That state does not prove
    // that the cleanup applied. The rollback waits until the app shows
    // the marker of its own cleanup PATCH, and only then sends the saved
    // (open) ingress back.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_INGRESS_EXTERNAL", "1"),
            ("STUB_CUTOVER_LOST", "1"),
            ("STUB_PATCH_PENDING", "3"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    let before_open = calls
        .split("az ingress-patch external=true")
        .next()
        .unwrap_or_default();
    assert!(before_open.len() < calls.len(), "{calls}");
    let after_cleanup = before_open
        .rsplit("az rest --method patch")
        .nth(1)
        .unwrap_or_else(|| panic!("{calls}"));
    // Three stale reads, then the read that shows the cleanup.
    assert!(
        after_cleanup
            .matches("az containerapp show --name app --resource-group rg --output json")
            .count()
            >= 4,
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_restores_the_ingress_when_the_disable_reports_a_failure() {
    // The disable can apply although az reports a failure (a lost
    // response). The script stops before any other write, and sends the
    // saved (open) ingress back, so the app does not stay offline. In
    // both modes.
    for (args, legacy) in [(&[][..], ""), (&["--remove-credentials"][..], "1")] {
        let mut env = vec![
            ("STUB_INGRESS_EXTERNAL", "1"),
            ("STUB_INGRESS_DISABLE_LOST", "1"),
        ];
        if !legacy.is_empty() {
            env.push(("STUB_APP_LEGACY", legacy));
        }
        let Some((status, calls, bodies)) = run_azure_cutover_with_args(
            args,
            "mcr.microsoft.com/k8se/quickstart:latest",
            "Provisioned",
            false,
            0,
            &env,
        ) else {
            return;
        };
        assert!(!status.success(), "{args:?}: {calls}");
        let after_disable = calls
            .split("az containerapp ingress disable")
            .nth(1)
            .unwrap_or_else(|| panic!("{args:?}: {calls}"));
        assert!(
            after_disable.contains("az ingress-patch external=true"),
            "{args:?}: {calls}"
        );
        assert!(!bodies.contains("acr.azurecr.io/app:t1"), "{bodies}");
        assert!(!bodies.contains("AUTUMN_CREDENTIAL_CLEANUP"), "{bodies}");
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_fails_when_it_cannot_remove_the_recovery_tags() {
    // The release runs, but the tags with the ingress snapshot and the
    // copied record stay. A later run would prefer that stale snapshot,
    // so the run fails and says so. It does not roll the release back.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_TAGS_CLEAR_FAILS", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(calls.contains("az ingress-patch external=true"), "{calls}");
    assert!(!bodies.contains("AUTUMN_CREDENTIAL_CLEANUP"), "{bodies}");
    assert!(!bodies.contains("\"type\":\"None\""), "{bodies}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_restores_the_ingress_after_a_failed_first_cutover() {
    // The first cutover disabled ingress. After the rollback removed the
    // credentials, the saved ingress (still closed) comes back.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Failed",
        false,
        0,
        &[],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    let last = bodies.lines().last().unwrap_or_default();
    assert!(last.contains("\"ingress\""), "{bodies}");
    assert!(last.contains("\"external\":false"), "{last}");
    assert!(last.contains("\"www.example.com\""), "{last}");
    assert!(!calls.contains("ingress-patch external=true"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_for_activation_on_an_interrupted_retry() {
    // An earlier first cutover made the real revision but was cut off
    // before it became active. The same-tag retry must still wait until
    // it is the only active one before ingress opens.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_ENV_FULL", "1"),
            (
                "STUB_ACTIVE_IMAGE",
                "mcr.microsoft.com/k8se/quickstart:latest",
            ),
            ("STUB_LATEST", "app--real"),
            ("STUB_ACTIVE_LAG", "2"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let patch_at = calls.find("az rest --method patch").unwrap();
    let ingress_at = calls
        .find("az ingress-patch external=true")
        .unwrap_or_else(|| panic!("{calls}"));
    assert!(
        calls[patch_at..ingress_at]
            .matches("az containerapp revision list")
            .count()
            >= 2,
        "the retry must wait until the real revision is the only active one: {calls}"
    );
}
