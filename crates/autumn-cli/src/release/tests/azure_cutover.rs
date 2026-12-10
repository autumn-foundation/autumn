//! The Azure cutover step of the deploy workflow, and the harness that runs its script.

use super::*;

#[test]
fn azure_cutover_attaches_credentials_and_image_in_one_write() {
    // #2314: separate `identity assign` / `secret set` calls apply to
    // every revision, so the placeholder would hold the identity until
    // the image update lands. One merge-PATCH sets all of it at once.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let script = fs::read_to_string(dir.join("azure-cutover.sh")).unwrap();
    for split in [
        "az containerapp identity assign",
        "az containerapp registry set",
        "az containerapp secret set",
        "az containerapp update",
    ] {
        assert!(
            !script.contains(split),
            "`{split}` is a separate write; use the one PATCH: {script}"
        );
    }
    assert_eq!(
        script.matches("az rest --method patch").count(),
        1,
        "every write must go through patch_app(): {script}"
    );
    let patch = script
        .split_once("PATCH=$(")
        .and_then(|(_, rest)| rest.split_once("\n')"))
        .expect("the script must build the cutover PATCH body")
        .0;
    for field in [
        "userAssignedIdentities",
        "registries:",
        "secrets: $secrets",
        "template: {containers: $containers}",
    ] {
        assert!(
            patch.contains(field),
            "the cutover PATCH must set `{field}`: {patch}"
        );
    }
    let containers = script
        .split_once("CONTAINERS=$(")
        .and_then(|(_, rest)| rest.split_once("\n')"))
        .expect("the script must build the new containers")
        .0;
    for field in [
        ".image = $image",
        ".[$i] |= ",
        "AUTUMN_DATABASE__PRIMARY_URL",
        "AUTUMN_SECURITY__SIGNING_SECRET",
        "AUTUMN_CACHE__BACKEND",
        "AUTUMN_CACHE__REDIS__URL",
    ] {
        assert!(
            containers.contains(field),
            "the new containers must set `{field}`: {containers}"
        );
    }
    // A Key Vault secret stays a ref; only an inline secret has a value.
    assert!(patch.contains("map(secret_ref)"), "{patch}");
    assert!(
        script.contains(
            "def secret_ref: if .keyVaultUrl then {name, keyVaultUrl, identity} else {name, value} end;"
        ),
        "secrets must stay Key Vault secret refs: {script}"
    );
}

#[test]
fn azure_cutover_opens_ingress_only_after_the_real_revision_is_provisioned() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let script = fs::read_to_string(dir.join("azure-cutover.sh")).unwrap();
    let patch_at = script
        .find("patch_app \"$PATCH\"")
        .expect("the script must send the cutover PATCH");
    // The cutover's wait is the last one; remove_credentials() has its own.
    let provisioned_at = script
        .rfind("Provisioned)")
        .expect("the script must wait for the new revision");
    let ready_at = script
        .find("[ -n \"$READY\" ] || fail")
        .expect("a timeout must fail the cutover");
    let enable_at = script
        .rfind("\nopen_ingress")
        .expect("the script must open external ingress");
    assert!(patch_at < provisioned_at && provisioned_at < ready_at && ready_at < enable_at);
    assert!(script.contains("set_ingress true"));
    assert!(
        script.contains("\"$REVISION_IMAGE\" = \"$IMAGE\""),
        "ingress must open only when the new revision runs the real image: {script}"
    );
}

#[test]
fn azure_cutover_keeps_secret_values_off_the_command_line() {
    // `secret list --show-values` returns plaintext values. A process
    // argument is visible in /proc/*/cmdline, so they go through a file.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let script = fs::read_to_string(dir.join("azure-cutover.sh")).unwrap();
    assert!(
        !script.contains("--argjson app_secrets"),
        "secret values must not be a jq argument: {script}"
    );
    assert!(
        script.contains("--show-values \\\n  --output json > \"$APP_SECRETS\""),
        "secret values must go to a file: {script}"
    );
    assert!(
        script.contains("--body \"@$BODY\""),
        "a PATCH body must go to az from a file: {script}"
    );
}

#[test]
fn azure_cutover_rolls_back_a_failed_first_cutover() {
    // A failed first cutover leaves the placeholder as the active
    // revision. It must not keep the identity or the secret refs.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let script = fs::read_to_string(dir.join("azure-cutover.sh")).unwrap();
    let rollback = script
        .split_once("rollback() {")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .expect("the script must define rollback()")
        .0;
    assert!(
        rollback.contains("remove_credentials"),
        "rollback must remove the credentials: {rollback}"
    );
    let remove = script
        .split_once("remove_credentials() {")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .expect("the script must define remove_credentials()")
        .0;
    for field in [
        "type: \"None\"",
        "if . == {} then {($u): null} else . end) | add // {}) as $drop",
        "select((.identity // \"\" | ascii_downcase) | IN($lids[]) | not)",
        "IN(managed[]) | not",
        "\"AUTUMN_DATABASE__PRIMARY_URL\", \"AUTUMN_SECURITY__SIGNING_SECRET\"",
        "patch_app",
    ] {
        assert!(
            remove.contains(field),
            "remove_credentials must set `{field}`: {remove}"
        );
    }
    // The managed set: every job secret and the three generated ones.
    assert!(
        script.contains(
            r#"'. + ["database-url", "signing-secret", "redis-url"]
  + ($copied.secrets // [] | map(select(type == "string"))) | unique' <<< "$JOB_SECRET_NAMES""#
        ),
        "{script}"
    );
    assert!(
        rollback.contains("[ -n \"$RELEASED\" ] && return"),
        "rollback must skip a later deploy, whose old revision is a real release: {rollback}"
    );
    assert!(
        script.contains("fail() {\n  echo \"::error::$1\" >&2\n  rollback\n  exit 1\n}"),
        "fail() must roll back, then exit non-zero: {script}"
    );
}

/// A stub `az` for [`run_azure_cutover`]. It logs each call and each
/// PATCH body. Its TSV output matches knack: a list of scalars prints one
/// value per line, and a nested list prints one tab-separated row.
#[cfg(unix)]
const AZ_STUB: &str = r#"#!/usr/bin/env bash
id=/subscriptions/s/resourceGroups/rg/providers/Microsoft.ManagedIdentity/userAssignedIdentities/id
tsv() { case "$query" in "[["*) local IFS=$'\t'; echo "$*" ;; *) printf '%s\n' "$@" ;; esac; }
prev=""; query=""; body=""
for arg in "$@"; do
  [ "$prev" = "--query" ] && query="$arg"
  [ "$prev" = "--body" ] && body="$(cat "${arg#@}")"
  prev="$arg"
done
# A PATCH that sets only tags (the ingress snapshot) logs as tags-patch
# with its body, and stays out of the PATCH bodies.
tags_only=""
if [ "$1 $2" = "rest --method" ] && jq -e 'keys - ["location", "tags"] == []' <<< "$body" > /dev/null 2>&1; then
  tags_only=1
  echo "az tags-patch $body" >> "$STUB_LOG"
else
  echo "az $*" >> "$STUB_LOG"
fi
# The app as the GET shows it before any PATCH.
  env='{"name":"AUTUMN_PROFILE","value":"prod"}'
  # An operator env var with a plain value (not a secret ref).
  [ -n "$STUB_PLAIN_ENV" ] && env="$env"',{"name":"PARTNER_KEY","value":"plain-value-7f3a"}'
  refs=',{"name":"AUTUMN_DATABASE__PRIMARY_URL","secretRef":"database-url"},{"name":"AUTUMN_SECURITY__SIGNING_SECRET","secretRef":"signing-secret"}'
  [ -n "$STUB_APP_ENV_FULL$STUB_APP_LEGACY" ] && [ -z "$STUB_APP_TEMPLATE_CLEAN" ] && env="$env$refs"
  [ -n "$STUB_APP_REDIS" ] && env="$env"',{"name":"AUTUMN_CACHE__BACKEND","value":"redis"},{"name":"AUTUMN_CACHE__REDIS__URL","secretRef":"redis-url"}'
  # A secret that the operator added to the job, and an env var that uses it.
  [ -n "$STUB_JOB_CUSTOM_KV" ] && [ -n "$STUB_APP_LEGACY" ] && env="$env"',{"name":"QUEUE_KEY","secretRef":"queue-key"}'
  # A placeholder app made by the old template has the job's credentials.
  legacy=""
  # The app's own system identity, from before any cutover.
  [ -n "$STUB_APP_SYSTEM_IDENTITY" ] && legacy="\"identity\":{\"type\":\"SystemAssigned\",\"principalId\":\"s\"},"
  [ -n "$STUB_APP_LEGACY" ] && legacy="\"identity\":{\"type\":\"UserAssigned\",\"userAssignedIdentities\":{\"$id\":{\"principalId\":\"p\"}}},"
  # The cutover of an older run also attached the identity of a custom job
  # secret.
  [ -n "$STUB_APP_LEGACY" ] && { [ "${STUB_JOB_CUSTOM_KV_IDENTITY:-}" = /kv-id-2 ] || [ -n "$STUB_APP_COPIED" ]; } \
    && legacy="\"identity\":{\"type\":\"UserAssigned\",\"userAssignedIdentities\":{\"$id\":{\"principalId\":\"p\"},\"/kv-id-2\":{\"principalId\":\"q\"}}},"
  # An identity that the operator added to the placeholder.
  [ -n "$STUB_APP_OWN_IDENTITY" ] && legacy="\"identity\":{\"type\":\"UserAssigned\",\"userAssignedIdentities\":{\"/other\":{\"principalId\":\"o\"}}},"
  registries=""
  [ -n "$STUB_APP_LEGACY" ] && [ -z "$STUB_APP_NO_REGISTRY" ] && registries="{\"server\":\"acr.azurecr.io\",\"identity\":\"$id\"}"
  # An operator registry whose password is a managed secret.
  # STUB_APP_REGISTRY_PASSWORD_REF=redis-url: the password is redis-url.
  password_ref=database-url
  [ "$STUB_APP_REGISTRY_PASSWORD_REF" = redis-url ] && password_ref=redis-url
  [ -n "$STUB_APP_REGISTRY_PASSWORD_REF" ] && registries="${registries:+$registries,}{\"server\":\"other.example.io\",\"username\":\"u\",\"passwordSecretRef\":\"$password_ref\"}"
  secrets=""
  sid="$id"
  [ -n "$STUB_APP_STALE_SECRET_IDENTITY" ] && sid=/old-id
  [ -n "$STUB_APP_LEGACY" ] && secrets="{\"name\":\"database-url\",\"keyVaultUrl\":\"https://kv/secrets/database-url\",\"identity\":\"$sid\"},{\"name\":\"signing-secret\",\"keyVaultUrl\":\"https://kv/secrets/signing-secret\",\"identity\":\"$sid\"}"
  [ -n "$STUB_APP_LEGACY" ] && [ -n "$STUB_JOB_CUSTOM_KV" ] && secrets="$secrets,{\"name\":\"queue-key\",\"keyVaultUrl\":\"https://kv/secrets/queue-key\",\"identity\":\"$sid\"}"
  sidecar='{"name":"sidecar","image":"busybox"}'
  [ -n "$STUB_SIDECAR_SECRET_REF" ] && sidecar='{"name":"sidecar","image":"busybox","env":[{"name":"SIDECAR_DB","secretRef":"database-url"}]}'
  [ -n "$STUB_SIDECAR_REDIS_REF" ] && sidecar='{"name":"sidecar","image":"busybox","env":[{"name":"SIDECAR_REDIS","secretRef":"redis-url"}]}'
  # A sidecar whose image comes from the same ACR.
  [ -n "$STUB_SIDECAR_ACR" ] && sidecar='{"name":"sidecar","image":"acr.azurecr.io/side:1"}'
  scale=""
  [ -n "$STUB_SCALE_SECRET_REF" ] && scale=',"scale":{"rules":[{"name":"q","custom":{"type":"azure-queue","auth":[{"secretRef":"'"$STUB_SCALE_SECRET_REF"'","triggerParameter":"connection"}]}}]}'
  [ -n "$STUB_MIN_REPLICAS" ] && scale=',"scale":{"minReplicas":'"$STUB_MIN_REPLICAS"'}'
  # An HTTP scale rule that authenticates with the job's identity.
  [ -n "$STUB_APP_SCALE_IDENTITY" ] && scale=',"scale":{"rules":[{"name":"h","http":{"metadata":{"concurrentRequests":"10"},"identity":"'"$id"'"}}]}'
  # A placeholder has closed ingress; a real release has open ingress. Both
  # have a custom domain that the cutover must keep.
  external=false
  case "$STUB_OLD_IMAGE" in acr.azurecr.io/*) external=true ;; esac
  [ -n "$STUB_INGRESS_INTERNAL" ] && external=false
  [ -n "$STUB_INGRESS_EXTERNAL" ] && external=true
  ingress="{\"external\":$external,\"targetPort\":3000,\"transport\":\"http\",\"fqdn\":\"app.example.internal\",\"customDomains\":[{\"name\":\"www.example.com\"}]}"
  # An interrupted first cutover can leave ingress disabled.
  [ -n "$STUB_INGRESS_NONE" ] && ingress=null
  # Terraform can make a new, plain ingress after such a stop.
  [ -n "$STUB_INGRESS_PLAIN" ] && ingress='{"external":false,"targetPort":3000,"transport":"http"}'
  [ "$STUB_INGRESS_PLAIN" = external ] && ingress='{"external":true,"targetPort":3000,"transport":"http"}'
  # The snapshot that an interrupted first cutover saved in the app's tags.
  tags='{"team":"web"}'
  # A large record of copied credentials from an interrupted run, in many
  # parts.
  if [ -n "$STUB_APP_COPIED_BIG" ]; then
    tags=$(jq -cn --argjson n "$STUB_APP_COPIED_BIG" '
      {secrets: [range(0; $n) | "secret-name-\(.)-padding-padding"], uids: []}
      | tojson | @base64 | . as $b
      | [range(0; length; 256) as $i | $b[$i:$i + 256]]
      | to_entries | map({key: ("autumn-copied-" + (.key | tostring)), value}) | from_entries')
  fi
  # Many tags of the operator's own.
  if [ -n "$STUB_APP_TAG_COUNT" ]; then
    tags=$(jq -cn --argjson n "$STUB_APP_TAG_COUNT" '[range(0; $n) | {key: "t\(.)", value: "x"}] | from_entries')
  fi
  if [ -n "$STUB_APP_COPIED" ]; then
    tags=$(jq -cn '{secrets: ["queue-key"], uids: ["/kv-id-2"]} | tojson | @base64
      | {"autumn-copied-0": ., team: "web"}')
  fi
  if [ -n "$STUB_SAVED_INGRESS_TAGS" ]; then
    saved_external=false
    [ "$STUB_SAVED_INGRESS_TAGS" = external ] && saved_external=true
    tags=$(jq -cn --argjson ext "$saved_external" '{external: $ext, targetPort: 3000, transport: "http",
                    customDomains: [{name: "www.example.com"}]}
      | tojson | @base64 | . as $b
      | [range(0; length; 256) as $i | $b[$i:$i + 256]]
      | to_entries | map({key: ("autumn-ingress-" + (.key | tostring)), value})
      | from_entries + {team: "web"}')
  fi
  containers="{\"name\":\"app\",\"image\":\"$STUB_OLD_IMAGE\",\"env\":[$env]},$sidecar"
  # An operator can put a sidecar before the app container.
  [ -n "$STUB_SIDECAR_FIRST" ] && containers="$sidecar,{\"name\":\"app\",\"image\":\"$STUB_OLD_IMAGE\",\"env\":[$env]}"
  # An init container env var can also refer to a managed secret.
  init=""
  # STUB_INIT_SECRET_REF=redis-url: the ref names redis-url instead.
  init_ref=database-url
  [ "$STUB_INIT_SECRET_REF" = redis-url ] && init_ref=redis-url
  [ -n "$STUB_INIT_SECRET_REF" ] && init=',"initContainers":[{"name":"migrate","image":"busybox","env":[{"name":"INIT_DB","secretRef":"'"$init_ref"'"}]}]'
  app="{\"id\":\"/subscriptions/s/app\",\"location\":\"westeurope\",\"tags\":$tags,$legacy\"properties\":{\"provisioningState\":\"Succeeded\",\"latestRevisionName\":\"app--old\",\"configuration\":{\"ingress\":$ingress,\"registries\":[$registries],\"secrets\":[$secrets]},\"template\":{\"containers\":[$containers]$init$scale}}}"
# An older placeholder whose credentials use an identity that the job no
# longer uses.
[ -n "$STUB_APP_LEGACY_ID" ] && app="${app//$id/$STUB_APP_LEGACY_ID}"
case "$1 $2" in
  "containerapp job")
    secret() { echo "{\"name\":\"$1\",\"keyVaultUrl\":\"https://kv/secrets/$1\",\"identity\":\"${2:-$id}\"}"; }
    secrets="$(secret database-url),$(secret signing-secret)"
    [ -n "$STUB_REDIS" ] && secrets="$secrets,$(secret redis-url)"
    [ -n "$STUB_JOB_NO_SECRETS" ] && secrets=""
    [ -n "$STUB_JOB_CUSTOM_KV" ] && secrets="$secrets,$(secret queue-key "${STUB_JOB_CUSTOM_KV_IDENTITY:-}")"
    # An inline secret that the operator added: job show omits its value,
    # and `job secret list --show-values` returns it.
    if [ -n "$STUB_JOB_INLINE_SECRET" ]; then
      if [ "$3" = secret ]; then
        secrets="$secrets,{\"name\":\"api-token\",\"value\":\"tok\"}"
      else
        secrets="$secrets,{\"name\":\"api-token\"}"
      fi
    fi
    if [ "$3" = secret ]; then
      echo "[$secrets]"
      exit 0
    fi
    registries="{\"server\":\"acr.azurecr.io\",\"identity\":\"$id\"}"
    # The job pulls from the ACR with its system identity.
    [ -n "$STUB_JOB_ACR_SYSTEM" ] && registries='{"server":"acr.azurecr.io","identity":"system"}'
    # An operator-added registry listed before the ACR.
    [ -n "$STUB_JOB_EXTRA_REGISTRY" ] && registries="{\"server\":\"other.example.io\",\"identity\":\"/other-id\"},$registries"
    echo "{\"properties\":{\"configuration\":{\"registries\":[$registries],\"secrets\":[$secrets]}}}"
    ;;
  "containerapp show")
    if [ -z "$query" ]; then
      # A GET shows the app state with each PATCH merged in. Like ARM after
      # a 202, the first STUB_PATCH_PENDING reads after a PATCH still show
      # the state before it.
      state="$STUB_LOG.state"
      [ -f "$state" ] || echo "$app" > "$state"
      if [ -f "$STUB_LOG.unapplied" ]; then
        if [ "$(cat "$STUB_LOG.pending")" -le 0 ]; then
          jq -cs '.[0] * .[1]' "$state" "$STUB_LOG.unapplied" > "$state.new"
          mv "$state.new" "$state"
          rm "$STUB_LOG.unapplied"
        else
          echo $(( $(cat "$STUB_LOG.pending") - 1 )) > "$STUB_LOG.pending"
        fi
      fi
      cat "$state"
    elif [ "$query" = properties.configuration.ingress.fqdn ]; then
      echo app.example.internal
    else
      # STUB_STATUS_SEQ scripts the status reads, one per read, as
      # state:revision. Then the reads are as usual.
      if [ -n "$STUB_STATUS_SEQ" ]; then
        [ -f "$STUB_LOG.seq" ] || echo "$STUB_STATUS_SEQ" > "$STUB_LOG.seq"
        read -r next rest < "$STUB_LOG.seq" || true
        if [ -n "$next" ]; then
          echo "$rest" > "$STUB_LOG.seq"
          tsv "${next%%:*}" "${next#*:}"
          exit 0
        fi
      fi
      # Each PATCH with a template makes a new revision.
      n=$(grep -c '"template"' "$STUB_LOG.bodies" 2>/dev/null || true)
      latest="app--old"
      [ -n "$STUB_LATEST_FAILED" ] && latest="$STUB_LATEST_FAILED"
      [ "${n:-0}" -gt 0 ] && latest="app--new$n"
      tsv Succeeded "${STUB_LATEST:-$latest}"
    fi
    ;;
  "containerapp revision")
    # The active revision. After a canceled first cutover, the template has
    # the real image while the placeholder revision stays active.
    # After a PATCH with a template, the new revision is active. The old one
    # stays active for the first STUB_ACTIVE_LAG reads, like Azure while the
    # new revision scales and passes its probes.
    if [ "$3" = list ]; then
      n=$(grep -c '"template"' "$STUB_LOG.bodies" 2>/dev/null || true)
      if [ "${n:-0}" -eq 0 ]; then
        # Azure can list no active revision during a handoff. The first
        # STUB_ACTIVE_EMPTY_FIRST reads are empty ("always": every read).
        if [ -n "$STUB_ACTIVE_EMPTY_FIRST" ]; then
          [ -f "$STUB_LOG.empty" ] || echo "$STUB_ACTIVE_EMPTY_FIRST" > "$STUB_LOG.empty"
          left=$(cat "$STUB_LOG.empty")
          if [ "$left" = always ]; then exit 0; fi
          if [ "$left" -gt 0 ]; then
            echo $((left - 1)) > "$STUB_LOG.empty"
            exit 0
          fi
        fi
        # A handoff: the placeholder and a real revision that is not ready
        # yet are both active.
        if [ -n "$STUB_ACTIVE_BOTH" ]; then
          printf 'app--old\t%s\napp--half\tacr.azurecr.io/app:t1\n' "$STUB_OLD_IMAGE"
          exit 0
        fi
        # An interrupted run made the latest revision; the old one stays
        # active for the first STUB_ACTIVE_LAG reads.
        if [ -n "$STUB_ACTIVE_LAG" ] && [ -n "$STUB_LATEST" ]; then
          [ -f "$STUB_LOG.lag" ] || echo "$STUB_ACTIVE_LAG" > "$STUB_LOG.lag"
          lag=$(cat "$STUB_LOG.lag")
          if [ "$lag" -gt 0 ]; then
            echo $((lag - 1)) > "$STUB_LOG.lag"
            printf 'app--old\t%s\n' "${STUB_ACTIVE_IMAGE:-$STUB_OLD_IMAGE}"
            [ -n "$STUB_TWO_PLACEHOLDERS" ] && printf 'app--old2\t%s\n' "${STUB_ACTIVE_IMAGE:-$STUB_OLD_IMAGE}"
            exit 0
          fi
          printf '%s\t%s\n' "$STUB_LATEST" "$STUB_OLD_IMAGE"
          exit 0
        fi
        printf 'app--old\t%s\n' "${STUB_ACTIVE_IMAGE:-$STUB_OLD_IMAGE}"
        exit 0
      fi
      # Azure can list no active revision during the handoff.
      [ -n "$STUB_ACTIVE_EMPTY" ] && exit 0
      [ -f "$STUB_LOG.lag" ] || echo "${STUB_ACTIVE_LAG:-0}" > "$STUB_LOG.lag"
      lag=$(cat "$STUB_LOG.lag")
      if [ "$lag" -gt 0 ]; then
        echo $((lag - 1)) > "$STUB_LOG.lag"
        printf 'app--old\t%s\n' "${STUB_ACTIVE_IMAGE:-$STUB_OLD_IMAGE}"
      fi
      printf '%s\t%s\n' "${STUB_LATEST:-app--new$n}" "$STUB_OLD_IMAGE"
      exit 0
    fi
    case "$query" in
      # The template of the active (old) revision runs the active image.
      # With STUB_ACTIVE_SCALE_REF, its scale rule still refers to a
      # managed secret that the template no longer has.
      properties.template|properties.template.containers)
        has_refs=false
        [ -n "$STUB_ACTIVE_HAS_REFS" ] && has_refs=true
        # The second placeholder still refers to the secrets; the first not.
        [ -n "$STUB_TWO_PLACEHOLDERS" ] && [[ " $* " == *" --revision app--old2 "* ]] && has_refs=true
        template=$(jq -c --arg image "${STUB_ACTIVE_IMAGE:-$STUB_OLD_IMAGE}" --argjson refs "[${refs#,}]" \
          --argjson has_refs "$has_refs" --arg scale_ref "${STUB_ACTIVE_SCALE_REF:-}" \
          --arg scale_id "${STUB_ACTIVE_SCALE_IDENTITY:+$id}" '
          .properties.template
          | .containers |= map(if .name == "app"
                               then .image = $image | (if $has_refs then .env += $refs else . end)
                               else . end)
          | if $scale_ref == "" then .
            else .scale = {rules: [{name: "q", custom: {type: "azure-queue",
                   auth: [{secretRef: "database-url", triggerParameter: "connection"}]}}]} end
          | if $scale_id == "" then .
            else .scale = {rules: [{name: "h", http: {metadata: {concurrentRequests: "10"},
                   identity: $scale_id}}]} end' <<< "$app")
        # The active placeholder revision still has a sidecar from the ACR,
        # which the template no longer has.
        if [ -n "$STUB_ACTIVE_SIDECAR_ACR" ] && [[ " $* " == *" --revision app--old "* ]]; then
          template=$(jq -c '.containers |= map(if .name == "sidecar" then .image = "acr.azurecr.io/side:1" else . end)' <<< "$template")
        fi
        # Azure can rewrite the secret refs of a new revision to a secret that
        # does not exist (azure-container-apps issue 1705).
        if [ -n "$STUB_REVISION_REWRITTEN" ] && [[ " $* " != *" --revision app--old "* ]]; then
          template=$(jq -c '.containers |= map(.env = ((.env // []) + [{name: "DB", secretRef: "capp-app"}]))' <<< "$template")
        fi
        # The same rewrite in an init container of the new revision.
        if [ -n "$STUB_REVISION_INIT_REWRITTEN" ] && [[ " $* " != *" --revision app--old "* ]]; then
          template=$(jq -c '.initContainers = [{name: "migrate", image: "mcr.microsoft.com/k8se/quickstart:latest",
                              env: [{name: "DB", secretRef: "capp-app"}]}]' <<< "$template")
        fi
        if [ "$query" = properties.template ]; then
          echo "$template"
        else
          jq -c '.containers' <<< "$template"
        fi
        ;;
      properties.active) echo false ;;
      # The scale rules of an active revision. An operator can remove a
      # custom rule from the template while the old revision stays active.
      properties.template.scale)
        rules=null
        [ -n "$STUB_ACTIVE_SCALE_RULE" ] && rules='[{"name":"q","custom":{"type":"azure-queue"}}]'
        echo "{\"minReplicas\":${STUB_ACTIVE_MIN_REPLICAS:-0},\"rules\":$rules}"
        ;;
      # The placeholder image provisions, except a revision that the test
      # names as failed.
      properties.provisioningState)
        if [ -n "$STUB_LATEST_FAILED" ] && [[ " $* " == *" --revision $STUB_LATEST_FAILED "* ]]; then
          echo "${STUB_LATEST_STATE:-Failed}"
        else
          echo Provisioned
        fi
        ;;
      *) tsv "$STUB_REVISION_STATE" acr.azurecr.io/app:t1 ;;
    esac
    ;;
  "containerapp secret")
    list=$(
    [ -n "$STUB_APP_LEGACY_ID" ] && id="$STUB_APP_LEGACY_ID"
    # An operator secret on the app that uses the job's identity.
    if [ -n "$STUB_APP_SHARED_SECRET" ]; then
      shared=",{\"name\":\"ops-key\",\"keyVaultUrl\":\"https://kv/secrets/ops-key\",\"identity\":\"$id\"}"
      if [ -n "$STUB_APP_LEGACY" ]; then
        echo "[{\"name\":\"api-key\",\"value\":\"user-value\"},{\"name\":\"database-url\",\"keyVaultUrl\":\"https://kv/secrets/database-url\",\"identity\":\"$id\"},{\"name\":\"signing-secret\",\"keyVaultUrl\":\"https://kv/secrets/signing-secret\",\"identity\":\"$id\"}$shared]"
      else
        echo "[{\"name\":\"api-key\",\"value\":\"user-value\"}$shared]"
      fi
    elif [ -n "$STUB_APP_REDIS" ]; then
      echo "[{\"name\":\"api-key\",\"value\":\"user-value\"},{\"name\":\"redis-url\",\"keyVaultUrl\":\"https://kv/secrets/redis-url\",\"identity\":\"$id\"}]"
    elif [ -n "$STUB_APP_LEGACY" ]; then
      custom=""
      [ -n "$STUB_JOB_CUSTOM_KV" ] && custom=",{\"name\":\"queue-key\",\"keyVaultUrl\":\"https://kv/secrets/queue-key\",\"identity\":\"$id\"}"
      # An interrupted first cutover copied queue-key (on /kv-id-2); the job
      # no longer has it.
      [ -n "$STUB_APP_COPIED" ] && custom=",{\"name\":\"queue-key\",\"keyVaultUrl\":\"https://kv/secrets/queue-key\",\"identity\":\"/kv-id-2\"}"
      echo "[{\"name\":\"api-key\",\"value\":\"user-value\"},{\"name\":\"database-url\",\"keyVaultUrl\":\"https://kv/secrets/database-url\",\"identity\":\"$id\"},{\"name\":\"signing-secret\",\"keyVaultUrl\":\"https://kv/secrets/signing-secret\",\"identity\":\"$id\"}$custom]"
    else
      echo '[{"name":"api-key","value":"user-value"}]'
    fi
    )
    # The job's inline secret was rotated: the app has the old value until
    # the PATCH with the new one applies, and then for STUB_INLINE_STALE
    # more reads.
    if [ -n "$STUB_JOB_INLINE_SECRET" ]; then
      value=tok-old
      if grep -q '"value":"tok"' "$STUB_LOG.bodies" 2>/dev/null; then
        [ -f "$STUB_LOG.inline" ] || echo "${STUB_INLINE_STALE:-0}" > "$STUB_LOG.inline"
        left=$(cat "$STUB_LOG.inline")
        if [ "$left" -gt 0 ]; then
          echo $((left - 1)) > "$STUB_LOG.inline"
        else
          value=tok
        fi
      fi
      list=$(jq -c --arg v "$value" '. + [{name: "api-token", value: $v}]' <<< "$list")
    fi
    echo "$list"
    ;;
  "containerapp replica")
    if [ -n "$query" ]; then
      echo "${STUB_REPLICAS:-0}"
    elif ! grep -q "revision restart" "$STUB_LOG"; then
      if [ -n "$STUB_RESTART_FROM_ZERO" ]; then echo '[]'; exit 0; fi
      # A new revision at zero replicas: none starts until a request comes
      # in (never: none starts at all).
      if [ -n "$STUB_NEW_FROM_ZERO" ] && { [ "$STUB_NEW_FROM_ZERO" = never ] || ! grep -q "^curl " "$STUB_LOG"; }; then
        echo '[]'; exit 0
      fi
      echo '[{"name":"r-old","properties":{"runningState":"Running","containers":[{"ready":true}]}}]'
    elif [ -n "$STUB_RESTART_FROM_ZERO" ] && { [ "$STUB_RESTART_FROM_ZERO" = never ] || ! grep -q "^curl " "$STUB_LOG"; }; then
      # Scaled to zero: no replica starts until a request comes in.
      echo '[]'
    else
      # After a restart, the old replica stays for the first
      # STUB_RESTART_STALE reads. The new one is ready unless
      # STUB_RESTART_UNREADY is set.
      [ -f "$STUB_LOG.stale" ] || echo "${STUB_RESTART_STALE:-0}" > "$STUB_LOG.stale"
      stale=$(cat "$STUB_LOG.stale")
      if [ "$stale" -gt 0 ]; then
        echo $((stale - 1)) > "$STUB_LOG.stale"
        echo '[{"name":"r-old","properties":{"runningState":"Running","containers":[{"ready":true}]}}]'
      else
        ready=true
        [ -n "$STUB_RESTART_UNREADY" ] && ready=false
        echo "[{\"name\":\"r-new\",\"properties\":{\"runningState\":\"Running\",\"containers\":[{\"ready\":$ready}]}}]"
      fi
    fi
    ;;
  "rest --method")
    # The modes of the script's temp files at the time of the PATCH.
    if [ -n "$STUB_TMP_MODES" ]; then
      ls -ld "$TMPDIR"/azure-cutover.* | sed 's/^/mode /' >> "$STUB_LOG"
    fi
    # Azure rejects a PATCH that removes tags.
    if [ -n "$tags_only" ] && [ -n "$STUB_TAGS_CLEAR_FAILS" ] \
      && jq -e '[.tags[]] | any(. == null)' <<< "$body" > /dev/null; then
      exit 1
    fi
    open_patch=""
    if grep -q '"ingress"' <<< "$body"; then
      echo "az ingress-patch external=$(jq -r '.properties.configuration.ingress.external' <<< "$body")" >> "$STUB_LOG"
      jq -e '.properties.configuration.ingress.external == true' <<< "$body" > /dev/null && open_patch=1
    fi
    [ -n "$tags_only" ] || echo "$body" >> "$STUB_LOG.bodies"
    echo "$body" > "$STUB_LOG.unapplied"
    echo "${STUB_PATCH_PENDING:-0}" > "$STUB_LOG.pending"
    # Azure accepts the PATCH that opens ingress, but the response is lost.
    if [ -n "$open_patch" ] && [ -n "$STUB_INGRESS_OPEN_LOST" ]; then exit 1; fi
    # Azure accepts the cutover PATCH, but the response is lost.
    if [ -n "$STUB_CUTOVER_LOST" ] && grep -q '"acr.azurecr.io/app:t1"' <<< "$body"; then exit 1; fi
    ;;
  "containerapp ingress")
    # The disable fails once this run has opened ingress.
    if [ -n "$STUB_INGRESS_DISABLE_FAILS" ] && grep -q "ingress-patch external=true" "$STUB_LOG"; then
      exit 1
    fi
    # Azure disables ingress, but the response is lost.
    if [ -n "$STUB_INGRESS_DISABLE_LOST" ]; then exit 1; fi
    ;;
  *) echo "unexpected az call: $*" >&2; exit 2 ;;
esac
"#;

/// Runs the generated azure-cutover.sh against [`AZ_STUB`]. Returns the
/// exit status, the `az` call log and the PATCH bodies. `None` when
/// `jq` is not installed.
#[cfg(unix)]
pub(super) fn run_azure_cutover(
    old_image: &str,
    revision_state: &str,
    redis: bool,
    placeholder_replicas: u32,
    extra_env: &[(&str, &str)],
) -> Option<(std::process::ExitStatus, String, String)> {
    run_azure_cutover_with_args(
        &[],
        old_image,
        revision_state,
        redis,
        placeholder_replicas,
        extra_env,
    )
}

/// Every flag that [`AZ_STUB`] reads, plus the script's optional
/// inputs. [`run_azure_cutover_with_args`] clears them all first.
#[cfg(unix)]
const AZ_STUB_FLAGS: &[&str] = &[
    "STUB_ACTIVE_SIDECAR_ACR",
    "STUB_REVISION_REWRITTEN",
    "STUB_REVISION_INIT_REWRITTEN",
    "STUB_INIT_SECRET_REF",
    "STUB_CUTOVER_LOST",
    "STUB_TAGS_CLEAR_FAILS",
    "STUB_PLAIN_ENV",
    "STUB_NEW_FROM_ZERO",
    "STUB_INGRESS_DISABLE_LOST",
    "STUB_SIDECAR_ACR",
    "STUB_APP_REGISTRY_PASSWORD_REF",
    "STUB_INLINE_STALE",
    "STUB_APP_COPIED_BIG",
    "STUB_INGRESS_DISABLE_FAILS",
    "STUB_INGRESS_OPEN_LOST",
    "STUB_APP_TAG_COUNT",
    "STUB_APP_LEGACY_ID",
    "STUB_TWO_PLACEHOLDERS",
    "STUB_APP_COPIED",
    "STUB_ACTIVE_SCALE_IDENTITY",
    "STUB_APP_SCALE_IDENTITY",
    "STUB_JOB_ACR_SYSTEM",
    "STUB_APP_SHARED_SECRET",
    "STUB_LATEST",
    "STUB_STATUS_SEQ",
    "STUB_SIDECAR_FIRST",
    "STUB_INGRESS_PLAIN",
    "STUB_LATEST_STATE",
    "STUB_APP_SYSTEM_IDENTITY",
    "STUB_MIN_REPLICAS",
    "STUB_ACTIVE_MIN_REPLICAS",
    "STUB_JOB_CUSTOM_KV_IDENTITY",
    "STUB_SAVED_INGRESS_TAGS",
    "STUB_JOB_CUSTOM_KV",
    "STUB_ACTIVE_EMPTY_FIRST",
    "STUB_TMP_MODES",
    "STUB_JOB_INLINE_SECRET",
    "STUB_ACTIVE_SCALE_REF",
    "STUB_ACTIVE_BOTH",
    "STUB_INGRESS_NONE",
    "STUB_RESTART_FROM_ZERO",
    "STUB_ACTIVE_SCALE_RULE",
    "STUB_JOB_NO_SECRETS",
    "STUB_ACTIVE_EMPTY",
    "STUB_RESTART_STALE",
    "STUB_RESTART_UNREADY",
    "STUB_APP_ENV_FULL",
    "STUB_APP_LEGACY",
    "STUB_APP_REDIS",
    "STUB_APP_NO_REGISTRY",
    "STUB_APP_OWN_IDENTITY",
    "STUB_APP_STALE_SECRET_IDENTITY",
    "STUB_SIDECAR_SECRET_REF",
    "STUB_SCALE_SECRET_REF",
    "STUB_ACTIVE_IMAGE",
    "STUB_ACTIVE_LAG",
    "STUB_APP_TEMPLATE_CLEAN",
    "STUB_ACTIVE_HAS_REFS",
    "STUB_SIDECAR_REDIS_REF",
    "STUB_LATEST_FAILED",
    "STUB_INGRESS_INTERNAL",
    "STUB_INGRESS_EXTERNAL",
    "STUB_JOB_EXTRA_REGISTRY",
    "AZURE_BOOTSTRAP_IMAGE",
    "STUB_PATCH_PENDING",
];

/// [`run_azure_cutover`] with script arguments. With
/// `--remove-credentials`, the script gets no `IMAGE_TAG`.
#[cfg(unix)]
pub(super) fn run_azure_cutover_with_args(
    args: &[&str],
    old_image: &str,
    revision_state: &str,
    redis: bool,
    placeholder_replicas: u32,
    extra_env: &[(&str, &str)],
) -> Option<(std::process::ExitStatus, String, String)> {
    use std::os::unix::fs::PermissionsExt;
    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipping: jq is not installed");
        return None;
    }
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::AzureContainerApps, InWeb).unwrap();
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    // STUB_NO_CURL: a host without curl.
    let no_curl = extra_env.iter().any(|(name, _)| *name == "STUB_NO_CURL");
    for (name, body) in [
        ("az", AZ_STUB),
        ("sleep", "#!/bin/sh\nexit 0\n"),
        (
            "curl",
            "#!/bin/sh\necho \"curl $*\" >> \"$STUB_LOG\"\nexit 0\n",
        ),
    ] {
        if no_curl && name == "curl" {
            continue;
        }
        let path = bin.join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let log = tmp.path().join("az.log");
    let system_path = std::env::var("PATH").unwrap_or_default();
    // STUB_JQ_ARGS: a jq shim logs the arguments of each jq call (as
    // `jq <args>`) to the az log, then runs the real jq.
    if extra_env.iter().any(|(name, _)| *name == "STUB_JQ_ARGS") {
        let real = std::env::split_paths(&system_path)
            .map(|dir| dir.join("jq"))
            .find(|path| path.is_file())
            .expect("jq on PATH");
        let path = bin.join("jq");
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf 'jq %s\\n' \"$*\" >> \"$STUB_LOG\"\nexec '{}' \"$@\"\n",
                real.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = if no_curl {
        // The host's tools, without its curl, as links in one directory.
        let host = tmp.path().join("host");
        fs::create_dir_all(&host).unwrap();
        for dir in std::env::split_paths(&system_path) {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let link = host.join(entry.file_name());
                if entry.file_name() != "curl" && !link.exists() {
                    let _ = std::os::unix::fs::symlink(entry.path(), link);
                }
            }
        }
        format!("{}:{}", bin.display(), host.display())
    } else {
        format!("{}:{system_path}", bin.display())
    };
    let mut command = std::process::Command::new("bash");
    command
        .arg(dir.join("azure-cutover.sh"))
        .args(args)
        .env("PATH", path)
        .env("STUB_LOG", &log)
        .env("STUB_OLD_IMAGE", old_image)
        .env("STUB_REVISION_STATE", revision_state)
        .env("STUB_REPLICAS", placeholder_replicas.to_string())
        .env("AZURE_APP_NAME", "app")
        .env("AZURE_RESOURCE_GROUP", "rg")
        .env("AZURE_MIGRATE_JOB_NAME", "job")
        .env("ACR_LOGIN_SERVER", "acr.azurecr.io")
        .env("IMAGE_TAG", "t1");
    // A stub flag from the caller's environment must not leak in.
    for name in AZ_STUB_FLAGS {
        command.env_remove(name);
    }
    if args.contains(&"--remove-credentials") {
        command.env_remove("IMAGE_TAG");
    }
    command.envs(extra_env.iter().copied());
    if redis {
        command.env("STUB_REDIS", "1");
    } else {
        command.env_remove("STUB_REDIS");
    }
    let status = command.output().expect("run azure-cutover.sh").status;
    let read = |path: &std::path::Path| fs::read_to_string(path).unwrap_or_default();
    Some((status, read(&log), read(&log.with_extension("log.bodies"))))
}
