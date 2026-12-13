//! The Azure cutover script: start, first cutover and restarts.

use super::*;

#[cfg(unix)]
#[test]
fn azure_cutover_script_stops_before_any_call_without_curl() {
    // A restart of a revision scaled to zero needs a request to start a
    // replica. Without curl, the script stops before it changes
    // anything, in both modes.
    for args in [&[][..], &["--remove-credentials"][..]] {
        let Some((status, calls, _)) = run_azure_cutover_with_args(
            args,
            "acr.azurecr.io/app:t0",
            "Provisioned",
            false,
            0,
            &[("STUB_NO_CURL", "1")],
        ) else {
            return;
        };
        assert!(!status.success(), "{args:?}: {calls}");
        assert!(calls.is_empty(), "{args:?}: {calls}");
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_keeps_env_values_out_of_jq_arguments() {
    // The app JSON holds the plain env values of its containers. A
    // process's arguments are visible to other users, so no jq call may
    // get that JSON (or a part of it) as an argument. In both modes, and
    // on a rollback.
    for (args, state, legacy) in [
        (&[][..], "Provisioned", ""),
        (&[][..], "Failed", ""),
        (&["--remove-credentials"][..], "Provisioned", "1"),
    ] {
        let mut env = vec![("STUB_JQ_ARGS", "1"), ("STUB_PLAIN_ENV", "1")];
        if !legacy.is_empty() {
            env.push(("STUB_APP_LEGACY", legacy));
        }
        let Some((_, calls, bodies)) = run_azure_cutover_with_args(
            args,
            "mcr.microsoft.com/k8se/quickstart:latest",
            state,
            false,
            0,
            &env,
        ) else {
            return;
        };
        assert!(calls.contains("\njq "), "{args:?}: {calls}");
        assert!(bodies.contains("plain-value-7f3a"), "{args:?}: {bodies}");
        let leaked: Vec<&str> = calls
            .lines()
            .filter(|line| line.starts_with("jq ") && line.contains("plain-value-7f3a"))
            .collect();
        assert!(leaked.is_empty(), "{args:?} {state}: {leaked:#?}");
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_wakes_a_new_revision_scaled_to_zero() {
    // The old revision had no replica, so the new one becomes the only
    // active revision without one. Provisioned does not show that the
    // new image starts: after ingress opens, the script sends a request
    // and waits for a ready replica.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_NEW_FROM_ZERO", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let after_open = calls
        .split("az ingress-patch external=true")
        .nth(1)
        .unwrap_or_else(|| panic!("{calls}"));
    assert!(
        after_open.contains(
            "curl --silent --output /dev/null --max-time 10 https://app.example.internal/"
        ),
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_fails_when_a_new_revision_never_starts() {
    // A later deploy whose new revision never gets a ready replica is not
    // done. The release before it had the credentials, so nothing rolls
    // back.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[("STUB_NEW_FROM_ZERO", "never")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(!bodies.contains("AUTUMN_CREDENTIAL_CLEANUP"), "{bodies}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_sends_one_patch_then_opens_ingress() {
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        true,
        0,
        &[],
    ) else {
        return;
    };
    assert!(status.success(), "the cutover must succeed: {calls}");
    let replicas_at = calls
        .find("az containerapp replica list")
        .unwrap_or_else(|| panic!("the first cutover must check the placeholder: {calls}"));
    // The cutover PATCH, then the saved ingress with external access.
    assert_eq!(
        calls.matches("az rest --method patch").count(),
        2,
        "{calls}"
    );
    let patch_at = calls.find("az rest --method patch").unwrap();
    let ingress_at = calls
        .find("az ingress-patch external=true")
        .unwrap_or_else(|| panic!("the cutover must open ingress: {calls}"));
    assert!(replicas_at < patch_at && patch_at < ingress_at, "{calls}");
    // Without ingress, nothing can start the placeholder again between
    // the replica check and the PATCH.
    let disable_at = calls
        .find("az containerapp ingress disable")
        .unwrap_or_else(|| panic!("the first cutover must disable ingress: {calls}"));
    assert!(disable_at < replicas_at, "{calls}");
    assert!(
        !calls.contains("revision restart"),
        "a new revision needs no restart: {calls}"
    );
    for field in [
        "\"userAssignedIdentities\"",
        "\"registries\"",
        "\"signing-secret\"",
        "\"redis-url\"",
        "\"acr.azurecr.io/app:t1\"",
        "\"AUTUMN_PROFILE\"",
        "\"AUTUMN_CACHE__BACKEND\"",
        "\"api-key\"",
        "\"sidecar\"",
        "\"location\":\"westeurope\"",
    ] {
        assert!(
            bodies.contains(field),
            "the PATCH must carry {field}: {bodies}"
        );
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_rolls_back_a_failed_first_cutover() {
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Failed",
        false,
        0,
        &[],
    ) else {
        return;
    };
    assert!(
        !status.success(),
        "a failed revision must fail the cutover: {calls}"
    );
    // The cutover, then the rollback: a template without the secret
    // refs, the credential removal, then the saved ingress.
    assert_eq!(
        calls.matches("az rest --method patch").count(),
        4,
        "{calls}"
    );
    assert!(
        !calls.contains("ingress-patch external=true"),
        "ingress must stay closed: {calls}"
    );
    let rollback = credentials_body(&bodies);
    assert!(
        rollback.contains("\"type\":\"None\""),
        "the rollback must remove the job's identity: {rollback}"
    );
    assert!(
        !rollback.contains("signing-secret") && !rollback.contains("database-url"),
        "the rollback must remove the job's secret refs: {rollback}"
    );
    assert!(
        rollback.contains("\"api-key\""),
        "the rollback must keep the secrets that the operator added: {rollback}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_keeps_credentials_when_a_later_deploy_fails() {
    // The old revision of a later deploy is a real release. It needs
    // its identity and secret refs.
    let Some((status, calls, _)) =
        run_azure_cutover("acr.azurecr.io/app:t0", "Failed", false, 0, &[])
    else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert_eq!(
        calls.matches("az rest --method patch").count(),
        1,
        "{calls}"
    );
    assert!(!calls.contains("ingress-patch external=true"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_for_the_placeholder_to_stop() {
    // The identity is app-wide. Azure keeps the old revision active
    // until the new one is ready. A running placeholder replica would
    // get the identity, so the first cutover must not PATCH.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        1,
        &[],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(
        !calls.contains("az rest --method patch")
            || calls.matches("az rest --method patch").count()
                == calls.matches("az ingress-patch").count(),
        "no credentials while the placeholder runs: {calls}"
    );
    assert!(!calls.contains("ingress-patch external=true"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_restores_ingress_when_the_placeholder_does_not_stop() {
    // The script disabled ingress. If it stops there, the app must get
    // its saved ingress back (custom domains too). Else a retry saves
    // no ingress, and the settings are lost.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        1,
        &[("STUB_INGRESS_EXTERNAL", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    let disable_at = calls.find("ingress disable").expect("disable");
    let restore_at = calls
        .find("az ingress-patch external=true")
        .unwrap_or_else(|| panic!("the script must restore the saved ingress: {calls}"));
    assert!(disable_at < restore_at, "{calls}");
    assert!(bodies.contains("www.example.com"), "{bodies}");
    for field in ["userAssignedIdentities", "secrets", "template"] {
        assert!(!bodies.contains(field), "no credentials: {bodies}");
    }
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_out_a_stale_failed_state() {
    // After a 202, the GET can still show the failed earlier update and
    // the old revision. That is not this update.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[("STUB_STATUS_SEQ", "Failed:app--old Canceled:app--old")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_out_a_stale_failed_state_before_a_restart() {
    // A same-tag retry makes no new revision, so the revision name
    // cannot tell a stale state from a new one.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_LATEST", "app--old"),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_STATUS_SEQ", "Failed:app--old"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(calls.contains("revision restart"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_needs_the_new_revision_in_the_active_list() {
    // An empty active list does not show that the new revision serves.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t0",
        "Provisioned",
        false,
        0,
        &[("STUB_ACTIVE_EMPTY", "1")],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_waits_for_the_restarted_revision() {
    // A restart only starts new replicas. The deploy is done when the
    // old replicas are gone and a new one is ready.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_LATEST", "app--old"),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_RESTART_STALE", "2"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let restart_at = calls.find("revision restart").expect("restart");
    assert!(
        calls[restart_at..].matches("replica list").count() >= 3,
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_fails_when_the_restarted_revision_is_not_ready() {
    // New secrets that break the start must not turn the deploy green.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_LATEST", "app--old"),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_RESTART_UNREADY", "1"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
    assert!(calls.contains("revision restart"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_wakes_a_revision_restarted_from_zero() {
    // Scaled to zero, the restart starts no replica. The script sends a
    // request to start one, and waits until it is ready.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_LATEST", "app--old"),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_RESTART_FROM_ZERO", "1"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let restart_at = calls.find("revision restart").expect("restart");
    assert!(
        calls[restart_at..].contains("curl ") && calls.contains("app.example.internal"),
        "{calls}"
    );
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_fails_when_no_replica_starts_after_the_restart() {
    // No ready replica, no proof that the app starts with the new
    // secrets. Zero replicas before the restart is no exception.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_LATEST", "app--old"),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_RESTART_FROM_ZERO", "never"),
        ],
    ) else {
        return;
    };
    assert!(!status.success(), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_keeps_the_first_cutover_while_a_placeholder_is_active() {
    // During a handoff, the placeholder and a real revision are both
    // active. The app is not released yet: the first-cutover safeguards
    // apply to the placeholder revision only.
    let Some((status, calls, _)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_ACTIVE_BOTH", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(calls.contains("ingress disable"), "{calls}");
    assert!(
        calls.contains("--revision app--old --query length(@)"),
        "{calls}"
    );
    assert!(!calls.contains("--revision app--half --query"), "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_opens_ingress_before_it_wakes_a_restarted_revision() {
    // A first cutover stopped after the handoff, before ingress opened.
    // The retry restarts the revision. Without ingress, no request can
    // start a replica, so the script opens ingress first.
    let Some((status, calls, _)) = run_azure_cutover(
        "acr.azurecr.io/app:t1",
        "Provisioned",
        false,
        0,
        &[
            ("STUB_LATEST", "app--old"),
            ("STUB_APP_ENV_FULL", "1"),
            ("STUB_INGRESS_NONE", "1"),
            ("STUB_RESTART_FROM_ZERO", "1"),
        ],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    let open_at = calls
        .find("az ingress-patch external=true")
        .unwrap_or_else(|| panic!("the script must open ingress: {calls}"));
    let curl_at = calls.find("curl ").expect("a wake request");
    assert!(open_at < curl_at, "{calls}");
}

#[cfg(unix)]
#[test]
fn azure_cutover_script_keeps_the_value_of_an_inline_job_secret() {
    // `job show` omits secret values. The PATCH replaces the secrets
    // array, so an inline job secret must keep its value.
    let Some((status, calls, bodies)) = run_azure_cutover(
        "mcr.microsoft.com/k8se/quickstart:latest",
        "Provisioned",
        false,
        0,
        &[("STUB_JOB_INLINE_SECRET", "1")],
    ) else {
        return;
    };
    assert!(status.success(), "{calls}");
    assert!(calls.contains("az containerapp job secret list"), "{calls}");
    assert!(
        bodies.contains(r#"{"name":"api-token","value":"tok"}"#),
        "{bodies}"
    );
    // The value never goes on a command line.
    assert!(!calls.contains("tok\""), "{calls}");
}

#[test]
fn azure_sidecars_in_main_tf_do_not_refer_to_managed_secrets() {
    // Terraform does not manage the app's secrets, and --without-redis
    // removes redis-url. A sidecar env var in main.tf that refers to one
    // would come back on the next terraform apply.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let main_tf = fs::read_to_string(dir.join("main.tf")).unwrap();
    assert!(
        main_tf.contains("A sidecar in this file must not"),
        "{main_tf}"
    );
    let docs = fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guide/deployment.md"),
    )
    .unwrap();
    let docs = docs.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        docs.contains("remove that env var from `main.tf` first"),
        "the Redis off steps must cover a sidecar ref in main.tf"
    );
}
