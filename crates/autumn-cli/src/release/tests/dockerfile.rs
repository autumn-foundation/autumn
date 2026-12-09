//! The default target and the rendered Dockerfile.

use super::*;

// ── default target ────────────────────────────────────────────────────────

#[test]
fn init_creates_dockerfile() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    assert!(dir.join("Dockerfile").is_file(), "Dockerfile not created");
}

#[test]
fn init_creates_dockerignore() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    assert!(
        dir.join(".dockerignore").is_file(),
        ".dockerignore not created"
    );
}

#[test]
fn init_creates_production_config_example() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    assert!(
        dir.join("autumn.production.toml.example").is_file(),
        "autumn.production.toml.example not created"
    );
}

#[test]
fn init_returns_list_of_created_files() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    let files = init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    assert!(files.contains(&"Dockerfile".to_string()));
    assert!(files.contains(&".dockerignore".to_string()));
    assert!(files.contains(&"autumn.production.toml.example".to_string()));
}

// ── Dockerfile content ────────────────────────────────────────────────────

#[test]
fn dockerfile_has_cargo_chef_stages() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("cargo-chef"),
        "Dockerfile must use cargo-chef for dependency caching"
    );
    assert!(
        content.contains("cargo chef prepare"),
        "Dockerfile must run 'cargo chef prepare'"
    );
    assert!(
        content.contains("cargo chef cook"),
        "Dockerfile must run 'cargo chef cook'"
    );
}

#[test]
fn dockerfile_uses_declared_msrv_for_rust_build_image() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    let msrv = crate::MSRV;

    assert!(
        content.contains(&format!("FROM rust:{msrv}-bookworm AS chef")),
        "Dockerfile build stage must use the declared MSRV {msrv}: {content}"
    );
    assert!(
        !content.contains("rust-1.86") && !content.contains("rust:1.86"),
        "Dockerfile must not pin an older Rust image than the declared MSRV: {content}"
    );
}

#[test]
fn dockerfile_passes_through_git_provenance_build_args() {
    // #1676: the build context excludes `/.git`, so build.rs finds no git repo. The Dockerfile
    // must pass `AUTUMN_BUILD_*` as ENV before the build step, or `/actuator/info` reports
    // `git.*` as null.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();

    for arg in [
        "AUTUMN_BUILD_GIT_SHA",
        "AUTUMN_BUILD_GIT_SHA_SHORT",
        "AUTUMN_BUILD_GIT_BRANCH",
        "AUTUMN_BUILD_GIT_DIRTY",
        "AUTUMN_BUILD_TIMESTAMP",
    ] {
        assert!(
            content.contains(&format!("ARG {arg}")),
            "Dockerfile must declare `ARG {arg}` for git provenance passthrough: {content}"
        );
        assert!(
            content.contains(&format!("{arg}=${{{arg}}}")),
            "Dockerfile must surface `{arg}` as ENV so build.rs bakes it: {content}"
        );
    }

    // The provenance ENV must precede the build step so the compile sees it.
    let env_pos = content.find("AUTUMN_BUILD_GIT_SHA=${AUTUMN_BUILD_GIT_SHA}");
    let build_pos = content.find("{{build_step}}").or_else(|| {
        // `{{build_step}}` is already substituted, so find either rendered build command.
        content
            .find("RUN cargo auditable build --release")
            .or_else(|| content.find("RUN autumn build --embed"))
    });
    assert!(
        matches!((env_pos, build_pos), (Some(e), Some(b)) if e < b),
        "provenance ENV must appear before the build step: {content}"
    );
}

#[test]
fn an_embed_build_does_not_pass_auditable_to_a_cli_that_lacks_it() {
    // `--auditable` is an `autumn build` flag, so an older pinned CLI rejects it, as it does
    // `autumn sbom`. The non-embed `cargo auditable build` needs only the cargo-auditable
    // crate.
    let rendered = render_for_cli(
        include_str!("../../templates/release/Dockerfile.tmpl"),
        "my-app",
        true,
        InWeb,
        "0.7.0",
    );
    assert!(
        rendered.contains("RUN autumn build --embed"),
        "the embed build must still happen: {rendered}"
    );
    assert!(
        !rendered.contains("--auditable"),
        "a CLI pinned at 0.7.0 has no --auditable flag; passing it fails the \
             build with an unknown argument:\n{rendered}"
    );
}

#[test]
fn an_embed_build_passes_auditable_to_a_cli_that_has_it() {
    let rendered = render_for_cli(
        include_str!("../../templates/release/Dockerfile.tmpl"),
        "my-app",
        true,
        InWeb,
        "0.7.1",
    );
    assert!(
        rendered.contains("RUN autumn build --embed --auditable"),
        "{rendered}"
    );
}

/// The non-embed path never touches the autumn CLI for its build, so it is
/// auditable on every pin.
#[test]
fn a_non_embed_build_is_auditable_regardless_of_the_pin() {
    for cli_version in ["0.7.0", "0.7.1"] {
        let rendered = render_for_cli(
            include_str!("../../templates/release/Dockerfile.tmpl"),
            "my-app",
            false,
            InWeb,
            cli_version,
        );
        assert!(
            rendered.contains("RUN cargo auditable build --release"),
            "{cli_version}: {rendered}"
        );
    }
}

/// The rendered `RUN autumn sbom …` instruction as ONE logical command,
/// `\`-continuations joined. Assertions must be scoped to it: the
/// Dockerfile legitimately carries flags like `--features postgres`
/// elsewhere, and a whole-file substring check would read them as this
/// command's.
fn sbom_command(rendered: &str) -> String {
    // Normalize CRLF first: on a Windows checkout (`* text=auto`) the raw strings carry CRLF,
    // and the `\`-continuation join below would silently do nothing.
    rendered
        .replace("\r\n", "\n")
        .replace("\\\n", " ")
        .lines()
        .find(|l| l.trim_start().starts_with("RUN autumn sbom"))
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_cli_pin_that_predates_autumn_sbom_omits_the_sbom_steps() {
    // The Dockerfile installs the CLI at its own version. Until the next release that version
    // has no `sbom` subcommand, and emitting the step would fail every `docker build`.
    let rendered = render_for_cli(
        include_str!("../../templates/release/Dockerfile.tmpl"),
        "my-app",
        false,
        InWeb,
        "0.7.0",
    );
    assert!(
        !rendered.contains("autumn sbom"),
        "must not call a subcommand the pinned CLI lacks:\n{rendered}"
    );
    assert!(
        !rendered.contains("sbom.cdx.json"),
        "and must not COPY a file that was never generated:\n{rendered}"
    );
    // The rest of the supply-chain steps do not depend on the CLI.
    assert!(
        rendered.contains("cargo auditable build --release"),
        "{rendered}"
    );
    assert!(rendered.contains("RUN autumn setup"), "{rendered}");
}

#[test]
fn a_cli_pin_that_ships_autumn_sbom_emits_the_sbom_steps() {
    let rendered = render_for_cli(
        include_str!("../../templates/release/Dockerfile.tmpl"),
        "my-app",
        false,
        InWeb,
        "0.7.1",
    );
    assert!(
        sbom_command(&rendered).contains("--output /app/sbom.cdx.json"),
        "{rendered}"
    );
    assert!(
        rendered.contains("/usr/share/autumn/sbom.cdx.json"),
        "{rendered}"
    );
    assert!(rendered.contains("io.autumn.sbom.path"), "{rendered}");
}

/// Generated Dockerfiles are read by humans. A `\`-continued Rust string
/// literal that loses its continuation silently indents every following
/// line of the block it renders — including instructions — which is how
/// this very block first shipped.
#[test]
fn the_rendered_dockerfile_has_no_stray_indentation() {
    for cli_version in ["0.7.0", "0.7.1"] {
        let rendered = render_for_cli(
            include_str!("../../templates/release/Dockerfile.tmpl"),
            "my-app",
            false,
            InWeb,
            cli_version,
        );
        for (n, line) in rendered.lines().enumerate() {
            let leading = line.len() - line.trim_start().len();
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') || trimmed.starts_with("COPY ") {
                assert_eq!(
                    leading,
                    0,
                    "line {} of the {cli_version} render is indented: {line:?}",
                    n + 1
                );
            }
        }
    }
}

#[test]
fn the_embed_build_sbom_resolves_the_features_it_was_built_with() {
    // `embed-assets` pulls in optional dependencies; an SBOM resolved
    // without it would omit crates the shipped binary genuinely links.
    let embed = render_for_cli(
        include_str!("../../templates/release/Dockerfile.tmpl"),
        "my-app",
        true,
        InWeb,
        "0.7.1",
    );
    assert!(
        sbom_command(&embed).contains("--features embed-assets"),
        "{embed}"
    );

    let plain = render_for_cli(
        include_str!("../../templates/release/Dockerfile.tmpl"),
        "my-app",
        false,
        InWeb,
        "0.7.1",
    );
    // Scoped to the sbom command: the file legitimately contains
    // `--features postgres` on the diesel_cli install.
    assert!(
        !sbom_command(&plain).contains("--features"),
        "a non-embed build takes the default feature set: {plain}"
    );
}

#[test]
fn the_supply_chain_gate_opens_for_every_future_version() {
    // 0.7.1 is deliberately "anything after 0.7.0", so no future release
    // number has to be predicted.
    for v in ["0.7.1", "0.8.0", "0.10.0", "1.0.0", "2.3.4"] {
        assert!(
            cli_supports_supply_chain_flags(v),
            "{v} should support the #1615 CLI surface"
        );
    }
    for v in ["0.7.0", "0.6.0", "0.1.0"] {
        assert!(
            !cli_supports_supply_chain_flags(v),
            "{v} predates autumn sbom"
        );
    }
    // A pre-release sorts before its base version, so `0.7.0-dev` still predates the feature.
    assert!(!cli_supports_supply_chain_flags("0.7.0-dev"));
    assert!(cli_supports_supply_chain_flags("0.8.0-rc.1"));
    // A string cargo could never resolve is not a published release at
    // all; nothing is gained by degrading, and the pin would fail first.
    assert!(cli_supports_supply_chain_flags("not-a-version"));
}

#[test]
fn a_gated_deploy_workflow_drops_only_the_sbom_steps() {
    let with = render_for_cli(
        include_str!("../../templates/release/gcp-deploy.yml.tmpl"),
        "my-app",
        false,
        InWeb,
        "0.7.1",
    );
    let without = render_for_cli(
        include_str!("../../templates/release/gcp-deploy.yml.tmpl"),
        "my-app",
        false,
        InWeb,
        "0.7.0",
    );
    assert!(with.contains("actions/attest-sbom"), "{with}");
    assert!(!without.contains("actions/attest-sbom"), "{without}");
    // The image provenance attestation needs nothing from the autumn CLI,
    // so it is present either way.
    for rendered in [&with, &without] {
        assert!(
            rendered.contains("actions/attest-build-provenance"),
            "{rendered}"
        );
    }
    assert!(
        !with.contains("{{sbom_steps_") && !without.contains("{{sbom_steps_"),
        "the markers must never reach a generated file"
    );
}

/// The posture manifest attestation (issue #1624) rides the same keyless
/// pipeline as the image and SBOM attestations, needs nothing from the
/// autumn CLI, and so survives a CLI pin too old for `autumn sbom`.
#[test]
fn every_deploy_workflow_attests_the_security_posture_manifest() {
    for template in [
        include_str!("../../templates/release/gcp-deploy.yml.tmpl"),
        include_str!("../../templates/release/aws-deploy.yml.tmpl"),
        include_str!("../../templates/release/azure-deploy.yml.tmpl"),
    ] {
        for cli_version in ["0.7.1", "0.7.0"] {
            let rendered = render_for_cli(template, "my-app", false, InWeb, cli_version);
            assert!(
                rendered.contains("Attest the security posture manifest"),
                "posture attestation missing for CLI {cli_version}:\n{rendered}"
            );
            assert!(
                rendered.contains("POSTURE_MANIFEST: security-posture.json"),
                "the manifest path must be one variable a member can change:\n{rendered}"
            );
            assert!(
                rendered.contains("subject-path: ${{ env.POSTURE_MANIFEST }}"),
                "the attested subject must be the committed manifest:\n{rendered}"
            );
            assert!(
                rendered.contains("if: hashFiles(env.POSTURE_MANIFEST) != ''"),
                "an app with no committed manifest must not fail its deploy:\n{rendered}"
            );
            // A missing manifest is a visible warning, never a hard failure.
            let warning = rendered
                .split("- name: Warn when the security posture manifest is missing")
                .nth(1)
                .unwrap_or_else(|| panic!("no warning step:\n{rendered}"));
            let step = warning.split("\n      - ").next().unwrap();
            assert!(
                step.contains("if: hashFiles(env.POSTURE_MANIFEST) == ''"),
                "{step}"
            );
            assert!(step.contains("::warning::"), "{step}");
            assert!(!step.contains("exit 1"), "{step}");
        }
    }
}

#[test]
fn dockerfile_has_three_stages() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    let from_count = content.lines().filter(|l| l.starts_with("FROM ")).count();
    assert!(
        from_count >= 3,
        "Dockerfile must have at least 3 FROM stages (chef, planner, builder, runtime); got {from_count}"
    );
}

#[test]
fn dockerfile_copies_production_config_as_runtime_autumn_toml() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("autumn.production.toml.example"),
        "Dockerfile must COPY autumn.production.toml.example into the runtime image so \
             the container binds to 0.0.0.0 (not the dev 127.0.0.1) without manual edits"
    );
}

#[test]
fn dockerfile_runtime_uses_debian_slim() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("debian:bookworm-slim"),
        "runtime stage must use debian:bookworm-slim"
    );
}

#[test]
fn dockerfile_runtime_installs_libpq_and_tini() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("libpq"),
        "runtime must install libpq for Diesel"
    );
    assert!(
        content.contains("tini"),
        "runtime must install tini as init process"
    );
    assert!(
        content.contains("ca-certificates"),
        "runtime must install ca-certificates"
    );
}

#[test]
fn dockerfile_uses_disk_build_without_embed_feature() {
    // A project scaffolded before embedding existed has no `embed-assets` feature; its Docker
    // build must keep working.
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("RUN cargo auditable build --release"),
        "non-embed project must use the disk-based build: {content}"
    );
    assert!(
        !content.contains("RUN autumn build --embed"),
        "non-embed project must not require the embed-assets feature"
    );
    assert!(
        content.contains("/app/static"),
        "non-embed build must COPY the static/ sidecar into the runtime image"
    );
}

#[test]
fn dockerfile_embeds_when_project_has_embed_feature() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().to_path_buf();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n\
             [features]\nembed-assets = [\"autumn-web/embed-assets\"]\n",
    )
    .unwrap();
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("autumn build --embed"),
        "embed-feature project must build the embedded single binary: {content}"
    );
    assert!(
        !content.contains("/app/static"),
        "embedded build must not COPY a static/ sidecar into the runtime image"
    );
}

#[test]
fn dockerfile_copies_migrations() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("migrations"),
        "Dockerfile must COPY migrations into runtime image"
    );
}

#[test]
fn dockerfile_defers_migrations_to_one_shot_primary_job() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        !content.contains("auto_migrate_in_production = true"),
        "Dockerfile must not enable startup migrations for every web replica"
    );
    assert!(
        content.contains("autumn migrate"),
        "Dockerfile must document the explicit primary-role migration job"
    );
}

#[test]
fn dockerfile_installs_autumn_cli_for_migration_jobs() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("cargo install")
            && content.contains("autumn-cli")
            && content.contains("/usr/local/bin/autumn"),
        "Dockerfile must include the autumn CLI used by one-shot migration jobs"
    );
}

#[test]
fn dockerfile_installs_diesel_cli_for_migration_jobs() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("cargo install")
            && content.contains("diesel_cli")
            && content.contains("libpq-dev")
            && content.contains("--features postgres")
            && content.contains("/usr/local/bin/diesel"),
        "Dockerfile must include the diesel CLI used by autumn migrate"
    );
}

#[test]
fn dockerfile_has_healthcheck() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("HEALTHCHECK"),
        "Dockerfile must have a HEALTHCHECK directive"
    );
    assert!(
        content.contains("localhost:3000/startup"),
        "HEALTHCHECK must probe the /startup endpoint"
    );
}

/// Extract the generated `HEALTHCHECK`'s shell command (everything after
/// `CMD`), with the Dockerfile line continuations left intact — `sh`
/// accepts them verbatim, so the string can be executed as-is.
fn healthcheck_command(dockerfile: &str) -> String {
    let mut lines = dockerfile
        .lines()
        .skip_while(|line| !line.starts_with("HEALTHCHECK"));
    let mut instruction = String::new();
    for line in &mut lines {
        instruction.push_str(line);
        instruction.push('\n');
        if !line.trim_end().ends_with('\\') {
            break;
        }
    }
    let cmd_at = instruction
        .find("CMD ")
        .unwrap_or_else(|| panic!("HEALTHCHECK has no CMD: {instruction}"));
    instruction[cmd_at + 4..].to_owned()
}

/// Issue #1603 AC6: an image whose app terminates TLS itself
/// (`[server.tls]`) answers `/startup` over **HTTPS**, so a HEALTHCHECK
/// hardcoded to `http://` marks that container permanently unhealthy —
/// and in compose, `depends_on: condition: service_healthy` never
/// releases. The probe URL must therefore be overridable at runtime.
#[test]
fn dockerfile_healthcheck_url_is_overridable_for_direct_tls() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    let healthcheck = healthcheck_command(&content);
    assert!(
        healthcheck.contains("AUTUMN_HEALTHCHECK_URL"),
        "HEALTHCHECK must honor $AUTUMN_HEALTHCHECK_URL so an HTTPS-terminating \
             image can be probed over https://, got: {healthcheck}"
    );
    assert!(
        healthcheck.contains("http://localhost:3000/startup"),
        "the default probe URL must stay today's plain-HTTP one, got: {healthcheck}"
    );
    assert!(
        healthcheck.contains("AUTUMN_HEALTHCHECK_INSECURE"),
        "an HTTPS-terminating image needs a way to skip verification on its own \
             loopback probe, got: {healthcheck}"
    );
}

/// The probe skips certificate verification only when the operator says so
/// with `AUTUMN_HEALTHCHECK_INSECURE`, never by inferring it from the URL:
/// `user@host`, `#fragment` and lookalike hostnames all yield URLs that
/// read as loopback but that curl resolves elsewhere, so a URL parser here
/// silently turns verification off for a remote endpoint.
///
/// Runs the generated command under `sh` with `curl` stubbed out, so this
/// asserts the shell's real behavior rather than the template's text.
#[cfg(unix)]
#[test]
fn dockerfile_healthcheck_skips_verification_only_on_explicit_opt_in() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    let healthcheck = healthcheck_command(&content);

    // `curl` becomes a shell function that echoes its arguments to stderr
    // (stdout is redirected to /dev/null by the probe itself).
    let harness = format!("curl() {{ printf '%s\\n' \"$*\" >&2; }}\n{healthcheck}");

    // (url, AUTUMN_HEALTHCHECK_INSECURE, expect --insecure)
    let cases: [(Option<&str>, Option<&str>, bool); 7] = [
        // Default: a plain-HTTP probe with verification on.
        (None, None, false),
        // An https URL alone does not opt in.
        (Some("https://localhost:3000/startup"), None, false),
        // The documented direct-TLS pairing.
        (Some("https://localhost:3000/startup"), Some("1"), true),
        // Any non-empty value opts in; the value itself is not parsed.
        (Some("https://localhost:3000/startup"), Some("true"), true),
        // An empty value is not an opt-in.
        (Some("https://localhost:3000/startup"), Some(""), false),
        // URLs that a parser would have mistaken for loopback stay verified
        // unless the operator opted in — curl resolves both remotely.
        (
            Some("https://localhost:3000@remote.example/startup"),
            None,
            false,
        ),
        (
            Some("https://remote.example#@localhost/startup"),
            None,
            false,
        ),
    ];

    for (url, insecure, expect_insecure) in cases {
        let mut command = std::process::Command::new("sh");
        command.arg("-c").arg(&harness);
        command.env_remove("AUTUMN_HEALTHCHECK_URL");
        command.env_remove("AUTUMN_HEALTHCHECK_INSECURE");
        if let Some(url) = url {
            command.env("AUTUMN_HEALTHCHECK_URL", url);
        }
        if let Some(insecure) = insecure {
            command.env("AUTUMN_HEALTHCHECK_INSECURE", insecure);
        }
        let output = command.output().expect("run the probe under sh");
        let invocation = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            output.status.success(),
            "the probe should exit 0 for {url:?}/{insecure:?}, got {:?}: {invocation}",
            output.status
        );
        assert_eq!(
            invocation.contains("--insecure"),
            expect_insecure,
            "certificate verification for url={url:?} insecure={insecure:?} must {} be \
                 skipped; curl was called as: {invocation}",
            if expect_insecure { "" } else { "NOT" }
        );
        // The probe must hit the URL it was given, verbatim.
        let expected_url = url.unwrap_or("http://localhost:3000/startup");
        assert!(
            invocation.contains(expected_url),
            "the probe must request {expected_url}; curl was called as: {invocation}"
        );
    }
}

#[test]
fn dockerfile_exposes_port_3000() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-app");
    init(&dir, "my-app", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("EXPOSE 3000"),
        "Dockerfile must EXPOSE 3000"
    );
}

#[test]
fn dockerfile_substitutes_project_name() {
    let tmp = TempDir::new().unwrap();
    let dir = make_project(&tmp, "my-blog");
    init(&dir, "my-blog", false, Target::Default, InWeb).unwrap();
    let content = fs::read_to_string(dir.join("Dockerfile")).unwrap();
    assert!(
        content.contains("my-blog"),
        "Dockerfile must contain the substituted project name"
    );
    assert!(
        !content.contains("{{project_name}}"),
        "Dockerfile must not contain unsubstituted {{{{project_name}}}}"
    );
    assert!(
        !content.contains("{{"),
        "Dockerfile must not contain any unsubstituted template placeholders"
    );
}
