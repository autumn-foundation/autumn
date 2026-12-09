//! The Azure cutover script: revisions, identities and the app container.

use super::*;

#[cfg(unix)]
#[test]
fn azure_cutover_script_reads_the_active_revisions_again_when_none_is_listed() {
    // During a handoff, Azure can list no active revision. That says
    // nothing about a real release, so the script reads the list again.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_ACTIVE_EMPTY_FIRST", "2")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let disable_at = calls.find("ingress disable").expect("first cutover");
    assert!(
        calls[..disable_at]
            .matches("az containerapp revision list")
            .count()
            >= 3,
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_when_no_active_revision_is_listed() {
    // Without an active revision, the script cannot tell a placeholder
    // from a real release. It stops before any write, in both modes.
    for args in [&[][..], &["--remove-credentials"][..]] {
        let Some((status, calls, _)) = run_azure_cutover_with_args(
            args,
            "acr.azurecr.io/app:t0",
            "Provisioned",
            false,
            0,
            &[
                ("STUB_ACTIVE_EMPTY_FIRST", "always"),
                ("STUB_APP_LEGACY", "1"),
            ],
        ) else {
            return;
        };
        assert!(!status.success(), "{args:?}: {calls}");
        assert!(!calls.contains("ingress disable"), "{args:?}: {calls}");
        assert!(
            !calls.contains("az rest --method patch"),
            "{args:?}: {calls}"
        );
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_keeps_the_filtered_job_secrets_private() {
    // With --without-redis, the script filters the job's secrets, which
    // hold inline values. Every temp file must stay readable by the
    // owner only, and so must the directory of the jq values.
    let tmpdir = TempDir::new().unwrap();
    let tmpdir_path = tmpdir.path().to_str().unwrap().to_string();
    let Some((status, calls, _)) = run_azure_cutover_with_args(
        &["--without-redis"],
        "acr.azurecr.io/app:t0",
        "Provisioned",
        true,
        0,
        &[
            ("STUB_JOB_INLINE_SECRET", "1"),
            ("STUB_TMP_MODES", "1"),
            ("TMPDIR", &tmpdir_path),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let modes: Vec<&str> = calls.lines().filter(|l| l.starts_with("mode ")).collect();
    assert!(!modes.is_empty(), "{calls}");
    assert!(
        modes.iter().any(|line| line.starts_with("mode drwx------")),
        "{calls}"
    );
    for line in modes {
        assert!(
            line.starts_with("mode -rw-------") || line.starts_with("mode drwx------"),
            "{line}\n{calls}"
        );
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_every_job_secret_from_the_placeholder() {
    // The operator added queue-key to the migration job, so the cutover
    // copied it to the app. --remove-credentials must remove it and the
    // env var that uses it, like the three generated secrets.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1"), ("STUB_JOB_CUSTOM_KV", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let stage1 = bodies
        .lines()
        .find(|line| line.contains("\"template\""))
        .unwrap_or_else(|| panic!("a stage 1 PATCH: {bodies}"));
    assert!(!stage1.contains("queue-key"), "{stage1}");
    let stage2 = bodies
        .lines()
        .find(|line| line.contains("\"secrets\""))
        .unwrap_or_else(|| panic!("a stage 2 PATCH: {bodies}"));
    assert!(!stage2.contains("queue-key"), "{stage2}");
    assert!(
        stage2.contains("api-key"),
        "the app's own secret stays: {stage2}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_saves_the_ingress_in_tags_before_it_disables_it() {
    // A runner that dies after the disable loses the shell variable.
    // The app's tags keep the snapshot; after ingress opens, the script
    // removes them and keeps the operator's own tags.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_INGRESS_EXTERNAL", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let tags: Vec<&str> = calls
        .lines()
        .filter(|line| line.starts_with("az tags-patch "))
        .collect();
    assert!(tags.len() >= 2, "{calls}");
    assert!(tags[0].contains("\"autumn-ingress-0\":\""), "{calls}");
    let disable_at = calls.find("ingress disable").expect("disable");
    let save_at = calls.find("az tags-patch ").unwrap();
    assert!(save_at < disable_at, "{calls}");
    let last = tags.last().unwrap();
    assert!(last.contains("\"autumn-ingress-0\":null"), "{calls}");
    assert!(!last.contains("team"), "{calls}");
    assert!(!bodies.contains("autumn-ingress"), "{bodies}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_restores_the_ingress_from_tags_after_an_interruption() {
    // An earlier first cutover disabled ingress and stopped. The retry
    // finds no ingress, but the tags hold the snapshot with the custom
    // domain, so the script sends that back.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_INGRESS_NONE", "1"), ("STUB_SAVED_INGRESS_TAGS", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let open = bodies
        .lines()
        .find(|line| line.contains("\"external\":true"))
        .unwrap_or_else(|| panic!("the script must open ingress: {bodies}"));
    assert!(open.contains("www.example.com"), "{open}");
    let last = calls
        .lines()
        .rfind(|line| line.starts_with("az tags-patch "))
        .unwrap_or_default();
    assert!(last.contains("\"autumn-ingress-0\":null"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_opens_a_missing_ingress_on_a_released_app() {
    // A first cutover stopped after the real revision took over, before
    // ingress came back. The snapshot in the tags says external, but the
    // live app has no ingress: the retry must open it.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_INGRESS_NONE", "1"),
            ("STUB_SAVED_INGRESS_TAGS", "external"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(calls.contains("az ingress-patch external=true"), "{calls}");
    let open = bodies
        .lines()
        .find(|line| line.contains("\"external\":true"))
        .unwrap_or_else(|| panic!("{bodies}"));
    assert!(open.contains("www.example.com"), "{open}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_restores_the_tagged_ingress_over_a_plain_open_one() {
    // A first cutover stopped after the real revision took over, before
    // ingress came back, and terraform apply then made a plain, open
    // ingress. The live ingress is external, but the tags still hold the
    // full snapshot (with the custom domain): the retry sends it back
    // before it removes the tags.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_INGRESS_PLAIN", "external"),
            ("STUB_SAVED_INGRESS_TAGS", "external"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(calls.contains("az ingress-patch external=true"), "{calls}");
    let open = bodies
        .lines()
        .find(|line| line.contains("\"external\":true"))
        .unwrap_or_else(|| panic!("{bodies}"));
    assert!(open.contains("www.example.com"), "{open}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_for_the_tagged_ingress_before_clearing_its_tags() {
    // As above, but the first reads after the PATCH still show the plain
    // ingress, which is open already. The script must wait until the app
    // shows the saved ingress (with the custom domain) before it removes
    // the tags: until then, the tags are the only copy.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_INGRESS_PLAIN", "external"),
            ("STUB_SAVED_INGRESS_TAGS", "external"),
            ("STUB_PATCH_PENDING", "2"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let after_open = calls
        .split("az ingress-patch external=true")
        .nth(1)
        .unwrap_or_else(|| panic!("{calls}"));
    let before_clear = after_open.split("az tags-patch").next().unwrap_or_default();
    // Two stale reads, then the read that shows the saved ingress.
    assert!(
        before_clear
            .matches("az containerapp show --name app --resource-group rg --output json")
            .count()
            >= 3,
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_on_min_replicas_above_zero() {
    // With min_replicas above zero, Azure starts the placeholder again
    // after the zero-replica check, and it would get the credentials.
    // The template and each active placeholder revision count.
    for flag in ["STUB_MIN_REPLICAS", "STUB_ACTIVE_MIN_REPLICAS"] {
        let Some((status, calls, _)) = run_azure_cutover(
            "mcr.microsoft.com/k8se/quickstart:latest",
            "Provisioned",
            false,
            0,
            &[(flag, "1")],
        ) else {
            return;
        };
        assert!(!status.success(), "{flag}: {calls}");
        assert!(!calls.contains("ingress disable"), "{flag}: {calls}");
        assert!(!calls.contains("az rest --method patch"), "{flag}: {calls}");
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_assigns_every_identity_of_the_job_secrets() {
    // A Key Vault job secret can use another user-assigned identity. The
    // app needs each one to read the secret.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_JOB_CUSTOM_KV", "1"),
            ("STUB_JOB_CUSTOM_KV_IDENTITY", "/kv-id-2"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let cutover = bodies
        .lines()
        .find(|line| line.contains("\"template\""))
        .unwrap_or_else(|| panic!("{bodies}"));
    assert!(cutover.contains("\"/kv-id-2\":{}"), "{cutover}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_every_identity_of_the_job_secrets() {
    // --remove-credentials drops the identity of a custom job secret too.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_LEGACY", "1"),
            ("STUB_JOB_CUSTOM_KV", "1"),
            ("STUB_JOB_CUSTOM_KV_IDENTITY", "/kv-id-2"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let stage2 = bodies
        .lines()
        .find(|line| line.contains("\"identity\":{"))
        .unwrap_or_else(|| panic!("{bodies}"));
    // No identity stays, so the type goes to None; /kv-id-2 is not kept.
    assert!(!stage2.contains("\"/kv-id-2\":{}"), "{stage2}");
    assert!(stage2.contains("\"type\":\"None\""), "{stage2}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_forces_a_fresh_revision_after_a_canceled_one() {
    // A canceled revision never provisions, like a failed one. A retry
    // with the same tag must make a fresh revision.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_LATEST_FAILED", "app--old"),
            ("STUB_LATEST_STATE", "Canceled"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(bodies.contains("AUTUMN_FORCE_REVISION"), "{bodies}");
    assert!(!calls.contains("revision restart"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_rollback_keeps_a_system_identity_that_was_there() {
    // The app had its own system identity before the cutover. The
    // cutover never turns it on, and the rollback keeps it.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Failed",
        false,
        0,
        &[
            ("STUB_JOB_CUSTOM_KV", "1"),
            ("STUB_JOB_CUSTOM_KV_IDENTITY", "/kv-id-2"),
            ("STUB_APP_SYSTEM_IDENTITY", "1"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    let removal = bodies
        .lines()
        .rfind(|line| line.contains("\"identity\":{") && !line.contains("\"template\""))
        .unwrap_or_else(|| panic!("{bodies}"));
    assert!(removal.contains("SystemAssigned"), "{removal}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_prefers_the_ingress_snapshot_in_tags() {
    // After a stop, terraform apply made a plain ingress again. The tags
    // still hold the full snapshot (with the custom domain), and that
    // one goes back.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_INGRESS_PLAIN", "1"),
            ("STUB_SAVED_INGRESS_TAGS", "1"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let open = bodies
        .lines()
        .find(|line| line.contains("\"external\":true"))
        .unwrap_or_else(|| panic!("{bodies}"));
    assert!(open.contains("www.example.com"), "{open}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_retries_after_a_canceled_cleanup_revision() {
    // A canceled clean revision never provisions, like a failed one.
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
            ("STUB_LATEST_STATE", "Canceled"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let first = bodies.lines().next().unwrap_or_default();
    assert!(first.contains("AUTUMN_CREDENTIAL_CLEANUP"), "{bodies}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_rejects_a_job_secret_on_the_system_identity() {
    // The job's system identity has the vault access; the app's system
    // identity is another principal and has none. The secret cannot
    // move to the app, so the script stops before any write.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_JOB_CUSTOM_KV", "1"),
            ("STUB_JOB_CUSTOM_KV_IDENTITY", "system"),
            ("STUB_INGRESS_EXTERNAL", "1"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("ingress disable"), "{calls}");
    assert!(!calls.contains("az rest --method patch"), "{calls}");
    assert!(!calls.contains("az tags-patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_when_an_operator_secret_shares_the_job_identity() {
    // An operator secret on the app uses the job's identity. Removal
    // would drop that identity and break the secret, and keeping the
    // identity would keep vault access on the placeholder. So both a
    // first cutover (its rollback) and --remove-credentials stop before
    // any write.
    for args in [&[][..], &["--remove-credentials"][..]] {
        let Some((status, calls, _)) = run_azure_cutover_with_args(
            args,
            "mcr.microsoft.com/k8se/quickstart:latest",
            "Provisioned",
            false,
            0,
            &[("STUB_APP_SHARED_SECRET", "1"), ("STUB_APP_LEGACY", "1")],
        ) else {
            return;
        };
        assert!(!status.success(), "{args:?}: {calls}");
        assert!(!calls.contains("ingress disable"), "{args:?}: {calls}");
        assert!(
            !calls.contains("az rest --method patch"),
            "{args:?}: {calls}"
        );
        assert!(!calls.contains("az tags-patch"), "{args:?}: {calls}");
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_when_a_scale_rule_uses_the_job_identity() {
    // A scale rule can authenticate with an identity. Removal would drop
    // the job identity under it, so the script stops before any write.
    for args in [&[][..], &["--remove-credentials"][..]] {
        let Some((status, calls, _)) = run_azure_cutover_with_args(
            args,
            "mcr.microsoft.com/k8se/quickstart:latest",
            "Provisioned",
            false,
            0,
            &[("STUB_APP_SCALE_IDENTITY", "1"), ("STUB_APP_LEGACY", "1")],
        ) else {
            return;
        };
        assert!(!status.success(), "{args:?}: {calls}");
        assert!(!calls.contains("ingress disable"), "{args:?}: {calls}");
        assert!(
            !calls.contains("az rest --method patch"),
            "{args:?}: {calls}"
        );
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_rejects_a_system_acr_identity() {
    // "system" is not a user-assigned identity ID, and the app's system
    // identity has no AcrPull. The script stops before any write, on a
    // first cutover and on a later deploy.
    for old_image in [
        "mcr.microsoft.com/k8se/quickstart:latest",
        "acr.azurecr.io/app:t0",
    ] {
        let Some((status, calls, bodies)) = run_azure_cutover(
            old_image,
            "Provisioned",
            false,
            0,
            &[("STUB_JOB_ACR_SYSTEM", "1")],
        ) else {
            return;
        };
        assert!(!status.success(), "{old_image}: {calls}");
        assert!(!calls.contains("ingress disable"), "{old_image}: {calls}");
        assert!(
            !calls.contains("az rest --method patch"),
            "{old_image}: {calls}"
        );
        assert!(!bodies.contains("\"system\":{}"), "{bodies}");
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_checks_the_job_before_it_disables_ingress() {
    // Without secrets on the job, the cutover cannot run. The script
    // stops before it changes the ingress.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_JOB_NO_SECRETS", "1"), ("STUB_INGRESS_EXTERNAL", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("ingress disable"), "{calls}");
    assert!(!calls.contains("az rest --method patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_when_the_app_container_is_not_first() {
    // main.tf ignores the env of the first container only. With a sidecar
    // first, a later `terraform apply` would remove the secret env vars
    // from the app container. The script stops before any change.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_SIDECAR_FIRST", "1"), ("STUB_INGRESS_EXTERNAL", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("ingress disable"), "{calls}");
    assert!(!calls.contains("az rest --method patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_reads_the_app_image_by_name() {
    // The active revisions and the new revision are read by the name of
    // the app container, not by position.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(
        calls.matches("containers[?name=='app']").count() >= 2,
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_without_an_app_container() {
    // With two containers and none named after the app, the script
    // cannot tell which one to deploy. It stops before any change.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let script = fs::read_to_string(dir.join("azure-cutover.sh")).unwrap();
    let check = script
        .find("no container named")
        .unwrap_or_else(|| panic!("the script must check the app container: {script}"));
    let disable = script.find("ingress disable").unwrap();
    assert!(check < disable, "{script}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_fails_fast_when_this_update_fails() {
    // A failed state after a new revision, or after the update was in
    // progress, is this update. The script stops without the timeout.
    for seq in ["Failed:app--new1", "InProgress:app--old Failed:app--old"] {
        let Some((status, calls, _)) = run_azure_cutover(
            "acr.azurecr.io/app:t0",
            "Provisioned",
            false,
            0,
            &[("STUB_STATUS_SEQ", seq)],
        ) else {
            return;
        };
        assert!(!status.success(), "{seq}: {calls}");
        assert_eq!(
            calls.matches("latestRevisionName").count(),
            seq.split(' ').count(),
            "{seq}: {calls}"
        );
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_syncs_config_on_a_same_tag_redeploy() {
    // A Redis toggle followed by a redeploy of the same tag must still
    // send the job's secrets and env vars to the app.
    let Some((status, calls, bodies)) =
        run_azure_cutover("acr.azurecr.io/app:t1", "Provisioned", true, 0, &[])
    else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert_eq!(
        calls.matches("az rest --method patch").count(),
        1,
        "{calls}"
    );
    assert!(bodies.contains("\"redis-url\""), "{bodies}");
    // The placeholder check counts replicas; the readiness check of the
    // new revision lists them.
    assert!(
        !calls.contains("--query length(@)"),
        "a later deploy has no placeholder to check: {calls}"
    );
    assert!(
        !calls.contains("ingress disable"),
        "a later deploy keeps serving: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_forces_a_fresh_revision_after_a_failed_one() {
    // A later deploy's revision failed: the old revision still serves,
    // but the template has the failed image and env. A retry with the
    // same tag must make a fresh revision, not wait on the failed one.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_LATEST_FAILED", "app--old"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(bodies.contains("AUTUMN_FORCE_REVISION"), "{bodies}");
    assert!(
        !calls.contains("revision restart"),
        "a fresh revision needs no restart: {calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_for_a_new_revision_when_same_tag_config_changes() {
    // The env changes, so Azure makes a new revision. While Azure still
    // reports the old revision, the cutover must not succeed.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        true,
        0,
        &[("STUB_LATEST", "app--old")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!calls.contains("ingress-patch external=true"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_accepts_the_current_revision_when_nothing_changes() {
    // Same tag, same env: Azure makes no new revision.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[("STUB_LATEST", "app--old"), ("STUB_APP_ENV_FULL", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    // Secrets are application-scope: a change makes no new revision,
    // and the running revision reads them only when it restarts.
    let restart_at = calls
        .find("az containerapp revision restart")
        .unwrap_or_else(|| panic!("the current revision must restart: {calls}"));
    assert!(
        calls[restart_at..].contains("--revision app--old"),
        "{calls}"
    );
    // The ingress is open already, so the script sends no ingress PATCH.
    assert!(!calls.contains("az ingress-patch"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_removes_legacy_credentials_from_the_placeholder() {
    // An app made by the old template has the job's identity, registry
    // and secrets. Terraform ignores them now, so it cannot remove them.
    let Some((status, calls, bodies)) = run_azure_cutover_with_args(
        &["--remove-credentials"],
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_APP_LEGACY", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    // The active revision refers to the secrets. Azure's order: deploy
    // a revision without the refs, wait until the old one is inactive,
    // then delete the secrets.
    // The ingress restore after the removal is not a credential PATCH.
    let patches: Vec<&str> = bodies
        .lines()
        .filter(|line| !line.contains("\"ingress\""))
        .collect();
    assert_eq!(patches.len(), 2, "{bodies}");
    assert!(patches[0].contains("\"template\""), "{}", patches[0]);
    assert!(!patches[0].contains("\"secrets\""), "{}", patches[0]);
    assert!(!patches[1].contains("\"template\""), "{}", patches[1]);
    let first_patch = calls.find("az rest --method patch").unwrap();
    let second_patch = calls.rfind("az rest --method patch").unwrap();
    assert!(
        calls[first_patch..second_patch].contains("az containerapp revision list"),
        "the old revision must stop first: {calls}"
    );
    assert!(!calls.contains("ingress-patch external=true"), "{calls}");
    assert!(bodies.contains("\"type\":\"None\""), "{bodies}");
    assert!(bodies.contains("\"registries\":[]"), "{bodies}");
    for kept in [
        "\"api-key\"",
        "\"AUTUMN_PROFILE\"",
        "\"sidecar\"",
        "\"location\":\"westeurope\"",
    ] {
        assert!(
            bodies.contains(kept),
            "the PATCH must keep {kept}: {bodies}"
        );
    }
    for removed in [
        "database-url",
        "signing-secret",
        "AUTUMN_DATABASE__PRIMARY_URL",
        "AUTUMN_SECURITY__SIGNING_SECRET",
    ] {
        assert!(
            !bodies.contains(removed),
            "the PATCH must remove {removed}: {bodies}"
        );
    }
}
