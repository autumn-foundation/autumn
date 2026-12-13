//! The Azure cutover script: credential and Redis removal, and rollback.

use super::*;

/// The `az` calls after the first PATCH that read the full app.
#[cfg(unix)]
fn full_reads_after_patch(calls: &str) -> usize {
    let patch_at = calls.find("az rest --method patch").unwrap_or(calls.len());
    calls[patch_at..]
        .matches("az containerapp show --name app --resource-group rg --output json")
        .count()
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_until_the_credentials_are_gone() {
    // A PATCH can return 202 Accepted, and a GET can still show the old
    // Succeeded state. The script must check that the change applied.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1"), ("STUB_PATCH_PENDING", "2")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(full_reads_after_patch(&calls) >= 3, "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_restarts_only_after_the_patch_applies() {
    // A restart before the PATCH applies would keep the old secrets.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_LATEST", "app--old"),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_PATCH_PENDING", "2"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let restart_at = calls.find("revision restart").expect("restart");
    assert!(full_reads_after_patch(&calls[..restart_at]) >= 3, "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_checks_the_registry_before_a_restart() {
    // The stale GET already has the identity and secret names, but not
    // the registry. A restart then could not pull the private image.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_LATEST", "app--old"),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_APP_LEGACY", "1"),
            ("STUB_APP_NO_REGISTRY", "1"),
            ("STUB_PATCH_PENDING", "2"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let restart_at = calls.find("revision restart").expect("restart");
    assert!(full_reads_after_patch(&calls[..restart_at]) >= 3, "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_checks_the_secret_identity_before_a_restart() {
    // The stale GET has the right secret names and Key Vault URLs, but
    // an old identity. Key Vault refs need the right identity.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_LATEST", "app--old"),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_APP_LEGACY", "1"),
            ("STUB_APP_STALE_SECRET_IDENTITY", "1"),
            ("STUB_PATCH_PENDING", "2"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let restart_at = calls.find("revision restart").expect("restart");
    assert!(full_reads_after_patch(&calls[..restart_at]) >= 3, "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_using_redis_before_terraform_removes_it() {
    // To turn Redis off, the app must stop using it while the cache
    // and the job's redis-url still exist. Terraform deletes them after.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--without-redis"],
        "acr.azurecr.io/app:t0",
        "Provisioned",
        true,
        0,
        &[("STUB_APP_REDIS", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let patches: Vec<&str> = bodies.lines().collect();
    assert_eq!(patches.len(), 2, "{bodies}");
    assert!(!patches[0].contains("AUTUMN_CACHE__"), "{}", patches[0]);
    assert!(
        patches[0].contains("\"redis-url\""),
        "the old revision still uses redis-url: {}",
        patches[0]
    );
    assert!(!patches[1].contains("\"redis-url\""), "{}", patches[1]);
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_sidecar_redis_refs_without_redis() {
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--without-redis"],
        "acr.azurecr.io/app:t0",
        "Provisioned",
        true,
        0,
        &[("STUB_APP_REDIS", "1"), ("STUB_SIDECAR_REDIS_REF", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let patches: Vec<&str> = bodies.lines().collect();
    assert_eq!(patches.len(), 2, "{bodies}");
    assert!(!patches[0].contains("SIDECAR_REDIS"), "{}", patches[0]);
    assert!(!patches[1].contains("\"redis-url\""), "{}", patches[1]);
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_init_container_redis_refs_without_redis() {
    // An init container env var refers to redis-url. The cutover removes
    // it like a sidecar's, and keeps the init container.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--without-redis"],
        "acr.azurecr.io/app:t0",
        "Provisioned",
        true,
        0,
        &[
            ("STUB_APP_REDIS", "1"),
            ("STUB_INIT_SECRET_REF", "redis-url"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let patches: Vec<&str> = bodies.lines().collect();
    assert_eq!(patches.len(), 2, "{bodies}");
    assert!(!patches[0].contains("INIT_DB"), "{}", patches[0]);
    assert!(patches[0].contains("\"migrate\""), "{}", patches[0]);
    assert!(!patches[1].contains("\"redis-url\""), "{}", patches[1]);
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_without_redis_on_a_scale_rule_ref() {
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--without-redis"],
        "acr.azurecr.io/app:t0",
        "Provisioned",
        true,
        0,
        &[
            ("STUB_APP_REDIS", "1"),
            ("STUB_SCALE_SECRET_REF", "redis-url"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("az rest --method patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_without_redis_on_a_registry_password_ref() {
    // A registry uses redis-url as its password. Removing the secret
    // would break the registry, so the script stops before any write.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--without-redis"],
        "acr.azurecr.io/app:t0",
        "Provisioned",
        true,
        0,
        &[
            ("STUB_APP_REDIS", "1"),
            ("STUB_APP_REGISTRY_PASSWORD_REF", "redis-url"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("az rest --method patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_until_redis_url_is_gone() {
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_REDIS", "1"), ("STUB_PATCH_PENDING", "2")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let second_patch_at = calls.rfind("az rest --method patch").unwrap();
    assert!(
        full_reads_after_patch(&calls[second_patch_at..]) >= 3,
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_redis_url_after_the_old_revision_stops() {
    // Redis is off now. The old revision still refers to redis-url, so
    // the secret stays until that revision is inactive.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_REDIS", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let patches: Vec<&str> = bodies.lines().collect();
    assert_eq!(patches.len(), 2, "{bodies}");
    assert!(patches[0].contains("\"redis-url\""), "{}", patches[0]);
    assert!(
        !patches[0].contains("AUTUMN_CACHE__REDIS__URL"),
        "{}",
        patches[0]
    );
    assert!(!patches[1].contains("\"redis-url\""), "{}", patches[1]);
    assert!(patches[1].contains("\"signing-secret\""), "{}", patches[1]);
    let first_patch_at = calls.find("az rest --method patch").unwrap();
    let second_patch_at = calls.rfind("az rest --method patch").unwrap();
    assert!(
        calls[first_patch_at..second_patch_at].contains("az containerapp revision list"),
        "the script must check the active revisions: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_sidecar_refs_before_the_secrets() {
    // A sidecar env var also refers to a managed secret. Stage 1 must
    // remove every reference, or Azure cannot delete the secret.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1"), ("STUB_SIDECAR_SECRET_REF", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let stage1 = bodies.lines().next().unwrap_or_default();
    assert!(!stage1.contains("database-url"), "{stage1}");
    assert!(stage1.contains("\"sidecar\""), "{stage1}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_init_container_refs_before_the_secrets() {
    // An init container env var also refers to a managed secret. Stage 1
    // removes it like a container's, and keeps the init container.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1"), ("STUB_INIT_SECRET_REF", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let stage1 = bodies.lines().next().unwrap_or_default();
    assert!(!stage1.contains("database-url"), "{stage1}");
    assert!(stage1.contains("\"migrate\""), "{stage1}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_on_a_scale_rule_secret_ref() {
    // The script cannot remove a scale rule's secret ref by itself
    // without changing what the app does. It stops before any write.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            ("STUB_SCALE_SECRET_REF", "database-url"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("az rest --method patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_credentials_after_a_canceled_first_cutover() {
    // The template has the real image, but the placeholder revision is
    // still the active one.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            (
                "STUB_ACTIVE_IMAGE",
                "mcr.microsoft.com/k8se/quickstart:latest",
            ),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(calls.contains("az rest --method patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_deletes_secrets_only_when_no_other_revision_is_active() {
    // After a canceled first cutover, the latest revision is the failed
    // one, but the placeholder is the active one. Stage 2 must wait
    // until only the stage 1 revision is active.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            (
                "STUB_ACTIVE_IMAGE",
                "mcr.microsoft.com/k8se/quickstart:latest",
            ),
            ("STUB_ACTIVE_LAG", "2"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let first_patch = calls.find("az rest --method patch").unwrap();
    let second_patch = calls.rfind("az rest --method patch").unwrap();
    assert!(first_patch < second_patch, "{calls}");
    assert!(
        calls[first_patch..second_patch]
            .matches("az containerapp revision list")
            .count()
            >= 3,
        "stage 2 must wait until the old revision is inactive: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_cleans_up_from_the_active_placeholder_template() {
    // After a canceled first cutover, the app template has the real
    // image, but the active revision runs the placeholder. Stage 1 must
    // deploy the placeholder: the real image cannot start without its
    // signing secret.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            (
                "STUB_ACTIVE_IMAGE",
                "mcr.microsoft.com/k8se/quickstart:latest",
            ),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let stage1 = bodies.lines().next().unwrap_or_default();
    assert!(
        stage1.contains("\"mcr.microsoft.com/k8se/quickstart:latest\""),
        "{stage1}"
    );
    assert!(!stage1.contains("acr.azurecr.io/app:t1"), "{stage1}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_retries_an_interrupted_credential_removal() {
    // An earlier --remove-credentials run sent its stage 1 PATCH: the
    // template is clean, but the active revision still refers to the
    // secrets. The retry must wait for the clean revision first.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            ("STUB_APP_TEMPLATE_CLEAN", "1"),
            ("STUB_ACTIVE_HAS_REFS", "1"),
            ("STUB_LATEST", "app--clean"),
            ("STUB_ACTIVE_LAG", "3"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    // The ingress restore after the removal is not a credential PATCH.
    let credential: Vec<&str> = bodies
        .lines()
        .filter(|line| !line.contains("\"ingress\""))
        .collect();
    assert_eq!(credential.len(), 1, "{bodies}");
    assert!(!credential[0].contains("\"template\""), "{bodies}");
    let patch_at = calls.find("az rest --method patch").unwrap();
    assert!(
        calls[..patch_at]
            .matches("az containerapp revision list")
            .count()
            >= 4,
        "stage 2 must wait until the clean revision is the only active one: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_for_a_scale_rule_ref_on_the_active_revision() {
    // The operator removed the secret ref from the scale rule. The
    // template is clean, but the active placeholder revision still has
    // the ref, so Azure cannot delete the secret yet. Stage 1 must wait
    // until the clean revision is the only active one.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            ("STUB_APP_TEMPLATE_CLEAN", "1"),
            ("STUB_ACTIVE_SCALE_REF", "1"),
            ("STUB_LATEST", "app--clean"),
            ("STUB_ACTIVE_LAG", "3"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(
        calls.contains("--revision app--old --query properties.template --output json"),
        "{calls}"
    );
    let patch_at = calls.find("az rest --method patch").unwrap();
    assert!(
        calls[..patch_at]
            .matches("az containerapp revision list")
            .count()
            >= 4,
        "stage 2 must wait until the clean revision is the only active one: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_for_a_scale_rule_identity_on_the_active_revision() {
    // The operator removed the scale rule that uses the job identity.
    // The template is clean, but the active placeholder revision still
    // has the rule. Stage 2 must wait until the clean revision is the
    // only active one before it removes the identity.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            ("STUB_APP_TEMPLATE_CLEAN", "1"),
            ("STUB_ACTIVE_SCALE_IDENTITY", "1"),
            ("STUB_LATEST", "app--clean"),
            ("STUB_ACTIVE_LAG", "3"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let patch_at = calls.find("az rest --method patch").unwrap();
    assert!(
        calls[..patch_at]
            .matches("az containerapp revision list")
            .count()
            >= 4,
        "stage 2 must wait until the clean revision is the only active one: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_closes_ingress_while_it_removes_credentials() {
    // An older placeholder with credentials can have open ingress. The
    // removal disables ingress first (after it saves it in the tags),
    // and sends it back only after the credentials are gone.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1"), ("STUB_INGRESS_EXTERNAL", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let save_at = calls.find("az tags-patch ").expect("save");
    let disable_at = calls.find("ingress disable").expect("disable");
    let first_patch = calls.find("az rest --method patch").expect("patch");
    let restore_at = calls
        .find("az ingress-patch external=true")
        .expect("restore");
    assert!(save_at < disable_at && disable_at < first_patch, "{calls}");
    assert!(
        calls.rfind("az rest --method patch").unwrap() < restore_at,
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_keeps_ingress_closed_when_the_removal_fails() {
    // A failed removal leaves credentials on the app, so ingress stays
    // disabled; the tags keep the snapshot for the next run.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            ("STUB_INGRESS_EXTERNAL", "1"),
            ("STUB_SCALE_SECRET_REF", "database-url"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(calls.contains("ingress disable"), "{calls}");
    assert!(!calls.contains("az ingress-patch external=true"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_records_the_copied_credentials_for_a_rollback() {
    // The first cutover records what it copies in tags, in the same
    // PATCH; a successful cutover removes them again.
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
    let cutover = bodies
        .lines()
        .find(|line| line.contains("\"template\""))
        .unwrap_or_else(|| panic!("{bodies}"));
    assert!(cutover.contains("\"autumn-copied-0\":\""), "{cutover}");
    let last = calls
        .lines()
        .rfind(|line| line.starts_with("az tags-patch "))
        .unwrap_or_default();
    assert!(last.contains("\"autumn-copied-0\":null"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_the_recorded_credentials() {
    // An interrupted first cutover copied queue-key on /kv-id-2, and the
    // job no longer has them. The tags still name them, so the removal
    // takes them off too.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1"), ("STUB_APP_COPIED", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let stage2 = bodies
        .lines()
        .rfind(|line| line.contains("\"secrets\""))
        .unwrap_or_else(|| panic!("{bodies}"));
    assert!(!stage2.contains("queue-key"), "{stage2}");
    assert!(!stage2.contains("\"/kv-id-2\":{}"), "{stage2}");
    assert!(stage2.contains("\"autumn-copied-0\":null"), "{stage2}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_a_legacy_identity_of_the_managed_credentials() {
    // The older placeholder's managed secrets and ACR entry use /old-id,
    // which the job no longer uses. That identity can still read the
    // vault, so the removal drops it with its ACR entry.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1"), ("STUB_APP_LEGACY_ID", "/old-id")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let stage2 = bodies
        .lines()
        .rfind(|line| line.contains("\"secrets\""))
        .unwrap_or_else(|| panic!("{bodies}"));
    assert!(!stage2.contains("\"/old-id\":{}"), "{stage2}");
    assert!(stage2.contains("\"registries\":[]"), "{stage2}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_closes_ingress_again_before_a_rollback() {
    // A first-cutover retry takes the restart path and opens ingress.
    // If the restart fails, the rollback must close ingress again
    // before it changes the template back to the placeholder.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            (
                "STUB_ACTIVE_IMAGE",
                "mcr.microsoft.com/k8se/quickstart:latest",
            ),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_APP_LEGACY", "1"),
            ("STUB_LATEST", "app--old"),
            ("STUB_RESTART_UNREADY", "1"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    let restart_at = calls.find("revision restart").expect("restart");
    let after = &calls[restart_at..];
    let disable_at = after
        .find("ingress disable")
        .unwrap_or_else(|| panic!("the rollback must close ingress: {calls}"));
    if let Some(patch_at) = after.find("az rest --method patch") {
        assert!(disable_at < patch_at, "{calls}");
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_reads_every_active_placeholder_before_cleanup() {
    // Two placeholder revisions are active; only the second one still
    // refers to the secrets. Stage 1 must wait for the clean revision.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            ("STUB_APP_TEMPLATE_CLEAN", "1"),
            ("STUB_TWO_PLACEHOLDERS", "1"),
            ("STUB_LATEST", "app--clean"),
            ("STUB_ACTIVE_LAG", "3"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(
        calls.contains("--revision app--old2 --query properties.template --output json"),
        "{calls}"
    );
    let patch_at = calls.find("az rest --method patch").unwrap();
    assert!(
        calls[..patch_at]
            .matches("az containerapp revision list")
            .count()
            >= 4,
        "stage 2 must wait until the clean revision is the only active one: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_rollback_closes_ingress_after_a_lost_open_response() {
    // Azure accepts the PATCH that opens ingress, but the script gets no
    // answer. The outcome is unknown, so a rollback must close ingress
    // again before it brings the placeholder template back.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_INGRESS_OPEN_LOST", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    let open_at = calls
        .find("az ingress-patch external=true")
        .expect("an open");
    let after = &calls[open_at..];
    let disable_at = after
        .find("ingress disable")
        .unwrap_or_else(|| panic!("the rollback must close ingress: {calls}"));
    let patch_at = after[1..]
        .find("az rest --method patch")
        .map_or(usize::MAX, |i| i + 1);
    assert!(disable_at < patch_at, "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_when_the_snapshots_exceed_the_tag_limit() {
    // Azure allows 50 tags. 50 of the operator's own leave no room for
    // the ingress snapshot (and, on a first cutover, the copied record),
    // so the script stops before any write, in both modes.
    for args in [&[][..], &["--remove-credentials"][..]] {
        let Some((status, calls, _)) = run_azure_cutover_with_args(
            args,
            "mcr.microsoft.com/k8se/quickstart:latest",
            "Provisioned",
            false,
            0,
            &[("STUB_APP_TAG_COUNT", "50"), ("STUB_APP_LEGACY", "1")],
        ) else {
            return;
        };
        assert!(!status.success(), "{args:?}: {calls}");
        assert!(!calls.contains("az tags-patch"), "{args:?}: {calls}");
        assert!(!calls.contains("ingress disable"), "{args:?}: {calls}");
        assert!(
            !calls.contains("az rest --method patch"),
            "{args:?}: {calls}"
        );
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_fits_the_snapshots_into_the_tag_limit() {
    // 48 own tags, one ingress part and one copied part: 50 tags fit.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_TAG_COUNT", "48")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_rollback_stops_when_ingress_cannot_close() {
    // The restart failed after this run opened ingress, and the disable
    // fails too. Stage 1 would put the placeholder behind open ingress
    // while the identity is still attached, so the rollback stops.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            (
                "STUB_ACTIVE_IMAGE",
                "mcr.microsoft.com/k8se/quickstart:latest",
            ),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_APP_LEGACY", "1"),
            ("STUB_LATEST", "app--old"),
            ("STUB_RESTART_UNREADY", "1"),
            ("STUB_INGRESS_DISABLE_FAILS", "1"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    let restart_at = calls.find("revision restart").expect("restart");
    let after = &calls[restart_at..];
    let disable_at = after.find("ingress disable").expect("a disable");
    assert!(
        !after[disable_at..].contains("az rest --method patch"),
        "no rollback PATCH after a failed disable: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_fails_when_ingress_does_not_come_back_after_removal() {
    // The credentials are gone, but the ingress PATCH fails. The app is
    // unreachable, so the run must not report success.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            ("STUB_INGRESS_EXTERNAL", "1"),
            ("STUB_INGRESS_OPEN_LOST", "1"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(calls.contains("az ingress-patch external=true"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_writes_a_copied_record_of_more_than_40_parts() {
    // A large copied record (over 40 parts) still fits the 50-tag
    // budget. The cutover writes it, instead of stopping after ingress
    // is disabled.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_COPIED_BIG", "250")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let cutover = bodies
        .lines()
        .find(|line| line.contains("\"template\""))
        .unwrap_or_else(|| panic!("{bodies}"));
    assert!(cutover.contains("\"autumn-copied-40\""), "{cutover}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_refuses_removal_while_a_real_revision_is_active() {
    // During a handoff, a real revision and the placeholder are both
    // active. The real revision needs the credentials, so standalone
    // removal stops before any write.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1"), ("STUB_ACTIVE_BOTH", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("az tags-patch"), "{calls}");
    assert!(!calls.contains("ingress disable"), "{calls}");
    assert!(!calls.contains("az rest --method patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_for_a_rotated_inline_secret_before_a_restart() {
    // The job's inline secret got a new value; image and env stay. The
    // app GET has no secret values, so it looks applied at once. The
    // script must see the new value in the secret list before it
    // restarts the revision.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_LATEST", "app--old"),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_JOB_INLINE_SECRET", "1"),
            ("STUB_INLINE_STALE", "3"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let patch_at = calls.find("az rest --method patch").expect("a PATCH");
    let restart_at = calls.find("revision restart").expect("a restart");
    assert!(
        calls[patch_at..restart_at]
            .matches("az containerapp secret list")
            .count()
            >= 4,
        "the restart must wait for the new value: {calls}"
    );
    // The value never goes on a command line.
    assert!(!calls.contains("tok-old"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_when_a_registry_password_is_a_managed_secret() {
    // An operator registry authenticates with a managed secret
    // (passwordSecretRef). Removal would delete that secret, so the
    // script stops before any write, in both modes.
    for args in [&[][..], &["--remove-credentials"][..]] {
        let Some((status, calls, _)) = run_azure_cutover_with_args(
            args,
            "mcr.microsoft.com/k8se/quickstart:latest",
            "Provisioned",
            false,
            0,
            &[
                ("STUB_APP_LEGACY", "1"),
                ("STUB_APP_REGISTRY_PASSWORD_REF", "1"),
            ],
        ) else {
            return;
        };
        assert!(!status.success(), "{args:?}: {calls}");
        assert!(!calls.contains("az tags-patch"), "{args:?}: {calls}");
        assert!(!calls.contains("ingress disable"), "{args:?}: {calls}");
        assert!(
            !calls.contains("az rest --method patch"),
            "{args:?}: {calls}"
        );
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_when_a_sidecar_pulls_from_the_acr() {
    // A sidecar pulls its image from the same ACR. Removal drops the
    // ACR registry entry, so the sidecar could not pull again; the
    // script stops before any write, in both modes.
    for args in [&[][..], &["--remove-credentials"][..]] {
        let Some((status, calls, _)) = run_azure_cutover_with_args(
            args,
            "mcr.microsoft.com/k8se/quickstart:latest",
            "Provisioned",
            false,
            0,
            &[("STUB_APP_LEGACY", "1"), ("STUB_SIDECAR_ACR", "1")],
        ) else {
            return;
        };
        assert!(!status.success(), "{args:?}: {calls}");
        assert!(!calls.contains("az tags-patch"), "{args:?}: {calls}");
        assert!(!calls.contains("ingress disable"), "{args:?}: {calls}");
        assert!(
            !calls.contains("az rest --method patch"),
            "{args:?}: {calls}"
        );
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_rejects_a_revision_with_rewritten_secret_refs() {
    // Azure can provision a revision whose secret refs point at a secret
    // the app does not have. The script checks the new revision's env
    // before it trusts it: a first cutover fails and rolls back, and
    // ingress never opens.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_REVISION_REWRITTEN", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("az ingress-patch external=true"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_rejects_a_revision_with_rewritten_init_container_refs() {
    // The same rewrite in an init container: the revision cannot start
    // either, so the check covers init containers too.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_REVISION_INIT_REWRITTEN", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("az ingress-patch external=true"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_when_an_active_placeholder_has_an_acr_sidecar() {
    // The template no longer has the ACR sidecar, but the active
    // placeholder revision does, and stage 1 starts from that revision.
    // The script stops before any write, in both modes.
    for args in [&[][..], &["--remove-credentials"][..]] {
        let Some((status, calls, _)) = run_azure_cutover_with_args(
            args,
            "mcr.microsoft.com/k8se/quickstart:latest",
            "Provisioned",
            false,
            0,
            &[("STUB_APP_LEGACY", "1"), ("STUB_ACTIVE_SIDECAR_ACR", "1")],
        ) else {
            return;
        };
        assert!(!status.success(), "{args:?}: {calls}");
        assert!(!calls.contains("az tags-patch"), "{args:?}: {calls}");
        assert!(!calls.contains("ingress disable"), "{args:?}: {calls}");
        assert!(
            !calls.contains("az rest --method patch"),
            "{args:?}: {calls}"
        );
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_opens_ingress_only_when_the_placeholder_is_inactive() {
    // Provisioned is not ready: Azure keeps the placeholder active until
    // the new revision scales and passes its probes. Ingress then could
    // wake the placeholder, which now has the identity and secrets.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_ACTIVE_LAG", "2")],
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
            >= 3,
        "ingress must wait until the new revision is the only active one: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_retries_after_a_failed_cleanup_revision() {
    // An earlier run sent the stage 1 PATCH, and its clean revision
    // failed. The template is clean, so the retry must force a fresh
    // revision instead of waiting on the failed one forever.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            ("STUB_APP_TEMPLATE_CLEAN", "1"),
            ("STUB_ACTIVE_HAS_REFS", "1"),
            ("STUB_LATEST_FAILED", "app--clean"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    // The ingress restore after the removal is not a credential PATCH.
    let patches: Vec<&str> = bodies
        .lines()
        .filter(|line| !line.contains("\"ingress\""))
        .collect();
    assert_eq!(patches.len(), 2, "{bodies}");
    assert!(
        patches[0].contains("AUTUMN_CREDENTIAL_CLEANUP"),
        "the template must change, so Azure makes a new revision: {}",
        patches[0]
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_reports_a_later_deploy_only_when_it_serves() {
    // Provisioned is not ready. Until the new revision is the only active
    // one, the old image still serves, so the deploy is not done yet.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[("STUB_ACTIVE_LAG", "2")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let patch_at = calls.find("az rest --method patch").unwrap();
    assert!(
        calls[patch_at..]
            .matches("az containerapp revision list")
            .count()
            >= 3,
        "a later deploy must wait until the new revision is the only active one: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_keeps_credentials_on_a_release_from_another_registry() {
    // A real release can come from GHCR or Docker Hub. Only the bootstrap
    // image is the placeholder.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "ghcr.io/acme/app:v1",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("az rest --method patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_treats_a_release_from_another_registry_as_released() {
    let Some((status, calls, _)) =
        run_azure_cutover("ghcr.io/acme/app:v1", "Provisioned", false, 0, &[])
    else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(
        !calls.contains("ingress disable"),
        "a real release keeps serving: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_honors_a_custom_bootstrap_image() {
    let Some((status, calls, _)) = run_azure_cutover(
        "example.io/placeholder:1",
        "Provisioned",
        false,
        0,
        &[("AZURE_BOOTSTRAP_IMAGE", "example.io/placeholder:1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(calls.contains("ingress disable"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_retries_a_canceled_first_cutover_as_a_first_cutover() {
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[(
            "STUB_ACTIVE_IMAGE",
            "mcr.microsoft.com/k8se/quickstart:latest",
        )],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(calls.contains("ingress disable"), "{calls}");
    assert!(
        calls.contains("replica list --name app --resource-group rg --revision app--old"),
        "the script must wait for the active placeholder revision: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_keeps_credentials_on_a_released_app() {
    // A real release needs its credentials.
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("az rest --method patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_rollback_removes_the_job_identity_next_to_an_own_one() {
    // The pre-cutover app has only its own identity. Merge-patch keeps
    // an omitted key, so the rollback must set the job identity to null.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Failed",
        false,
        0,
        &[("STUB_APP_OWN_IDENTITY", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    let rollback = credentials_body(&bodies);
    assert!(
        rollback.contains(
            "\"/subscriptions/s/resourceGroups/rg/providers/Microsoft.ManagedIdentity/userAssignedIdentities/id\":null"
        ),
        "the rollback must remove the job identity: {rollback}"
    );
    assert!(
        rollback.contains("\"/other\":{}"),
        "the rollback must keep the own identity: {rollback}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_rollback_removes_legacy_credentials() {
    // A failed first cutover of an app made by the old template must
    // not put the job's credentials back.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Failed",
        false,
        0,
        &[("STUB_APP_LEGACY", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    let rollback = credentials_body(&bodies);
    assert!(rollback.contains("\"type\":\"None\""), "{rollback}");
    assert!(
        !rollback.contains("signing-secret") && !rollback.contains("AUTUMN_DATABASE__PRIMARY_URL"),
        "{rollback}"
    );
}
