use std::path::{Path, PathBuf};

use super::*;
use crate::cli::{
    A11ySubcommands, CacheSubcommands, CanaryCommands, CheckSubcommands, Commands, ConfigCommands,
    ContractsSubcommands, CredentialsCommands, DbCommands, DeployCommands, DrainCommands,
    EdgeCommands, ExperimentsCommands, GenerateCommands, I18nSubcommands, IndexSubcommands,
    JobsSubcommands, LoadShedCommands, LogsCommands, MaintenanceCommands, MigrateCommands,
    OffsiteCommands, OpenApiSubcommands, PluginSubcommands, PostureSubcommands, ReleaseCommands,
    RoutesSubcommands, ScheduleCommands, SchemaOrgSubcommands, ServeCommands, ShardSubcommand,
    SloCommands, TokenCommands, db_retention_mode, normalize_pin,
};

/// Parse `autumn fleet ...` into the `fleet` module's command.
fn fleet_command(args: &[&str]) -> fleet::FleetCommand {
    let cli = Cli::try_parse_from(["autumn", "fleet"].iter().chain(args)).unwrap();
    match cli.command {
        Commands::Fleet(cmd) => cmd.into_command(),
        _ => panic!("expected the fleet command"),
    }
}

#[test]
fn fleet_subcommands_parse_into_fleet_commands() {
    use fleet::FleetCommand;
    assert_eq!(
        fleet_command(&["list", "--open", "--json", "--profile", "prod"]),
        FleetCommand::List {
            profile: Some("prod".to_owned()),
            open: true,
            json: true
        }
    );
    assert_eq!(
        fleet_command(&["migrate"]),
        FleetCommand::Migrate {
            profile: None,
            concurrency: 8,
            key: None
        }
    );
    assert_eq!(
        fleet_command(&["migrate", "--concurrency", "2", "--key", "tenant:acme"]),
        FleetCommand::Migrate {
            profile: None,
            concurrency: 2,
            key: Some("tenant:acme".to_owned())
        }
    );
    assert_eq!(
        fleet_command(&["backup", "tenant:acme", "/backups/acme.db"]),
        FleetCommand::Backup {
            profile: None,
            key: "tenant:acme".to_owned(),
            dest: std::path::PathBuf::from("/backups/acme.db")
        }
    );
    assert_eq!(
        fleet_command(&["delete", "tenant:acme", "--force"]),
        FleetCommand::Delete {
            profile: None,
            key: "tenant:acme".to_owned(),
            force: true
        }
    );
    assert_eq!(
        fleet_command(&[
            "restore",
            "slot:00042",
            "--timestamp",
            "2026-10-01T12:00:00Z"
        ]),
        FleetCommand::Restore {
            profile: None,
            key: "slot:00042".to_owned(),
            timestamp: Some("2026-10-01T12:00:00Z".to_owned()),
            from: None,
            allow_rekey: false,
            clear_tombstone: false,
            force: false
        }
    );
    assert_eq!(
        fleet_command(&[
            "lake",
            "q.sql",
            "--out",
            "q.csv",
            "--table",
            "notes",
            "--table",
            "orders",
            "--markers-only"
        ]),
        FleetCommand::Lake {
            profile: None,
            sql: std::path::PathBuf::from("q.sql"),
            out: Some(std::path::PathBuf::from("q.csv")),
            keep: None,
            timestamp: None,
            concurrency: 4,
            tables: vec!["notes".to_owned(), "orders".to_owned()],
            scratch: None,
            skip_failed: false,
            markers_only: true
        }
    );
    // Zero would migrate nothing at all.
    assert!(Cli::try_parse_from(["autumn", "fleet", "migrate", "--concurrency", "0"]).is_err());
    assert!(
        Cli::try_parse_from(["autumn", "fleet", "lake", "q.sql", "--concurrency", "0"]).is_err()
    );
}

#[test]
fn fleet_restore_from_a_file_parses() {
    use fleet::FleetCommand;
    assert_eq!(
        fleet_command(&[
            "restore",
            "tenant:acme",
            "--from",
            "/backups/acme.db",
            "--allow-rekey",
            "--clear-tombstone",
            "--force"
        ]),
        FleetCommand::Restore {
            profile: None,
            key: "tenant:acme".to_owned(),
            timestamp: None,
            from: Some(std::path::PathBuf::from("/backups/acme.db")),
            allow_rekey: true,
            clear_tombstone: true,
            force: true
        }
    );
    // A file restore has no point in time.
    assert!(
        Cli::try_parse_from([
            "autumn",
            "fleet",
            "restore",
            "tenant:acme",
            "--from",
            "a.db",
            "--timestamp",
            "2026-10-01T12:00:00Z"
        ])
        .is_err()
    );
    // The file options need a file.
    for flag in ["--allow-rekey", "--clear-tombstone"] {
        assert!(
            Cli::try_parse_from(["autumn", "fleet", "restore", "tenant:acme", flag]).is_err(),
            "{flag}"
        );
    }
}

#[test]
fn parse_new_subcommand() {
    let cli = Cli::try_parse_from(["autumn", "new", "my-app"]).unwrap();
    match cli.command {
        Commands::New { ref name, .. } => {
            assert_eq!(name.as_deref(), Some("my-app"));
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_with_underscores() {
    let cli = Cli::try_parse_from(["autumn", "new", "my_app"]).unwrap();
    match cli.command {
        Commands::New { ref name, .. } => {
            assert_eq!(name.as_deref(), Some("my_app"));
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_with_i18n_flag() {
    let cli = Cli::try_parse_from(["autumn", "new", "my-app", "--with-i18n"]).unwrap();
    match cli.command {
        Commands::New {
            ref name,
            with_i18n,
            ..
        } => {
            assert_eq!(name.as_deref(), Some("my-app"));
            assert!(with_i18n);
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_without_i18n_flag_defaults_off() {
    let cli = Cli::try_parse_from(["autumn", "new", "my-app"]).unwrap();
    match cli.command {
        Commands::New { with_i18n, .. } => assert!(!with_i18n),
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_starter_flag() {
    let cli = Cli::try_parse_from(["autumn", "new", "acme", "--starter", "saas"]).unwrap();
    match cli.command {
        Commands::New {
            ref name,
            ref starter,
            ..
        } => {
            assert_eq!(name.as_deref(), Some("acme"));
            assert_eq!(starter.as_deref(), Some("saas"));
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_list_starters_without_name() {
    let cli = Cli::try_parse_from(["autumn", "new", "--list-starters"]).unwrap();
    match cli.command {
        Commands::New {
            name,
            list_starters,
            ..
        } => {
            assert!(name.is_none());
            assert!(list_starters);
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_starter_ref_and_yes() {
    let cli = Cli::try_parse_from([
        "autumn",
        "new",
        "acme",
        "--starter",
        "owner/repo",
        "--starter-ref",
        "v1.2.0",
        "--yes",
    ])
    .unwrap();
    match cli.command {
        Commands::New {
            starter,
            starter_ref,
            yes,
            ..
        } => {
            assert_eq!(starter.as_deref(), Some("owner/repo"));
            assert_eq!(starter_ref.as_deref(), Some("v1.2.0"));
            assert!(yes);
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_without_starter_defaults_none() {
    let cli = Cli::try_parse_from(["autumn", "new", "acme"]).unwrap();
    match cli.command {
        Commands::New {
            starter,
            list_starters,
            yes,
            ..
        } => {
            assert!(starter.is_none());
            assert!(!list_starters);
            assert!(!yes);
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_setup_subcommand() {
    let cli = Cli::try_parse_from(["autumn", "setup"]).unwrap();
    assert!(matches!(cli.command, Commands::Setup { force: false }));
}

#[test]
fn parse_setup_with_force() {
    let cli = Cli::try_parse_from(["autumn", "setup", "--force"]).unwrap();
    assert!(matches!(cli.command, Commands::Setup { force: true }));
}

#[test]
fn parse_deploy_up_bake_secs() {
    let cli = Cli::try_parse_from(["autumn", "deploy", "up"]).unwrap();
    let Commands::Deploy(DeployCommands::Up { bake_secs, .. }) = cli.command else {
        panic!("expected deploy up");
    };
    assert_eq!(bake_secs, None);
    let cli = Cli::try_parse_from(["autumn", "deploy", "up", "--bake-secs", "300"]).unwrap();
    let Commands::Deploy(DeployCommands::Up { bake_secs, .. }) = cli.command else {
        panic!("expected deploy up");
    };
    assert_eq!(bake_secs, Some(300));
    assert!(Cli::try_parse_from(["autumn", "deploy", "up", "--bake-secs", "-1"]).is_err());
}

#[test]
fn parse_slo_generate_defaults_and_flags() {
    let cli = Cli::try_parse_from(["autumn", "slo", "generate"]).unwrap();
    let Commands::Slo(SloCommands::Generate(args)) = cli.command else {
        panic!("expected slo generate");
    };
    assert_eq!(args.out_dir, PathBuf::from("deploy/slo"));
    assert_eq!(args.prometheus_url, slo::DEFAULT_PROMETHEUS_URL);
    assert!(args.app.is_none() && args.selector.is_none() && !args.check);

    let cli = Cli::try_parse_from([
        "autumn",
        "slo",
        "generate",
        "--out-dir",
        "ops/slo",
        "--app",
        "shop",
        "--selector",
        "job=\"shop\"",
        "--prometheus-url",
        "http://prom:9090",
        "--rule-label",
        "release=kps",
        "--rule-label",
        "team=pay",
        "--check",
    ])
    .unwrap();
    let Commands::Slo(SloCommands::Generate(args)) = cli.command else {
        panic!("expected slo generate");
    };
    assert_eq!(args.out_dir, PathBuf::from("ops/slo"));
    assert_eq!(args.app.as_deref(), Some("shop"));
    assert_eq!(args.rule_label, ["release=kps", "team=pay"]);
    assert_eq!(args.selector.as_deref(), Some("job=\"shop\""));
    assert_eq!(args.prometheus_url, "http://prom:9090");
    assert!(args.check);
}

#[test]
fn parse_slo_check_reads_the_log_path() {
    let cli = Cli::try_parse_from(["autumn", "slo", "check", "--log", "-"]).unwrap();
    let Commands::Slo(SloCommands::Check { log }) = cli.command else {
        panic!("expected slo check");
    };
    assert_eq!(log, PathBuf::from("-"));
    assert!(Cli::try_parse_from(["autumn", "slo", "check"]).is_err());
}

#[test]
fn parse_slo_replay_reads_the_log_path() {
    let cli = Cli::try_parse_from(["autumn", "slo", "replay", "--log", "incident.log"]).unwrap();
    let Commands::Slo(SloCommands::Replay { log }) = cli.command else {
        panic!("expected slo replay");
    };
    assert_eq!(log, PathBuf::from("incident.log"));
    assert!(Cli::try_parse_from(["autumn", "slo", "replay"]).is_err());
}

#[test]
fn parse_slo_suggest_reads_the_log_path_and_route_count() {
    for (extra, expected) in [(&[][..], 3), (&["--routes", "0"][..], 0)] {
        let args = ["autumn", "slo", "suggest", "--log", "-"];
        let cli = Cli::try_parse_from(args.iter().chain(extra)).unwrap();
        let Commands::Slo(SloCommands::Suggest { log, routes }) = cli.command else {
            panic!("expected slo suggest");
        };
        assert_eq!(log, PathBuf::from("-"));
        assert_eq!(routes, expected);
    }
    assert!(Cli::try_parse_from(["autumn", "slo", "suggest"]).is_err());
}

#[test]
fn parse_experiments_plan_reads_percentages_and_needs_a_name_or_weights() {
    let parse = |extra: &[&str]| {
        let args = ["autumn", "experiments", "plan", "--baseline", "4%"];
        Cli::try_parse_from(args.iter().chain(extra))
    };
    let cli = parse(&["checkout_v2", "--detect", "150%"]).unwrap();
    let Commands::Experiments(ExperimentsCommands::Plan {
        name,
        baseline,
        detect,
        alpha,
        power,
        ..
    }) = cli.command
    else {
        panic!("expected experiments plan");
    };
    assert_eq!(name.as_deref(), Some("checkout_v2"));
    assert_eq!((baseline, detect), (0.04, Some(1.5)));
    assert_eq!((alpha, power), (0.05, 0.8));

    assert!(parse(&["--weights", "a=1,b=1"]).is_ok());
    assert!(parse(&[]).is_err(), "neither a name nor weights");
    assert!(parse(&["checkout_v2", "--per-day", "0"]).is_err());
}

#[test]
fn parse_canary_verdict_errors_flag() {
    let base = [
        "autumn",
        "canary",
        "verdict",
        "--baseline",
        "stable.log",
        "--candidate",
        "canary.log",
    ];
    let errors_of = |cli: Cli| {
        let Commands::Canary(CanaryCommands::Verdict { errors, .. }) = cli.command else {
            panic!("expected canary verdict");
        };
        errors
    };
    assert!(!errors_of(Cli::try_parse_from(base).unwrap()));
    let with = base.iter().copied().chain(["--errors"]);
    assert!(errors_of(Cli::try_parse_from(with).unwrap()));
    let both = base.iter().copied().chain(["--errors", "--by-route"]);
    let Commands::Canary(CanaryCommands::Verdict {
        errors, by_route, ..
    }) = Cli::try_parse_from(both).unwrap().command
    else {
        panic!("expected canary verdict");
    };
    assert!(errors && by_route);
}

#[test]
fn parse_canary_verdict_log_families_flag() {
    let base = [
        "autumn",
        "canary",
        "verdict",
        "--baseline",
        "stable.log",
        "--candidate",
        "canary.log",
    ];
    let flags_of = |cli: Cli| {
        let Commands::Canary(CanaryCommands::Verdict {
            errors,
            log_families,
            ..
        }) = cli.command
        else {
            panic!("expected canary verdict");
        };
        (errors, log_families)
    };
    assert_eq!(flags_of(Cli::try_parse_from(base).unwrap()), (false, false));
    let with = base.iter().copied().chain(["--log-families", "--errors"]);
    assert_eq!(flags_of(Cli::try_parse_from(with).unwrap()), (true, true));
    // Families are judged over the whole log, not per route.
    let by_route = base.iter().copied().chain(["--log-families", "--by-route"]);
    assert!(Cli::try_parse_from(by_route).is_err());
}

#[test]
fn parse_canary_watch_defaults_and_options() {
    let cli = Cli::try_parse_from([
        "autumn",
        "canary",
        "watch",
        "--baseline",
        "stable.log",
        "--candidate",
        "-",
    ])
    .unwrap();
    let Commands::Canary(CanaryCommands::Watch {
        baseline,
        candidate,
        significance,
        slow_quantile,
        accuracy,
        max_requests,
        warmup,
        rollback,
    }) = cli.command
    else {
        panic!("expected canary watch");
    };
    assert_eq!(warmup, 0);
    assert_eq!(baseline, PathBuf::from("stable.log"));
    assert_eq!(candidate, PathBuf::from("-"));
    assert!((significance - 0.01).abs() < f64::EPSILON);
    assert!((slow_quantile - 0.95).abs() < f64::EPSILON);
    assert!((accuracy - 0.01).abs() < f64::EPSILON);
    assert!(max_requests.is_none());
    assert!(!rollback);
    let cli = Cli::try_parse_from([
        "autumn",
        "canary",
        "watch",
        "--baseline",
        "stable.log",
        "--candidate",
        "canary.log",
        "--max-requests",
        "5000",
        "--slow-quantile",
        "0.99",
        "--warmup",
        "50",
        "--rollback",
    ])
    .unwrap();
    let Commands::Canary(CanaryCommands::Watch {
        max_requests,
        warmup,
        slow_quantile,
        rollback,
        ..
    }) = cli.command
    else {
        panic!("expected canary watch");
    };
    assert_eq!(max_requests, Some(5000));
    assert_eq!(warmup, 50);
    assert!((slow_quantile - 0.99).abs() < f64::EPSILON);
    assert!(rollback);
}

#[test]
fn parse_logs_triage_defaults_and_options() {
    let cli = Cli::try_parse_from(["autumn", "logs", "triage", "--log", "app.log"]).unwrap();
    let Commands::Logs(LogsCommands::Triage {
        log,
        baseline,
        level,
        similarity,
        top,
        max_templates,
    }) = cli.command
    else {
        panic!("expected logs triage");
    };
    assert_eq!(log, PathBuf::from("app.log"));
    assert_eq!(max_templates, logs_triage::DEFAULT_MAX_TEMPLATES);
    assert!(baseline.is_none());
    assert_eq!(level, logs_triage::Level::Warn);
    assert!((similarity - logs_triage::DEFAULT_SIMILARITY).abs() < f64::EPSILON);
    assert_eq!(top, 20);

    let cli = Cli::try_parse_from([
        "autumn",
        "logs",
        "triage",
        "--log",
        "-",
        "--baseline",
        "stable.log",
        "--level",
        "error",
        "--similarity",
        "0.5",
        "--top",
        "3",
    ])
    .unwrap();
    let Commands::Logs(LogsCommands::Triage {
        baseline,
        level,
        similarity,
        top,
        ..
    }) = cli.command
    else {
        panic!("expected logs triage");
    };
    assert_eq!(baseline, Some(PathBuf::from("stable.log")));
    assert_eq!(level, logs_triage::Level::Error);
    assert!((similarity - 0.5).abs() < f64::EPSILON);
    assert_eq!(top, 3);
    assert!(Cli::try_parse_from(["autumn", "logs", "triage"]).is_err());
}

#[test]
fn parse_sbom_defaults_to_stdout() {
    let cli = Cli::try_parse_from(["autumn", "sbom"]).unwrap();
    let Commands::Sbom {
        output,
        verify,
        binary,
        locked,
        manifest_path,
        expect_version,
        all_features,
        features,
        no_default_features,
        filter_platform,
    } = cli.command
    else {
        panic!("expected Sbom command");
    };
    assert!(output.is_none());
    assert!(verify.is_none());
    assert!(binary.is_none());
    assert!(manifest_path.is_none());
    assert!(expect_version.is_none());
    assert!(
        !locked,
        "--locked must be opt-in so a stale app lockfile still builds"
    );
    assert!(
        !all_features,
        "the default feature set is what a build actually links, so it is \
             what the document describes by default"
    );
    assert!(features.is_none());
    assert!(
        !no_default_features,
        "the default feature set is what a build actually links by default, \
             so disabling it must be opt-in"
    );
    assert!(
        filter_platform.is_none(),
        "a source release is consumed on every platform, so no filter by default"
    );
}

#[test]
fn parse_sbom_filter_platform() {
    let cli = Cli::try_parse_from([
        "autumn",
        "sbom",
        "--filter-platform",
        "aarch64-unknown-linux-gnu",
    ])
    .unwrap();
    let Commands::Sbom {
        filter_platform, ..
    } = cli.command
    else {
        panic!("expected Sbom command");
    };
    assert_eq!(
        filter_platform.as_deref(),
        Some("aarch64-unknown-linux-gnu")
    );
}

#[test]
fn parse_sbom_features() {
    let cli = Cli::try_parse_from(["autumn", "sbom", "--features", "embed-assets"]).unwrap();
    let Commands::Sbom { features, .. } = cli.command else {
        panic!("expected Sbom command");
    };
    assert_eq!(features.as_deref(), Some("embed-assets"));
}

#[test]
fn parse_sbom_no_default_features() {
    let cli = Cli::try_parse_from(["autumn", "sbom", "--no-default-features"]).unwrap();
    let Commands::Sbom {
        no_default_features,
        ..
    } = cli.command
    else {
        panic!("expected Sbom command");
    };
    assert!(no_default_features);
}

#[test]
fn parse_sbom_output_and_locked() {
    let cli =
        Cli::try_parse_from(["autumn", "sbom", "--output", "sbom.cdx.json", "--locked"]).unwrap();
    let Commands::Sbom { output, locked, .. } = cli.command else {
        panic!("expected Sbom command");
    };
    assert_eq!(output.unwrap().to_str().unwrap(), "sbom.cdx.json");
    assert!(locked);
}

#[test]
fn parse_sbom_expect_version() {
    let cli = Cli::try_parse_from(["autumn", "sbom", "--expect-version", "0.7.0"]).unwrap();
    let Commands::Sbom { expect_version, .. } = cli.command else {
        panic!("expected Sbom command");
    };
    assert_eq!(expect_version.as_deref(), Some("0.7.0"));
}

#[test]
fn parse_sbom_verify() {
    let cli = Cli::try_parse_from(["autumn", "sbom", "--verify", "sbom.cdx.json"]).unwrap();
    let Commands::Sbom { verify, .. } = cli.command else {
        panic!("expected Sbom command");
    };
    assert_eq!(verify.unwrap().to_str().unwrap(), "sbom.cdx.json");
}

#[test]
fn parse_sbom_binary() {
    let cli = Cli::try_parse_from(["autumn", "sbom", "--binary", "/usr/local/bin/app"]).unwrap();
    let Commands::Sbom { binary, .. } = cli.command else {
        panic!("expected Sbom command");
    };
    assert_eq!(binary.unwrap().to_str().unwrap(), "/usr/local/bin/app");
}

#[test]
fn sbom_rejects_verifying_and_writing_at_once() {
    // Both would be silently contradictory: `--verify` never writes.
    assert!(
        Cli::try_parse_from(["autumn", "sbom", "--verify", "a.json", "--output", "b.json"])
            .is_err()
    );
}

#[test]
fn sbom_rejects_a_binary_combined_with_source_tree_flags() {
    // Each of these only means something when resolving a manifest; with
    // `--binary` they would be silently ignored.
    for flag in [
        vec!["--locked"],
        vec!["--all-features"],
        vec!["--features", "embed-assets"],
        vec!["--filter-platform", "x86_64-unknown-linux-gnu"],
        vec!["--verify", "sbom.cdx.json"],
    ] {
        let mut args = vec!["autumn", "sbom", "--binary", "app"];
        args.extend(flag.iter().copied());
        assert!(
            Cli::try_parse_from(&args).is_err(),
            "`autumn sbom --binary` must reject {flag:?}"
        );
    }
}

#[test]
fn sbom_rejects_a_binary_and_a_manifest_at_once() {
    // `--binary` reads a compiled artifact; a manifest path is meaningless
    // there and would quietly be ignored.
    assert!(
        Cli::try_parse_from([
            "autumn",
            "sbom",
            "--binary",
            "app",
            "--manifest-path",
            "Cargo.toml"
        ])
        .is_err()
    );
}

#[test]
fn new_rejects_removed_wasm_flag() {
    assert!(Cli::try_parse_from(["autumn", "new", "my-app", "--wasm"]).is_err());
}

#[test]
fn setup_rejects_removed_wasm_flag() {
    assert!(Cli::try_parse_from(["autumn", "setup", "--wasm"]).is_err());
}

#[test]
fn no_args_is_error() {
    assert!(Cli::try_parse_from(["autumn"]).is_err());
}

#[test]
fn parse_generate_auth_totp_flag() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "User", "--totp"]).unwrap();
    match cli.command {
        Commands::Generate(GenerateCommands::Auth { name, totp, .. }) => {
            assert_eq!(name, "User");
            assert!(totp, "--totp must set the totp flag");
        }
        _ => panic!("expected Generate Auth command"),
    }
}

#[test]
fn generate_auth_totp_defaults_off() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "User"]).unwrap();
    match cli.command {
        Commands::Generate(GenerateCommands::Auth { totp, .. }) => {
            assert!(!totp, "totp must default to off");
        }
        _ => panic!("expected Generate Auth command"),
    }
}

#[test]
fn new_without_name_parses_with_name_none() {
    // The name is optional to clap so `--list-starters` can run alone; dispatch
    // rejects a run with neither.
    let cli = Cli::try_parse_from(["autumn", "new"]).unwrap();
    match cli.command {
        Commands::New {
            name,
            list_starters,
            ..
        } => {
            assert!(name.is_none());
            assert!(!list_starters);
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_build_subcommand() {
    let cli = Cli::try_parse_from(["autumn", "build"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Build {
            debug: false,
            package: None,
            bin: None,
            embed: false,
            features: None,
            edge: false,
            auditable: false,
        }
    ));
}

#[test]
fn parse_build_auditable() {
    // The production Dockerfile passes this so the shipped binary carries
    // its own dependency list (issue #1615).
    let cli = Cli::try_parse_from(["autumn", "build", "--embed", "--auditable"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Build {
            embed: true,
            auditable: true,
            ..
        }
    ));
}

#[test]
fn parse_build_debug() {
    let cli = Cli::try_parse_from(["autumn", "build", "--debug"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Build {
            debug: true,
            package: None,
            bin: None,
            embed: false,
            features: None,
            edge: false,
            auditable: false,
        }
    ));
}

#[test]
fn parse_edge_serve() {
    let cli = Cli::try_parse_from([
        "autumn",
        "edge",
        "serve",
        "--origin",
        "https://origin.example.com",
        "--response-header",
        "x-a: 1",
        "--response-header",
        "x-b: 2",
        "--trusted-proxy",
        "10.0.0.0/8",
    ])
    .unwrap();
    match cli.command {
        Commands::Edge {
            command:
                EdgeCommands::Serve {
                    capsule,
                    origin,
                    listen,
                    kv,
                    probe_path,
                    no_probe,
                    response_headers,
                    trusted_proxies,
                    quiet,
                },
        } => {
            assert_eq!(trusted_proxies, ["10.0.0.0/8"]);
            assert_eq!(capsule, "target/wasm32-wasip1/release/edge-capsule.wasm");
            assert_eq!(origin, "https://origin.example.com");
            assert_eq!(listen, "127.0.0.1:8787");
            assert_eq!(kv, None);
            assert_eq!(probe_path, "/");
            assert!(!no_probe && !quiet);
            assert_eq!(response_headers, ["x-a: 1", "x-b: 2"]);
        }
        _ => panic!("expected edge serve"),
    }
}

#[test]
fn parse_edge_serve_needs_an_origin() {
    assert!(Cli::try_parse_from(["autumn", "edge", "serve"]).is_err());
}

#[test]
fn parse_edge_bundle_defaults() {
    let cli =
        Cli::try_parse_from(["autumn", "edge", "bundle", "--origin", "https://o.example"]).unwrap();
    match cli.command {
        Commands::Edge {
            command:
                EdgeCommands::Bundle {
                    target,
                    capsule,
                    origin,
                    out,
                    name,
                    response_headers,
                    probe_path,
                    no_probe,
                    store,
                    shard,
                    base_domain,
                    identity,
                    session_cookie,
                },
        } => {
            assert_eq!(target, edge_bundle::BundleTarget::Cloudflare);
            assert_eq!(store, edge_bundle::EdgeStore::Kv);
            assert_eq!(shard, None);
            assert_eq!(base_domain, None);
            assert_eq!(identity, None);
            assert_eq!(session_cookie, None);
            assert_eq!(capsule, "target/wasm32-wasip1/release/edge-capsule.wasm");
            assert_eq!(origin.as_deref(), Some("https://o.example"));
            assert_eq!(out, "edge/cloudflare");
            assert_eq!(name, None);
            assert!(response_headers.is_empty());
            assert_eq!(probe_path, "/");
            assert!(!no_probe);
        }
        _ => panic!("expected edge bundle"),
    }
    assert!(
        Cli::try_parse_from(["autumn", "edge", "bundle", "--target", "lambda"]).is_err(),
        "an unknown target is a usage error"
    );
}

#[test]
fn parse_edge_bundle_durable_object_store() {
    let cli = Cli::try_parse_from([
        "autumn",
        "edge",
        "bundle",
        "--store",
        "durable-object",
        "--shard",
        "subdomain",
        "--base-domain",
        "example.com",
        "--identity",
        "session",
        "--session-cookie",
        "app_sid",
    ])
    .unwrap();
    match cli.command {
        Commands::Edge {
            command:
                EdgeCommands::Bundle {
                    store,
                    shard,
                    base_domain,
                    identity,
                    session_cookie,
                    ..
                },
        } => {
            assert_eq!(store, edge_bundle::EdgeStore::DurableObject);
            assert_eq!(shard, Some(edge_bundle::EdgeShard::Subdomain));
            assert_eq!(base_domain.as_deref(), Some("example.com"));
            assert_eq!(identity, Some(edge_bundle::EdgeIdentitySource::Session));
            assert_eq!(session_cookie.as_deref(), Some("app_sid"));
        }
        _ => panic!("expected edge bundle"),
    }
    assert!(
        Cli::try_parse_from(["autumn", "edge", "bundle", "--store", "d1"]).is_err(),
        "an unknown store is a usage error"
    );
}

#[test]
fn parse_edge_ttfb() {
    let cli = Cli::try_parse_from([
        "autumn", "edge", "ttfb", "--edge", "http://e", "--origin", "http://o", "--path", "/a",
        "--path", "/b", "--rounds", "7",
    ])
    .unwrap();
    match cli.command {
        Commands::Edge {
            command:
                EdgeCommands::Ttfb {
                    edge,
                    origin,
                    paths,
                    rounds,
                    min_reduction,
                    divergence_only,
                },
        } => {
            assert!(!divergence_only);
            assert_eq!((edge.as_str(), origin.as_str()), ("http://e", "http://o"));
            assert_eq!(paths, ["/a", "/b"]);
            assert_eq!(rounds, 7);
            assert!((min_reduction - 50.0).abs() < f64::EPSILON);
        }
        _ => panic!("expected edge ttfb"),
    }
    assert!(
        Cli::try_parse_from(["autumn", "edge", "ttfb", "--edge", "e", "--origin", "o"]).is_err(),
        "--path is required"
    );
}

#[test]
fn parse_edge_ttfb_min_reduction_takes_a_finite_number() {
    let base = [
        "autumn", "edge", "ttfb", "--edge", "e", "--origin", "o", "--path", "/a",
    ];
    let parse = |value: &str| {
        let mut args = base.to_vec();
        args.extend(["--min-reduction", value]);
        Cli::try_parse_from(args)
    };
    match parse("-10").unwrap().command {
        Commands::Edge {
            command: EdgeCommands::Ttfb { min_reduction, .. },
        } => assert!((min_reduction + 10.0).abs() < f64::EPSILON),
        _ => panic!("expected edge ttfb"),
    }
    for bad in ["NaN", "inf", "x"] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn parse_edge_ttfb_divergence_only() {
    let cli = Cli::try_parse_from([
        "autumn",
        "edge",
        "ttfb",
        "--edge",
        "http://e",
        "--origin",
        "http://o",
        "--path",
        "/a",
        "--divergence-only",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Commands::Edge {
            command: EdgeCommands::Ttfb {
                divergence_only: true,
                ..
            }
        }
    ));
}

#[test]
fn parse_build_edge_flag() {
    let cli = Cli::try_parse_from(["autumn", "build", "--edge"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Build {
            debug: false,
            embed: false,
            edge: true,
            ..
        }
    ));
}

#[test]
fn parse_build_with_package() {
    let cli = Cli::try_parse_from(["autumn", "build", "-p", "blog"]).unwrap();
    match cli.command {
        Commands::Build {
            debug,
            package,
            bin,
            embed,
            ..
        } => {
            assert!(!debug);
            assert!(!embed);
            assert!(bin.is_none());
            assert_eq!(package.as_deref(), Some("blog"));
        }
        _ => panic!("expected Build command"),
    }
}

#[test]
fn parse_build_with_bin() {
    let cli = Cli::try_parse_from(["autumn", "build", "--embed", "--bin", "server"]).unwrap();
    match cli.command {
        Commands::Build { embed, bin, .. } => {
            assert!(embed);
            assert_eq!(bin.as_deref(), Some("server"));
        }
        _ => panic!("expected Build command"),
    }
}

#[test]
fn parse_build_with_embed() {
    let cli = Cli::try_parse_from(["autumn", "build", "--embed"]).unwrap();
    match cli.command {
        Commands::Build { embed, debug, .. } => {
            assert!(embed, "--embed must set the embed flag");
            assert!(!debug);
        }
        _ => panic!("expected Build command"),
    }
}

#[test]
fn parse_build_with_long_package() {
    let cli = Cli::try_parse_from(["autumn", "build", "--package", "blog", "--debug"]).unwrap();
    match cli.command {
        Commands::Build { debug, package, .. } => {
            assert!(debug);
            assert_eq!(package.as_deref(), Some("blog"));
        }
        _ => panic!("expected Build command"),
    }
}

#[test]
fn parse_build_with_features() {
    let cli = Cli::try_parse_from([
        "autumn",
        "build",
        "--embed",
        "--features",
        "autumn-web/managed-pg-bundled",
    ])
    .unwrap();
    match cli.command {
        Commands::Build {
            embed, features, ..
        } => {
            assert!(embed);
            assert_eq!(
                features.as_deref(),
                Some("autumn-web/managed-pg-bundled"),
                "--features must be captured"
            );
        }
        _ => panic!("expected Build command"),
    }
}

#[test]
fn parse_dev_subcommand() {
    let cli = Cli::try_parse_from(["autumn", "dev"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Dev {
            package: None,
            show_config: false,
            ui: false,
            with_ui: false,
        }
    ));
}

#[test]
fn parse_dev_ui_flags() {
    let cli = Cli::try_parse_from(["autumn", "dev", "--ui"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Dev {
            ui: true,
            with_ui: false,
            ..
        }
    ));
    let cli = Cli::try_parse_from(["autumn", "dev", "--with-ui", "-p", "app"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Dev {
            ui: false,
            with_ui: true,
            ..
        }
    ));
    assert!(Cli::try_parse_from(["autumn", "dev", "--ui", "--with-ui"]).is_err());
}

#[test]
fn serve_parses_daemon_flag() {
    let cli = Cli::try_parse_from(["autumn", "serve", "--daemon"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Serve {
            action: None,
            daemon: true,
            bundled_pg: false,
            ..
        }
    ));
}

#[test]
fn serve_service_subcommands_parse() {
    for (argv, expected) in [
        (["autumn", "serve", "install-service"].as_slice(), "install"),
        (
            ["autumn", "serve", "uninstall-service"].as_slice(),
            "uninstall",
        ),
    ] {
        let cli = Cli::try_parse_from(argv).unwrap();
        match cli.command {
            Commands::Serve { action, .. } => {
                let got = match action {
                    Some(ServeCommands::InstallService) => "install",
                    Some(ServeCommands::UninstallService) => "uninstall",
                    _ => "other",
                };
                assert_eq!(got, expected, "{argv:?}");
            }
            _ => panic!("expected Serve for {argv:?}"),
        }
    }
}

#[test]
fn serve_flags_belong_to_serve_not_to_the_service_subcommand() {
    // clap hands everything after a subcommand name to that subcommand, and
    // `install-service` takes no arguments, so the flag must come before it (as
    // `--pin` and `--role` do for `restart`). In a script the wrong order only
    // shows as exit 2.
    let cli = Cli::try_parse_from(["autumn", "serve", "--bundled-pg", "install-service"])
        .expect("flags before the subcommand must parse");
    match cli.command {
        Commands::Serve {
            action, bundled_pg, ..
        } => {
            assert!(matches!(action, Some(ServeCommands::InstallService)));
            assert!(bundled_pg);
        }
        _ => panic!("expected Serve"),
    }
    assert!(
        Cli::try_parse_from(["autumn", "serve", "install-service", "--bundled-pg"]).is_err(),
        "a flag after the subcommand is a parse error, so callers must not \
             be told that spelling works"
    );
}

#[test]
fn run_service_carries_the_record_path_the_scm_was_registered_with() {
    let cli = Cli::try_parse_from([
        "autumn",
        "serve",
        "run-service",
        "--service-record",
        "C:\\state\\serve.service.toml",
    ])
    .unwrap();
    match cli.command {
        Commands::Serve { action, .. } => assert!(matches!(
            action,
            Some(ServeCommands::RunService {
                service_record: Some(_)
            })
        )),
        _ => panic!("expected Serve"),
    }
}

#[test]
fn normalize_pin_distinguishes_unpinned_from_absent() {
    // `--pin ""` is a deliberate unpin and must stay distinguishable from no
    // `--pin` at all, which leaves the app reading `[jobs] pin` itself.
    assert_eq!(normalize_pin(&[]), None);
    assert_eq!(normalize_pin(&[String::new()]), Some(vec![]));
    assert_eq!(
        normalize_pin(&[" critical ".to_owned(), String::new(), "default".to_owned()]),
        Some(vec!["critical".to_owned(), "default".to_owned()])
    );
}

#[test]
fn serve_stop_subcommand_parses() {
    let cli = Cli::try_parse_from(["autumn", "serve", "stop"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Serve {
            action: Some(ServeCommands::Stop),
            ..
        }
    ));
}

#[test]
fn serve_status_parses() {
    let cli = Cli::try_parse_from(["autumn", "serve", "status"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Serve {
            action: Some(ServeCommands::Status),
            ..
        }
    ));
}

#[test]
fn serve_restart_parses() {
    let cli = Cli::try_parse_from(["autumn", "serve", "restart"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Serve {
            action: Some(ServeCommands::Restart),
            ..
        }
    ));
}

/// #3543: `--role` takes a `[roles.<name>]` preset name. The app checks
/// that the name is declared. The CLI checks only the name grammar.
#[test]
fn serve_role_accepts_a_named_role() {
    for (given, forwarded) in [
        ("critical", "critical"),
        ("Worker", "worker"),
        ("jobs", "worker"),
    ] {
        let cli = Cli::try_parse_from(["autumn", "serve", "--role", given]).unwrap();
        match cli.command {
            Commands::Serve { role, .. } => {
                assert_eq!(role.as_deref(), Some(forwarded), "{given}");
            }
            _ => panic!("expected Serve command"),
        }
    }
    for bad in ["a b", "", "1st"] {
        assert!(
            Cli::try_parse_from(["autumn", "serve", "--role", bad]).is_err(),
            "{bad:?}"
        );
    }
}

/// Issue #1623, AC3: a worker-role process must be pinnable to a subset of
/// queues "via config/flags". `autumn serve --pin` is the flag half; it
/// accepts a comma-separated list (matching `AUTUMN_JOBS__PIN`, which it
/// forwards) and may be repeated.
#[test]
fn serve_parses_pin_as_a_comma_separated_list() {
    let cli = Cli::try_parse_from([
        "autumn",
        "serve",
        "--role",
        "worker",
        "--pin",
        "critical,default",
    ])
    .unwrap();
    match cli.command {
        Commands::Serve { pin, .. } => {
            assert_eq!(pin, vec!["critical".to_owned(), "default".to_owned()]);
        }
        _ => panic!("expected Serve command"),
    }
}

#[test]
fn serve_pin_can_be_repeated() {
    let cli =
        Cli::try_parse_from(["autumn", "serve", "--pin", "critical", "--pin", "bulk"]).unwrap();
    match cli.command {
        Commands::Serve { pin, .. } => {
            assert_eq!(pin, vec!["critical".to_owned(), "bulk".to_owned()]);
        }
        _ => panic!("expected Serve command"),
    }
}

/// AC4: an app that configures nothing new keeps today's behavior, so a bare
/// `autumn serve` must produce an empty pin (the CLI then leaves
/// `AUTUMN_JOBS__PIN` untouched and the child reads its own config).
#[test]
fn serve_pin_defaults_to_empty() {
    let cli = Cli::try_parse_from(["autumn", "serve"]).unwrap();
    match cli.command {
        Commands::Serve { pin, .. } => assert!(pin.is_empty()),
        _ => panic!("expected Serve command"),
    }
}

#[test]
fn serve_parses_bundled_pg_and_release() {
    let cli = Cli::try_parse_from(["autumn", "serve", "--bundled-pg", "--release"]).unwrap();
    match cli.command {
        Commands::Serve {
            bundled_pg,
            release,
            ..
        } => {
            assert!(bundled_pg);
            assert!(release);
        }
        _ => panic!("expected Serve command"),
    }
}

#[test]
fn parse_dev_with_package() {
    let cli = Cli::try_parse_from(["autumn", "dev", "-p", "hello"]).unwrap();
    match cli.command {
        Commands::Dev {
            package,
            show_config,
            ..
        } => {
            assert_eq!(package.as_deref(), Some("hello"));
            assert!(!show_config);
        }
        _ => panic!("expected Dev command"),
    }
}

#[test]
fn parse_dev_with_show_config() {
    let cli = Cli::try_parse_from(["autumn", "dev", "--show-config"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Dev {
            package: None,
            show_config: true,
            ..
        }
    ));
}

#[test]
fn parse_migrate_subcommand() {
    let cli = Cli::try_parse_from(["autumn", "migrate"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Migrate { action: None, .. }
    ));
}

#[test]
fn parse_migrate_status() {
    let cli = Cli::try_parse_from(["autumn", "migrate", "status"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Migrate {
            action: Some(MigrateCommands::Status),
            ..
        }
    ));
}

#[test]
fn parse_migrate_check() {
    let cli = Cli::try_parse_from(["autumn", "migrate", "check"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Migrate {
            action: Some(MigrateCommands::Check),
            ..
        }
    ));
}

#[test]
fn parse_migrate_no_subcommand_runs_migrations() {
    let cli = Cli::try_parse_from(["autumn", "migrate"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Migrate { action: None, .. }
    ));
}

#[test]
fn parse_monitor_defaults() {
    let cli = Cli::try_parse_from(["autumn", "monitor"]).unwrap();
    match cli.command {
        Commands::Monitor { url, interval, .. } => {
            assert_eq!(url, "http://localhost:3000");
            assert_eq!(interval, 1);
        }
        _ => panic!("expected Monitor command"),
    }
}

#[test]
fn parse_monitor_custom_url() {
    let cli =
        Cli::try_parse_from(["autumn", "monitor", "-u", "http://prod:8080", "-i", "5"]).unwrap();
    match cli.command {
        Commands::Monitor { url, interval, .. } => {
            assert_eq!(url, "http://prod:8080");
            assert_eq!(interval, 5);
        }
        _ => panic!("expected Monitor command"),
    }
}

#[test]
fn parse_export_defaults() {
    let cli = Cli::try_parse_from(["autumn", "export"]).unwrap();
    match cli.command {
        Commands::Export { url, output, .. } => {
            assert_eq!(url, "http://localhost:3000");
            assert_eq!(output, "autumn-diag.json");
        }
        _ => panic!("expected Export command"),
    }
}

#[test]
fn parse_export_custom() {
    let cli = Cli::try_parse_from([
        "autumn",
        "export",
        "-u",
        "http://prod:8080",
        "-o",
        "snapshot.json",
    ])
    .unwrap();
    match cli.command {
        Commands::Export { url, output, .. } => {
            assert_eq!(url, "http://prod:8080");
            assert_eq!(output, "snapshot.json");
        }
        _ => panic!("expected Export command"),
    }
}

#[test]
fn parse_monitor_with_an_iroh_url_and_relay() {
    let cli = Cli::try_parse_from([
        "autumn",
        "monitor",
        "-u",
        "iroh://af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d",
        "--iroh-relay",
        "n0",
        "--iroh-n0-dns",
        "--iroh-key",
        "/keys/ops.key",
    ])
    .unwrap();
    match cli.command {
        Commands::Monitor { url, iroh, .. } => {
            assert!(url.starts_with("iroh://"));
            assert_eq!(iroh.relay, vec!["n0".to_owned()]);
            assert!(iroh.n0_dns);
            assert_eq!(iroh.key, Some(std::path::PathBuf::from("/keys/ops.key")));
        }
        _ => panic!("expected Monitor command"),
    }
}

#[test]
fn parse_export_with_iroh_relays() {
    let cli = Cli::try_parse_from([
        "autumn",
        "export",
        "--iroh-relay",
        "https://r1.example,https://r2.example",
    ])
    .unwrap();
    match cli.command {
        Commands::Export { iroh, .. } => {
            assert_eq!(iroh.relay.len(), 2);
        }
        _ => panic!("expected Export command"),
    }
}

#[test]
fn parse_iroh_id() {
    let cli = Cli::try_parse_from(["autumn", "iroh", "id"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Iroh(iroh::IrohCommands::Id { .. })
    ));
}

#[test]
fn parse_iroh_forward_defaults_and_flags() {
    let id = "af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d";
    let cli = Cli::try_parse_from(["autumn", "iroh", "forward", id]).unwrap();
    match cli.command {
        Commands::Iroh(iroh::IrohCommands::Forward {
            peer,
            listen,
            allow_non_loopback,
            timeout_secs,
            ..
        }) => {
            assert_eq!(peer, id);
            assert_eq!(listen.to_string(), iroh::DEFAULT_LISTEN);
            assert!(!allow_non_loopback);
            assert_eq!(timeout_secs, iroh::DEFAULT_TIMEOUT_SECS);
        }
        _ => panic!("expected iroh forward"),
    }
    let cli = Cli::try_parse_from([
        "autumn",
        "iroh",
        "forward",
        id,
        "--listen",
        "0.0.0.0:9000",
        "--allow-non-loopback",
        "--timeout-secs",
        "5",
    ])
    .unwrap();
    match cli.command {
        Commands::Iroh(iroh::IrohCommands::Forward {
            listen,
            allow_non_loopback,
            timeout_secs,
            ..
        }) => {
            assert_eq!(listen.to_string(), "0.0.0.0:9000");
            assert!(allow_non_loopback);
            assert_eq!(timeout_secs, 5);
        }
        _ => panic!("expected iroh forward"),
    }
    assert!(Cli::try_parse_from(["autumn", "iroh", "forward"]).is_err());
}

#[test]
fn unknown_subcommand_is_error() {
    assert!(Cli::try_parse_from(["autumn", "bogus"]).is_err());
}

#[test]
fn parse_generate_model() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "model",
        "Post",
        "title:String",
        "body:Text",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Model {
        name,
        fields,
        dry_run,
        force,
        ..
    }) = cli.command
    else {
        panic!("expected generate model");
    };
    assert_eq!(name, "Post");
    assert_eq!(fields, vec!["title:String", "body:Text"]);
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_model_with_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "model",
        "Post",
        "--dry-run",
        "--force",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Model { dry_run, force, .. }) = cli.command else {
        panic!("expected generate model");
    };
    assert!(dry_run);
    assert!(force);
}

#[test]
fn parse_generate_migration() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "migration",
        "AddTitleToPosts",
        "title:String",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Migration { name, fields, .. }) = cli.command else {
        panic!("expected generate migration");
    };
    assert_eq!(name, "AddTitleToPosts");
    assert_eq!(fields, vec!["title:String"]);
}

#[test]
fn parse_generate_task() {
    let cli =
        Cli::try_parse_from(["autumn", "generate", "task", "cleanup_users", "--dry-run"]).unwrap();
    let Commands::Generate(GenerateCommands::Task {
        name,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected generate task");
    };
    assert_eq!(name, "cleanup_users");
    assert!(dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_job_basic() {
    let cli = Cli::try_parse_from(["autumn", "generate", "job", "SendWelcomeEmail"]).unwrap();
    let Commands::Generate(GenerateCommands::Job {
        name,
        fields,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected generate job");
    };
    assert_eq!(name, "SendWelcomeEmail");
    assert!(fields.is_empty());
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_job_with_fields() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "job",
        "SendWelcomeEmail",
        "user_id:i64",
        "email:String",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Job { name, fields, .. }) = cli.command else {
        panic!("expected generate job");
    };
    assert_eq!(name, "SendWelcomeEmail");
    assert_eq!(fields, vec!["user_id:i64", "email:String"]);
}

#[test]
fn parse_generate_job_with_dry_run_and_force() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "job",
        "SendWelcomeEmail",
        "--dry-run",
        "--force",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Job { dry_run, force, .. }) = cli.command else {
        panic!("expected generate job");
    };
    assert!(dry_run);
    assert!(force);
}

#[test]
fn parse_generate_scaffold() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "scaffold",
        "Post",
        "title:String",
        "body:Text",
        "published:bool",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Scaffold { name, fields, .. }) = cli.command else {
        panic!("expected generate scaffold");
    };
    assert_eq!(name, "Post");
    assert_eq!(fields.len(), 3);
}

#[test]
fn parse_generate_scaffold_metadata_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "scaffold",
        "Bookmark",
        "url:String",
        "alive:bool",
        "--index",
        "url",
        "--validate",
        "url=url",
        "--default",
        "alive=true",
        "--query",
        "find_by_alive:alive",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Scaffold {
        index,
        validate,
        default,
        query,
        ..
    }) = cli.command
    else {
        panic!("expected generate scaffold");
    };
    assert_eq!(index, vec!["url"]);
    assert_eq!(validate, vec!["url=url"]);
    assert_eq!(default, vec!["alive=true"]);
    assert_eq!(query, vec!["find_by_alive:alive"]);
}

#[test]
fn parse_generate_scaffold_config_flag() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "scaffold",
        "Post",
        "--config",
        "autumn.generate.toml",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Scaffold { config, .. }) = cli.command else {
        panic!("expected generate scaffold");
    };
    assert_eq!(
        config,
        Some(std::path::PathBuf::from("autumn.generate.toml"))
    );
}

#[test]
fn parse_generate_without_subcommand_is_error() {
    assert!(Cli::try_parse_from(["autumn", "generate"]).is_err());
}

#[test]
fn parse_generate_auth_with_user_name() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "User"]).unwrap();
    let Commands::Generate(GenerateCommands::Auth {
        name,
        dry_run,
        force,
        ..
    }) = cli.command
    else {
        panic!("expected generate auth");
    };
    assert_eq!(name, "User");
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_auth_with_dry_run() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "User", "--dry-run"]).unwrap();
    let Commands::Generate(GenerateCommands::Auth { dry_run, force, .. }) = cli.command else {
        panic!("expected generate auth");
    };
    assert!(dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_auth_with_force() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "User", "--force"]).unwrap();
    let Commands::Generate(GenerateCommands::Auth { dry_run, force, .. }) = cli.command else {
        panic!("expected generate auth");
    };
    assert!(!dry_run);
    assert!(force);
}

#[test]
fn parse_generate_auth_snake_case_name() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "account"]).unwrap();
    let Commands::Generate(GenerateCommands::Auth { name, .. }) = cli.command else {
        panic!("expected generate auth");
    };
    assert_eq!(name, "account");
}

#[test]
fn parse_generate_auth_without_name_is_error() {
    assert!(Cli::try_parse_from(["autumn", "generate", "auth"]).is_err());
}

#[test]
fn parse_generate_model_without_name_is_error() {
    assert!(Cli::try_parse_from(["autumn", "generate", "model"]).is_err());
}

// ── autumn db tests ────────────────────────────────────────────────────

#[test]
fn parse_db_create() {
    let cli = Cli::try_parse_from(["autumn", "db", "create"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Db(DbCommands::Create { profile: None })
    ));
}

#[test]
fn parse_db_create_with_profile() {
    let cli = Cli::try_parse_from(["autumn", "db", "create", "--profile", "test"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Db(DbCommands::Create { profile: Some(p) }) if p == "test"
    ));
}

#[test]
fn parse_db_drop_defaults_force_false() {
    let cli = Cli::try_parse_from(["autumn", "db", "drop"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Db(DbCommands::Drop {
            profile: None,
            force: false
        })
    ));
}

#[test]
fn parse_db_drop_with_force() {
    let cli = Cli::try_parse_from(["autumn", "db", "drop", "--force"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Db(DbCommands::Drop { force: true, .. })
    ));
}

#[test]
fn parse_db_reset_with_profile_and_force() {
    let cli =
        Cli::try_parse_from(["autumn", "db", "reset", "--profile", "prod", "--force"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Db(DbCommands::Reset {
            profile: Some(p),
            force: true
        }) if p == "prod"
    ));
}

#[test]
fn parse_db_without_subcommand_is_error() {
    assert!(Cli::try_parse_from(["autumn", "db"]).is_err());
}

#[test]
fn db_into_command_maps_every_variant() {
    assert!(matches!(
        DbCommands::Create { profile: None }.into_command(),
        (db::DbCommand::Create, None)
    ));
    assert!(matches!(
        DbCommands::Drop {
            profile: Some("dev".to_owned()),
            force: true,
        }
        .into_command(),
        (db::DbCommand::Drop { force: true }, Some(p)) if p == "dev"
    ));
    assert!(matches!(
        DbCommands::Reset {
            profile: None,
            force: false,
        }
        .into_command(),
        (db::DbCommand::Reset { force: false }, None)
    ));
}

#[test]
fn parse_db_pull_defaults() {
    let cli = Cli::try_parse_from(["autumn", "db", "pull"]).unwrap();
    let Commands::Db(DbCommands::Pull {
        tables,
        profile,
        with_repository,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected db pull");
    };
    assert!(tables.is_empty());
    assert!(profile.is_none());
    assert!(!with_repository);
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_db_pull_with_tables_and_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "db",
        "pull",
        "posts",
        "comments",
        "--with-repository",
        "--dry-run",
        "--force",
        "--profile",
        "test",
    ])
    .unwrap();
    let Commands::Db(DbCommands::Pull {
        tables,
        profile,
        with_repository,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected db pull");
    };
    assert_eq!(tables, vec!["posts".to_owned(), "comments".to_owned()]);
    assert_eq!(profile.as_deref(), Some("test"));
    assert!(with_repository);
    assert!(dry_run);
    assert!(force);
}

#[test]
fn parse_db_backup_defaults() {
    let cli = Cli::try_parse_from(["autumn", "db", "backup"]).unwrap();
    let Commands::Db(DbCommands::Backup {
        profile,
        dir,
        format,
        keep,
        shard,
        control_only,
        upload,
    }) = cli.command
    else {
        panic!("expected db backup");
    };
    assert!(profile.is_none());
    assert!(dir.is_none());
    assert_eq!(format, "custom");
    assert!(keep.is_none());
    assert!(shard.is_none());
    assert!(!control_only);
    assert!(!upload);
}

#[test]
fn parse_db_backup_with_all_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "db",
        "backup",
        "--profile",
        "prod",
        "--dir",
        "/var/backups",
        "--format",
        "plain",
        "--keep",
        "7",
        "--shard",
        "east",
        "--upload",
    ])
    .unwrap();
    let Commands::Db(DbCommands::Backup {
        profile,
        dir,
        format,
        keep,
        shard,
        control_only,
        upload,
    }) = cli.command
    else {
        panic!("expected db backup");
    };
    assert_eq!(profile.as_deref(), Some("prod"));
    assert_eq!(dir.as_deref(), Some(std::path::Path::new("/var/backups")));
    assert_eq!(format, "plain");
    assert_eq!(keep, Some(7));
    assert_eq!(shard.as_deref(), Some("east"));
    assert!(!control_only);
    assert!(upload);
}

#[test]
fn parse_db_backup_shard_conflicts_with_control_only() {
    assert!(
        Cli::try_parse_from([
            "autumn",
            "db",
            "backup",
            "--shard",
            "east",
            "--control-only",
        ])
        .is_err()
    );
}

#[test]
fn parse_db_restore_requires_artifact() {
    assert!(Cli::try_parse_from(["autumn", "db", "restore"]).is_err());
}

#[test]
fn parse_db_restore_with_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "db",
        "restore",
        "backups/prod/20260710T040506Z",
        "--force",
        "--profile",
        "prod",
        "--shard",
        "east",
    ])
    .unwrap();
    let Commands::Db(DbCommands::Restore {
        artifact,
        profile,
        force,
        shard,
        offsite,
    }) = cli.command
    else {
        panic!("expected db restore");
    };
    assert_eq!(
        artifact,
        std::path::PathBuf::from("backups/prod/20260710T040506Z")
    );
    assert_eq!(profile.as_deref(), Some("prod"));
    assert!(force);
    assert_eq!(shard.as_deref(), Some("east"));
    assert!(!offsite);
}

#[test]
fn parse_db_grants() {
    let cli = Cli::try_parse_from(["autumn", "db", "grants"]).unwrap();
    let Commands::Db(DbCommands::Grants {
        profile,
        config,
        apply,
        json,
    }) = cli.command
    else {
        panic!("expected db grants");
    };
    assert_eq!(profile, None);
    assert_eq!(config, std::path::PathBuf::from("boundaries.toml"));
    assert!(!apply && !json);

    let cli = Cli::try_parse_from([
        "autumn",
        "db",
        "grants",
        "--apply",
        "--json",
        "--profile",
        "prod",
        "--config",
        "crm/boundaries.toml",
    ])
    .unwrap();
    let Commands::Db(DbCommands::Grants {
        profile,
        config,
        apply,
        json,
    }) = cli.command
    else {
        panic!("expected db grants");
    };
    assert_eq!(profile.as_deref(), Some("prod"));
    assert_eq!(config, std::path::PathBuf::from("crm/boundaries.toml"));
    assert!(apply && json);
}

#[test]
fn parse_db_restore_offsite_flag() {
    let cli = Cli::try_parse_from([
        "autumn",
        "db",
        "restore",
        "prod/latest",
        "--offsite",
        "--force",
    ])
    .unwrap();
    let Commands::Db(DbCommands::Restore {
        artifact,
        offsite,
        force,
        ..
    }) = cli.command
    else {
        panic!("expected db restore");
    };
    assert_eq!(artifact, std::path::PathBuf::from("prod/latest"));
    assert!(offsite);
    assert!(force);
}

#[test]
fn parse_db_offsite_list() {
    let cli =
        Cli::try_parse_from(["autumn", "db", "offsite", "list", "--profile", "prod"]).unwrap();
    let Commands::Db(DbCommands::Offsite(OffsiteCommands::List { profile })) = cli.command else {
        panic!("expected db offsite list");
    };
    assert_eq!(profile.as_deref(), Some("prod"));
}

// ── autumn db retention tests (issue #1605) ────────────────────────────

#[test]
fn parse_db_retention_defaults_to_a_read_only_report() {
    let cli = Cli::try_parse_from(["autumn", "db", "retention"]).unwrap();
    let Commands::Db(DbCommands::Retention {
        profile,
        dataset,
        dry_run,
        purge,
        json,
        ..
    }) = cli.command
    else {
        panic!("expected db retention");
    };
    assert_eq!(profile, "dev");
    assert_eq!(dataset, None);
    assert!(!dry_run);
    assert!(!purge, "the bare command must never delete anything");
    assert!(!json);
    assert_eq!(
        db_retention_mode(dry_run, purge),
        db::retention::RetentionMode::Report
    );
}

#[test]
fn parse_db_retention_with_dataset_and_purge() {
    let cli = Cli::try_parse_from([
        "autumn",
        "db",
        "retention",
        "--purge",
        "--dataset",
        "job_history",
        "--profile",
        "prod",
        "--json",
    ])
    .unwrap();
    let Commands::Db(DbCommands::Retention {
        profile,
        dataset,
        dry_run,
        purge,
        json,
        ..
    }) = cli.command
    else {
        panic!("expected db retention");
    };
    assert_eq!(profile, "prod");
    assert_eq!(dataset.as_deref(), Some("job_history"));
    assert!(!dry_run);
    assert!(purge);
    assert!(json);
    assert_eq!(
        db_retention_mode(dry_run, purge),
        db::retention::RetentionMode::Purge
    );
}

#[test]
fn parse_db_retention_dry_run_conflicts_with_purge() {
    assert!(
        Cli::try_parse_from(["autumn", "db", "retention", "--dry-run", "--purge"]).is_err(),
        "--dry-run and --purge are contradictory and must not both be accepted"
    );
}

#[test]
fn db_retention_mode_falls_back_to_report() {
    assert_eq!(
        db_retention_mode(false, false),
        db::retention::RetentionMode::Report
    );
    assert_eq!(
        db_retention_mode(true, false),
        db::retention::RetentionMode::DryRun
    );
}

// ── autumn db scrub tests (issue #1602) ────────────────────────────────

#[test]
fn parse_db_scrub_defaults() {
    let cli = Cli::try_parse_from(["autumn", "db", "scrub"]).unwrap();
    let Commands::Db(DbCommands::Scrub {
        profile,
        artifact,
        output,
        config,
        check,
        dry_run,
        force,
        allow_source_overwrite,
        sample,
        seed,
    }) = cli.command
    else {
        panic!("expected db scrub");
    };
    assert!(!allow_source_overwrite);
    assert!(profile.is_none());
    assert!(artifact.is_none());
    assert!(output.is_none());
    assert!(config.is_none());
    assert!(!check);
    assert!(!dry_run);
    assert!(!force);
    assert!(sample.is_empty(), "sampling is opt-in");
    assert_eq!(seed, 0);
}

#[test]
fn parse_db_scrub_with_artifact_output_and_force() {
    let cli = Cli::try_parse_from([
        "autumn",
        "db",
        "scrub",
        "--profile",
        "staging",
        "--artifact",
        "backups/prod/20260101T000000Z",
        "--output",
        "scrubbed",
        "--config",
        "config/scrub.toml",
        "--force",
    ])
    .unwrap();
    let Commands::Db(DbCommands::Scrub {
        profile,
        artifact,
        output,
        config,
        check,
        dry_run,
        force,
        allow_source_overwrite,
        sample: _,
        seed: _,
    }) = cli.command
    else {
        panic!("expected db scrub");
    };
    assert!(!allow_source_overwrite);
    assert_eq!(profile.as_deref(), Some("staging"));
    assert_eq!(
        artifact.as_deref(),
        Some(std::path::Path::new("backups/prod/20260101T000000Z"))
    );
    assert_eq!(output.as_deref(), Some(std::path::Path::new("scrubbed")));
    assert_eq!(
        config.as_deref(),
        Some(std::path::Path::new("config/scrub.toml"))
    );
    assert!(!check);
    assert!(!dry_run);
    assert!(force);
}

// ── autumn db scrub --sample tests (issue #1636) ───────────────────────

#[test]
fn parse_db_scrub_with_repeated_sample_roots_and_a_seed() {
    let cli = Cli::try_parse_from([
        "autumn",
        "db",
        "scrub",
        "--sample",
        "users=1%",
        "--sample",
        "orders=500",
        "--seed",
        "42",
    ])
    .unwrap();
    let Commands::Db(DbCommands::Scrub { sample, seed, .. }) = cli.command else {
        panic!("expected db scrub");
    };
    assert_eq!(sample, vec!["users=1%".to_owned(), "orders=500".to_owned()]);
    assert_eq!(seed, 42);
}

#[test]
fn parse_db_scrub_seed_requires_sample() {
    // A seed with nothing to seed is a mistyped command, not a no-op: it
    // reads as "this run is reproducible" when nothing was subsetted.
    assert!(
        Cli::try_parse_from(["autumn", "db", "scrub", "--seed", "42"]).is_err(),
        "--seed only means something alongside --sample"
    );
}

#[test]
fn parse_db_scrub_sample_works_with_check_and_dry_run() {
    // Both write nothing, and both must still be able to prove the sample
    // plan is complete — that is the CI gate for a graph gap.
    for mode in ["--check", "--dry-run"] {
        assert!(
            Cli::try_parse_from(["autumn", "db", "scrub", "--sample", "users=1%", mode]).is_ok(),
            "--sample must be inspectable with {mode}"
        );
    }
}

#[test]
fn parse_db_scrub_check_conflicts_with_dry_run() {
    assert!(
        Cli::try_parse_from(["autumn", "db", "scrub", "--check", "--dry-run"]).is_err(),
        "--check and --dry-run are two different no-write modes; asking for both is a mistake"
    );
}

// ── autumn console tests (issue #1039) ─────────────────────────────────

#[test]
fn parse_console_defaults() {
    let cli = Cli::try_parse_from(["autumn", "console"]).unwrap();
    match cli.command {
        Commands::Console {
            profile,
            package,
            force,
            scaffold_only,
            repl,
        } => {
            assert_eq!(profile, "dev");
            assert!(package.is_none());
            assert!(!force);
            assert!(!scaffold_only);
            assert!(!repl, "the REPL is opt-in");
        }
        _ => panic!("expected Console command"),
    }
}

#[test]
fn parse_console_with_repl() {
    let cli = Cli::try_parse_from(["autumn", "console", "--repl"]).unwrap();
    match cli.command {
        Commands::Console { repl, .. } => assert!(repl),
        _ => panic!("expected Console command"),
    }
}

#[test]
fn parse_console_short_alias_c() {
    let cli = Cli::try_parse_from(["autumn", "c"]).unwrap();
    assert!(matches!(cli.command, Commands::Console { .. }));
}

#[test]
fn parse_console_with_force() {
    let cli = Cli::try_parse_from(["autumn", "console", "--force"]).unwrap();
    match cli.command {
        Commands::Console { force, .. } => assert!(force),
        _ => panic!("expected Console command"),
    }
}

#[test]
fn parse_console_with_scaffold_only() {
    let cli = Cli::try_parse_from(["autumn", "console", "--scaffold-only"]).unwrap();
    match cli.command {
        Commands::Console { scaffold_only, .. } => assert!(scaffold_only),
        _ => panic!("expected Console command"),
    }
}

#[test]
fn parse_console_with_profile_and_package() {
    let cli =
        Cli::try_parse_from(["autumn", "console", "--profile", "demo", "-p", "my-app"]).unwrap();
    match cli.command {
        Commands::Console {
            profile, package, ..
        } => {
            assert_eq!(profile, "demo");
            assert_eq!(package.as_deref(), Some("my-app"));
        }
        _ => panic!("expected Console command"),
    }
}

// ── autumn seed tests ──────────────────────────────────────────────────

#[test]
fn parse_seed_defaults() {
    let cli = Cli::try_parse_from(["autumn", "seed"]).unwrap();
    match cli.command {
        Commands::Seed {
            profile,
            package,
            count,
            model,
            yes_i_mean_prod,
        } => {
            assert_eq!(profile, "dev");
            assert!(package.is_none());
            assert!(count.is_none());
            assert!(model.is_none());
            assert!(!yes_i_mean_prod);
        }
        _ => panic!("expected Seed command"),
    }
}

#[test]
fn parse_seed_with_yes_i_mean_prod() {
    let cli = Cli::try_parse_from([
        "autumn",
        "seed",
        "--count",
        "200",
        "--model",
        "Post",
        "--profile",
        "prod",
        "--yes-i-mean-prod",
    ])
    .unwrap();
    match cli.command {
        Commands::Seed {
            yes_i_mean_prod, ..
        } => assert!(yes_i_mean_prod),
        _ => panic!("expected Seed command"),
    }
}

#[test]
fn parse_seed_with_profile() {
    let cli = Cli::try_parse_from(["autumn", "seed", "--profile", "demo"]).unwrap();
    match cli.command {
        Commands::Seed { profile, .. } => {
            assert_eq!(profile, "demo");
        }
        _ => panic!("expected Seed command"),
    }
}

#[test]
fn parse_seed_with_package() {
    let cli = Cli::try_parse_from(["autumn", "seed", "-p", "my-app"]).unwrap();
    match cli.command {
        Commands::Seed { package, .. } => {
            assert_eq!(package.as_deref(), Some("my-app"));
        }
        _ => panic!("expected Seed command"),
    }
}

#[test]
fn parse_seed_with_count_and_model() {
    let cli = Cli::try_parse_from(["autumn", "seed", "--count", "200", "--model", "Post"]).unwrap();
    match cli.command {
        Commands::Seed { count, model, .. } => {
            assert_eq!(count, Some(200));
            assert_eq!(model.as_deref(), Some("Post"));
        }
        _ => panic!("expected Seed command"),
    }
}

#[test]
fn parse_seed_with_count_only() {
    // clap rejects `--count` without `--model`; `resolve_fake_request` re-checks
    // for callers that bypass clap.
    assert!(Cli::try_parse_from(["autumn", "seed", "--count", "50"]).is_err());
}

#[test]
fn parse_seed_with_model_only() {
    assert!(Cli::try_parse_from(["autumn", "seed", "--model", "Post"]).is_err());
}

#[test]
fn parse_seed_test_profile() {
    let cli = Cli::try_parse_from(["autumn", "seed", "--profile", "test"]).unwrap();
    match cli.command {
        Commands::Seed { profile, .. } => assert_eq!(profile, "test"),
        _ => panic!("expected Seed command"),
    }
}

#[test]
fn parse_seed_prod_profile() {
    let cli = Cli::try_parse_from(["autumn", "seed", "--profile", "prod"]).unwrap();
    match cli.command {
        Commands::Seed { profile, .. } => assert_eq!(profile, "prod"),
        _ => panic!("expected Seed command"),
    }
}

// ── autumn routes tests ────────────────────────────────────────────────

#[test]
fn parse_task_run_with_cli_args() {
    let cli = Cli::try_parse_from(["autumn", "task", "cleanup-user", "--user-id", "42"]).unwrap();
    match cli.command {
        Commands::Task {
            name,
            args,
            list,
            profile,
            package,
            bin,
        } => {
            assert_eq!(name.as_deref(), Some("cleanup-user"));
            assert_eq!(args, vec!["--user-id", "42"]);
            assert!(!list);
            assert_eq!(profile, "dev");
            assert!(package.is_none());
            assert!(bin.is_none());
        }
        _ => panic!("expected Task command"),
    }
}

#[test]
fn parse_task_list_with_package_and_bin() {
    let cli = Cli::try_parse_from([
        "autumn",
        "task",
        "--list",
        "--package",
        "blog",
        "--bin",
        "blog",
    ])
    .unwrap();
    match cli.command {
        Commands::Task {
            name,
            list,
            package,
            bin,
            ..
        } => {
            assert!(name.is_none());
            assert!(list);
            assert_eq!(package.as_deref(), Some("blog"));
            assert_eq!(bin.as_deref(), Some("blog"));
        }
        _ => panic!("expected Task command"),
    }
}

#[test]
fn parse_task_with_profile() {
    let cli = Cli::try_parse_from(["autumn", "task", "--profile", "prod", "cleanup-user"]).unwrap();
    match cli.command {
        Commands::Task { profile, name, .. } => {
            assert_eq!(profile, "prod");
            assert_eq!(name.as_deref(), Some("cleanup-user"));
        }
        _ => panic!("expected Task command"),
    }
}

#[test]
fn parse_routes_defaults() {
    let cli = Cli::try_parse_from(["autumn", "routes"]).unwrap();
    match cli.command {
        Commands::Routes {
            package,
            bin,
            format,
            prefix,
            filter,
            method,
            user_only,
            command,
        } => {
            assert!(package.is_none());
            assert!(bin.is_none());
            assert_eq!(format, "table");
            assert!(prefix.is_none());
            assert!(filter.is_none());
            assert!(method.is_empty());
            assert!(!user_only);
            assert!(command.is_none());
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_routes_with_package() {
    let cli = Cli::try_parse_from(["autumn", "routes", "-p", "blog"]).unwrap();
    match cli.command {
        Commands::Routes { package, .. } => {
            assert_eq!(package.as_deref(), Some("blog"));
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_routes_with_long_package() {
    let cli = Cli::try_parse_from(["autumn", "routes", "--package", "my-app"]).unwrap();
    match cli.command {
        Commands::Routes { package, .. } => {
            assert_eq!(package.as_deref(), Some("my-app"));
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn routes_with_an_unknown_format_returns_exit_1_before_it_builds() {
    let cli = Cli::try_parse_from(["autumn", "routes", "--format", "yaml"]).unwrap();
    let exit = run_command(cli.command).expect_err("unknown format");
    assert_eq!(exit.code(), 1);
    assert_eq!(
        exit.message(),
        Some("autumn routes: unknown format 'yaml'; expected 'table', 'json', or 'mermaid'")
    );
}

#[test]
fn parse_routes_format_json() {
    let cli = Cli::try_parse_from(["autumn", "routes", "--format", "json"]).unwrap();
    match cli.command {
        Commands::Routes { format, .. } => {
            assert_eq!(format, "json");
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_routes_with_filter() {
    let cli = Cli::try_parse_from(["autumn", "routes", "--filter", "/api"]).unwrap();
    match cli.command {
        Commands::Routes { filter, .. } => {
            assert_eq!(filter.as_deref(), Some("/api"));
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_routes_with_method() {
    let cli = Cli::try_parse_from(["autumn", "routes", "--method", "GET"]).unwrap();
    match cli.command {
        Commands::Routes { method, .. } => {
            assert_eq!(method, vec!["GET"]);
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_routes_with_multiple_methods() {
    let cli = Cli::try_parse_from(["autumn", "routes", "--method", "GET,POST"]).unwrap();
    match cli.command {
        Commands::Routes { method, .. } => {
            assert_eq!(method, vec!["GET", "POST"]);
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_routes_with_user_only() {
    let cli = Cli::try_parse_from(["autumn", "routes", "--user-only"]).unwrap();
    match cli.command {
        Commands::Routes { user_only, .. } => {
            assert!(user_only);
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_jobs_manifest_with_path_and_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "jobs",
        "manifest",
        "target/jobs-manifest.toml",
        "--package",
        "myapp",
        "--bin",
        "server",
    ])
    .unwrap();
    match cli.command {
        Commands::Jobs {
            action: JobsSubcommands::Manifest { path, package, bin },
        } => {
            assert_eq!(path, "target/jobs-manifest.toml");
            assert_eq!(package.as_deref(), Some("myapp"));
            assert_eq!(bin.as_deref(), Some("server"));
        }
        _ => panic!("expected Jobs manifest command"),
    }
}

#[test]
fn parse_jobs_forecast_reads_the_plan() {
    use std::time::Duration;
    let parse = |extra: &[&str]| {
        let args = ["autumn", "jobs", "forecast"];
        Cli::try_parse_from(args.iter().chain(extra))
    };
    let cli = parse(&["--workers", "8", "--within", "30m", "--run-time", "pay=2s"]).unwrap();
    let Commands::Jobs {
        action:
            JobsSubcommands::Forecast {
                workers,
                replicas,
                within,
                history,
                run_times,
            },
    } = cli.command
    else {
        panic!("expected jobs forecast");
    };
    assert_eq!((workers, replicas), (Some(8), None));
    assert_eq!(within, Duration::from_mins(30));
    assert_eq!(history, Duration::from_hours(24));
    assert_eq!(run_times, [("pay".to_owned(), Duration::from_secs(2))]);
    for bad in [
        ["--workers", "0"],
        ["--within", "8d"],
        ["--run-time", "pay"],
    ] {
        assert!(parse(&bad).is_err(), "{bad:?}");
    }
}

#[test]
fn parse_routes_with_bin() {
    let cli = Cli::try_parse_from(["autumn", "routes", "--bin", "server"]).unwrap();
    match cli.command {
        Commands::Routes { bin, .. } => {
            assert_eq!(bin.as_deref(), Some("server"));
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_routes_all_options() {
    let cli = Cli::try_parse_from([
        "autumn",
        "routes",
        "-p",
        "blog",
        "--format",
        "json",
        "--filter",
        "/api",
        "--method",
        "GET,POST",
        "--user-only",
    ])
    .unwrap();
    match cli.command {
        Commands::Routes {
            package,
            bin,
            format,
            prefix,
            filter,
            method,
            user_only,
            command,
        } => {
            assert_eq!(package.as_deref(), Some("blog"));
            assert!(bin.is_none());
            assert_eq!(format, "json");
            assert!(prefix.is_none());
            assert_eq!(filter.as_deref(), Some("/api"));
            assert_eq!(method, vec!["GET", "POST"]);
            assert!(user_only);
            assert!(command.is_none());
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_routes_positional_prefix() {
    let cli = Cli::try_parse_from(["autumn", "routes", "/api"]).unwrap();
    match cli.command {
        Commands::Routes { prefix, filter, .. } => {
            assert_eq!(prefix.as_deref(), Some("/api"));
            assert!(filter.is_none());
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_routes_positional_prefix_with_package() {
    let cli = Cli::try_parse_from(["autumn", "routes", "-p", "blog", "/api"]).unwrap();
    match cli.command {
        Commands::Routes {
            package, prefix, ..
        } => {
            assert_eq!(package.as_deref(), Some("blog"));
            assert_eq!(prefix.as_deref(), Some("/api"));
        }
        _ => panic!("expected Routes command"),
    }
}

#[test]
fn parse_routes_audit_subcommand() {
    let cli = Cli::try_parse_from([
        "autumn",
        "routes",
        "audit",
        "--manifest",
        "target/security.json",
        "--json",
        "-p",
        "blog",
    ])
    .unwrap();
    match cli.command {
        Commands::Routes {
            command: Some(RoutesSubcommands::Audit(args)),
            ..
        } => {
            assert_eq!(args.package.as_deref(), Some("blog"));
            assert_eq!(args.manifest.as_deref(), Some("target/security.json"));
            assert!(args.json);
            assert!(!args.strict);
            // No flag keeps the dev build and default features.
            assert!(args.features.is_empty());
            assert!(!args.all_features);
            assert!(!args.no_default_features);
            assert!(!args.release);
            assert!(args.profile.is_none());
        }
        _ => panic!("expected Routes audit subcommand"),
    }
}

#[test]
fn parse_routes_usage_subcommand() {
    let cli = Cli::try_parse_from([
        "autumn",
        "routes",
        "usage",
        "--log",
        "-",
        "--routes",
        "routes.json",
        "--ignore",
        "/a",
        "--ignore",
        "/b",
    ])
    .unwrap();
    let Commands::Routes {
        command: Some(RoutesSubcommands::Usage(args)),
        ..
    } = cli.command
    else {
        panic!("expected Routes usage subcommand");
    };
    assert_eq!(args.log, std::path::Path::new("-"));
    assert_eq!(
        args.routes.as_deref(),
        Some(std::path::Path::new("routes.json"))
    );
    assert_eq!(args.ignore, ["/a", "/b"]);

    // A listing is already built, so a build flag with it would do nothing.
    assert!(
        Cli::try_parse_from([
            "autumn",
            "routes",
            "usage",
            "--log",
            "-",
            "--routes",
            "r",
            "--release"
        ])
        .is_err()
    );
    assert!(Cli::try_parse_from(["autumn", "routes", "usage"]).is_err());
}

/// The gate must audit the build that ships (#2472): a route behind
/// `#[cfg(not(debug_assertions))]` or a non-default feature is not in a
/// default dev build.
#[test]
fn parse_routes_audit_forwards_the_cargo_build_selection() {
    let cli = Cli::try_parse_from([
        "autumn",
        "routes",
        "audit",
        "--release",
        "--features",
        "embed-assets",
        "--features",
        "a,b",
        "--no-default-features",
        "--all-features",
    ])
    .unwrap();
    match cli.command {
        Commands::Routes {
            command: Some(RoutesSubcommands::Audit(args)),
            ..
        } => {
            assert!(args.release);
            assert_eq!(args.features, ["embed-assets", "a,b"]);
            assert!(args.no_default_features);
            assert!(args.all_features);
        }
        _ => panic!("expected Routes audit subcommand"),
    }

    let cli = Cli::try_parse_from(["autumn", "routes", "audit", "--profile", "dist"]).unwrap();
    match cli.command {
        Commands::Routes {
            command: Some(RoutesSubcommands::Audit(args)),
            ..
        } => assert_eq!(args.profile.as_deref(), Some("dist")),
        _ => panic!("expected Routes audit subcommand"),
    }

    // Cargo rejects `--release --profile`; refuse it before building.
    assert!(
        Cli::try_parse_from(["autumn", "routes", "audit", "--release", "--profile", "ci"]).is_err()
    );
}

#[test]
fn parse_routes_posture_diff_accepts_ack_dir() {
    let cli = Cli::try_parse_from([
        "autumn",
        "routes",
        "posture",
        "diff",
        "--base",
        "b.json",
        "--head",
        "h.json",
        "--ack-dir",
        "acks",
    ])
    .unwrap();
    match cli.command {
        Commands::Routes {
            command: Some(RoutesSubcommands::Posture(PostureSubcommands::Diff { ack_dir, .. })),
            ..
        } => assert_eq!(ack_dir.as_deref(), Some("acks")),
        _ => panic!("expected Routes posture diff subcommand"),
    }
}

/// Parent `-p`/`--bin` flags placed before the `audit` subcommand land on
/// the parent `Routes` variant, not on `Audit`. The dispatch falls back to
/// them (`audit.package.or(parent.package)`), so `autumn routes -p blog
/// audit` and `autumn routes audit -p blog` resolve the same target (#1604).
#[test]
fn parse_routes_parent_package_flows_into_audit() {
    // `-p blog` BEFORE `audit`: parent carries it, audit's own is None.
    let cli = Cli::try_parse_from(["autumn", "routes", "-p", "blog", "audit"]).unwrap();
    match cli.command {
        Commands::Routes {
            package: parent_package,
            bin: parent_bin,
            command: Some(RoutesSubcommands::Audit(args)),
            ..
        } => {
            assert_eq!(parent_package.as_deref(), Some("blog"));
            assert_eq!(args.package, None);
            // The fallback the dispatch applies.
            let resolved_package = args.package.or(parent_package);
            let resolved_bin = args.bin.or(parent_bin);
            assert_eq!(resolved_package.as_deref(), Some("blog"));
            assert_eq!(resolved_bin, None);
        }
        _ => panic!("expected Routes audit subcommand"),
    }
}

/// The subcommand's own `-p`/`--bin` (placed after `audit`) still win — the
/// fallback only fills in when the audit value is `None`.
#[test]
fn parse_routes_audit_own_package_takes_precedence() {
    let cli =
        Cli::try_parse_from(["autumn", "routes", "-p", "blog", "audit", "-p", "shop"]).unwrap();
    match cli.command {
        Commands::Routes {
            package: parent_package,
            command: Some(RoutesSubcommands::Audit(args)),
            ..
        } => {
            assert_eq!(parent_package.as_deref(), Some("blog"));
            assert_eq!(args.package.as_deref(), Some("shop"));
            let resolved = args.package.or(parent_package);
            assert_eq!(resolved.as_deref(), Some("shop"));
        }
        _ => panic!("expected Routes audit subcommand"),
    }
}

#[test]
fn parse_routes_without_subcommand_lists() {
    let cli = Cli::try_parse_from(["autumn", "routes"]).unwrap();
    match cli.command {
        Commands::Routes { command, .. } => assert!(command.is_none()),
        _ => panic!("expected Routes command"),
    }
}

// ── autumn openapi export tests (#802) ─────────────────────────────────

#[test]
fn parse_openapi_export_defaults_to_stdout() {
    let cli = Cli::try_parse_from(["autumn", "openapi", "export"]).unwrap();
    match cli.command {
        Commands::Openapi(OpenApiSubcommands::Export(args)) => {
            assert!(args.out.is_none(), "no --out means stdout");
            assert!(args.check.is_none());
            assert!(!args.strict);
            assert!(args.package.is_none());
            assert!(args.features.is_empty());
        }
        _ => panic!("expected Openapi export subcommand"),
    }
}

#[test]
fn parse_contracts_export_defaults_to_the_workspace_and_stdout() {
    let cli = Cli::try_parse_from(["autumn", "contracts", "export"]).expect("parses");
    match cli.command {
        Commands::Contracts(ContractsSubcommands::Export {
            out,
            from,
            proto,
            pass,
        }) => {
            assert!(out.is_none());
            assert!(from.is_none(), "the default runs the pass");
            assert!(pass.package.is_empty());
            assert!(
                proto.into_proto().is_none(),
                "the default writes the bundle"
            );
        }
        _ => panic!("expected contracts export"),
    }
}

#[test]
fn parse_contracts_export_proto_with_its_options() {
    let cli = Cli::try_parse_from([
        "autumn",
        "contracts",
        "export",
        "--proto",
        "--out",
        "contracts/proto",
        "--check",
        "--http-annotations",
        "--well-known-types",
    ])
    .expect("parses");
    let Commands::Contracts(ContractsSubcommands::Export { proto, .. }) = cli.command else {
        panic!("expected contracts export");
    };
    let proto = proto.into_proto().expect("proto");
    assert_eq!(proto.lock, None, "the default is beside `--out`");
    assert_eq!(
        contracts::default_lock(std::path::Path::new("contracts/proto")),
        PathBuf::from("contracts/proto.lock")
    );
    assert!(proto.check);
    assert!(proto.options.http_annotations && proto.options.well_known_types);
}

#[test]
fn parse_contracts_export_avro_with_its_options() {
    let cli = Cli::try_parse_from([
        "autumn",
        "contracts",
        "export",
        "--avro",
        "--out",
        "contracts/avro",
        "--endpoints",
        "--check",
    ])
    .expect("parses");
    let Commands::Contracts(ContractsSubcommands::Export { proto, out, .. }) = cli.command else {
        panic!("expected contracts export");
    };
    assert_eq!(out, Some(PathBuf::from("contracts/avro")));
    let avro = proto.to_avro().expect("avro");
    assert!(avro.check && avro.options.endpoints);
    assert!(proto.into_proto().is_none(), "avro is not proto");
}

#[test]
fn parse_contracts_export_avro_needs_out_and_refuses_proto_options() {
    for args in [
        &["--avro"][..],
        &["--avro", "--proto", "--out", "x"],
        &["--endpoints", "--out", "x"],
        &["--avro", "--lock", "x.lock", "--out", "x"],
        &["--avro", "--http-annotations", "--out", "x"],
        &["--check", "--out", "x"],
    ] {
        let mut argv = vec!["autumn", "contracts", "export"];
        argv.extend(args);
        assert!(Cli::try_parse_from(&argv).is_err(), "{args:?}");
    }
}

#[test]
fn parse_contracts_export_proto_needs_out_and_its_options_need_proto() {
    assert!(Cli::try_parse_from(["autumn", "contracts", "export", "--proto"]).is_err());
    for flag in ["--check", "--http-annotations", "--well-known-types"] {
        assert!(
            Cli::try_parse_from(["autumn", "contracts", "export", flag]).is_err(),
            "{flag} without --proto"
        );
    }
    assert!(Cli::try_parse_from(["autumn", "contracts", "export", "--lock", "x.lock"]).is_err());
}

#[test]
fn parse_contracts_check_with_order_and_packages() {
    let cli = Cli::try_parse_from([
        "autumn",
        "contracts",
        "check",
        "--against",
        "deployed.json",
        "--order",
        "caller-first",
        "-p",
        "mesh-catalog",
        "-p",
        "mesh-storefront",
    ])
    .expect("parses");
    match cli.command {
        Commands::Contracts(ContractsSubcommands::Check {
            against,
            current,
            order,
            allow_http,
            pass,
        }) => {
            assert!(!allow_http, "https only by default");
            assert_eq!(against, "deployed.json");
            assert!(current.is_none());
            assert_eq!(order, contracts::compat::Order::CallerFirst);
            assert_eq!(pass.package, ["mesh-catalog", "mesh-storefront"]);
        }
        _ => panic!("expected contracts check"),
    }
}

#[test]
fn parse_contracts_check_needs_against() {
    assert!(Cli::try_parse_from(["autumn", "contracts", "check"]).is_err());
}

#[test]
fn parse_openapi_export_out_and_strict() {
    let cli = Cli::try_parse_from([
        "autumn",
        "openapi",
        "export",
        "--out",
        "openapi.json",
        "--strict",
        "-p",
        "bookmarks",
    ])
    .unwrap();
    match cli.command {
        Commands::Openapi(OpenApiSubcommands::Export(args)) => {
            assert_eq!(args.out.as_deref(), Some(Path::new("openapi.json")));
            assert!(args.strict);
            assert!(!args.release, "debug is the default profile");
            assert_eq!(args.package.as_deref(), Some("bookmarks"));
        }
        _ => panic!("expected Openapi export subcommand"),
    }
}

#[test]
fn parse_openapi_export_check_and_features() {
    let cli = Cli::try_parse_from([
        "autumn",
        "openapi",
        "export",
        "--check",
        "contract/openapi.json",
        "--features",
        "openapi,mcp",
        "--no-default-features",
    ])
    .unwrap();
    match cli.command {
        Commands::Openapi(OpenApiSubcommands::Export(args)) => {
            assert_eq!(
                args.check.as_deref(),
                Some(Path::new("contract/openapi.json"))
            );
            assert_eq!(args.features, vec!["openapi,mcp".to_owned()]);
            assert!(args.no_default_features);
            assert!(!args.all_features);
        }
        _ => panic!("expected Openapi export subcommand"),
    }
}

// ── autumn cache audit tests (#1716) ───────────────────────────────────

#[test]
fn parse_cache_audit_defaults() {
    let cli = Cli::try_parse_from(["autumn", "cache", "audit"]).unwrap();
    match cli.command {
        Commands::Cache(CacheSubcommands::Audit(args)) => {
            assert!(args.package.is_none());
            assert!(args.bin.is_none());
            assert!(args.manifest.is_none());
            assert!(!args.json);
            // The default gate never fails on what it merely could not
            // read; `--strict` is opt-in.
            assert!(!args.strict);
            assert!(args.features.is_empty());
            assert!(!args.all_features);
            assert!(!args.no_default_features);
            // Without a flag the audit uses the debug build.
            assert!(!args.release);
            assert!(args.profile.is_none());
        }
        _ => panic!("expected Cache audit subcommand"),
    }
}

/// The audited build has to be the profile that ships (issue #2363): a
/// read behind `#[cfg(not(debug_assertions))]` exists only in release.
#[test]
fn parse_cache_audit_forwards_the_cargo_profile_selection() {
    let cli = Cli::try_parse_from(["autumn", "cache", "audit", "--release"]).unwrap();
    match cli.command {
        Commands::Cache(CacheSubcommands::Audit(args)) => {
            assert!(args.release);
            assert!(args.profile.is_none());
        }
        _ => panic!("expected Cache audit subcommand"),
    }

    let cli = Cli::try_parse_from(["autumn", "cache", "audit", "--profile", "ci"]).unwrap();
    match cli.command {
        Commands::Cache(CacheSubcommands::Audit(args)) => {
            assert!(!args.release);
            assert_eq!(args.profile.as_deref(), Some("ci"));
        }
        _ => panic!("expected Cache audit subcommand"),
    }

    // Cargo rejects `--release --profile`; refuse it before building.
    assert!(
        Cli::try_parse_from(["autumn", "cache", "audit", "--release", "--profile", "ci"]).is_err()
    );
}

/// The manifest describes the binary that produced it, so the audited
/// build has to be the one that ships. A read or a repository behind a
/// non-default feature is not compiled into a default build at all — it
/// cannot appear in the manifest, and the gate exits green on a
/// configuration it never looked at.
#[test]
fn parse_cache_audit_forwards_the_cargo_feature_selection() {
    let cli = Cli::try_parse_from([
        "autumn",
        "cache",
        "audit",
        "--no-default-features",
        "--features",
        "db,cache-moka",
        "--features",
        "redis",
    ])
    .unwrap();
    match cli.command {
        Commands::Cache(CacheSubcommands::Audit(args)) => {
            assert_eq!(args.features, vec!["db,cache-moka", "redis"]);
            assert!(args.no_default_features);
            assert!(!args.all_features);
        }
        _ => panic!("expected Cache audit subcommand"),
    }

    let all = Cli::try_parse_from(["autumn", "cache", "audit", "--all-features"]).unwrap();
    match all.command {
        Commands::Cache(CacheSubcommands::Audit(args)) => assert!(args.all_features),
        _ => panic!("expected Cache audit subcommand"),
    }
}

#[test]
fn parse_cache_audit_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "cache",
        "audit",
        "-p",
        "blog",
        "--bin",
        "server",
        "--manifest",
        "target/cache-coherence.json",
        "--json",
        "--strict",
    ])
    .unwrap();
    match cli.command {
        Commands::Cache(CacheSubcommands::Audit(args)) => {
            assert_eq!(args.package.as_deref(), Some("blog"));
            assert_eq!(args.bin.as_deref(), Some("server"));
            assert_eq!(
                args.manifest.as_deref(),
                Some("target/cache-coherence.json")
            );
            assert!(args.json);
            assert!(args.strict);
        }
        _ => panic!("expected Cache audit subcommand"),
    }
}

#[test]
fn cache_requires_a_subcommand() {
    assert!(Cli::try_parse_from(["autumn", "cache"]).is_err());
}

/// A variant inserted between a doc comment and the variant it documents
/// silently steals that help text and leaves the other with none — which is
/// exactly what happened to `routes` when `cache` was added.
///
/// Runs on its own 16 MiB thread for the reason documented on
/// [`UpgradeArgs`]: building the whole `Command` tree walks
/// `Commands::augment_subcommands`, whose stack frame is already close to
/// libtest's 2 MiB per-test stack. This is the only test that materializes
/// it, so it brings its own headroom rather than making the suite depend on
/// `RUST_MIN_STACK`.
#[test]
fn every_command_has_its_own_help_text() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            use clap::CommandFactory as _;
            let cmd = Cli::command();
            for name in ["cache", "routes"] {
                let sub = cmd
                    .get_subcommands()
                    .find(|s| s.get_name() == name)
                    .unwrap_or_else(|| panic!("`{name}` subcommand must exist"));
                let about = sub
                    .get_about()
                    .unwrap_or_else(|| panic!("`{name}` must have help text"))
                    .to_string();
                assert!(!about.trim().is_empty(), "`{name}` has empty help text");
                assert!(
                    !about.contains("mounted route") || name == "routes",
                    "`{name}` is showing another command's help: {about}"
                );
            }
            // And clap itself is satisfied with the whole definition.
            cmd.debug_assert();
        })
        .expect("spawn help-text check thread")
        .join()
        .expect("help-text check panicked");
}

// ── autumn doctor tests ────────────────────────────────────────────────

#[test]
fn parse_doctor_defaults() {
    let cli = Cli::try_parse_from(["autumn", "doctor"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Doctor {
            json: false,
            strict: false,
            online: false
        }
    ));
}

#[test]
fn parse_doctor_json_flag() {
    let cli = Cli::try_parse_from(["autumn", "doctor", "--json"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Doctor {
            json: true,
            strict: false,
            online: false
        }
    ));
}

#[test]
fn parse_doctor_strict_flag() {
    let cli = Cli::try_parse_from(["autumn", "doctor", "--strict"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Doctor {
            json: false,
            strict: true,
            online: false
        }
    ));
}

#[test]
fn parse_doctor_json_and_strict() {
    let cli = Cli::try_parse_from(["autumn", "doctor", "--json", "--strict"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Doctor {
            json: true,
            strict: true,
            online: false
        }
    ));
}

#[test]
fn parse_doctor_online_flag_and_preflight_alias() {
    for flag in ["--online", "--preflight"] {
        let cli = Cli::try_parse_from(["autumn", "doctor", flag]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Doctor {
                json: false,
                strict: false,
                online: true
            }
        ));
    }
}

// ── autumn i18n tests ──────────────────────────────────────────────────

#[test]
fn parse_i18n_check_defaults() {
    let cli = Cli::try_parse_from(["autumn", "i18n", "check"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::I18n {
            action: I18nSubcommands::Check {
                ref format,
                strict: false,
            }
        } if format == "text"
    ));
}

#[test]
fn parse_i18n_check_json_and_strict() {
    let cli =
        Cli::try_parse_from(["autumn", "i18n", "check", "--format", "json", "--strict"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::I18n {
            action: I18nSubcommands::Check {
                ref format,
                strict: true,
            }
        } if format == "json"
    ));
}

// ── autumn a11y tests ──────────────────────────────────────────────────

#[test]
fn parse_a11y_verify_defaults() {
    let cli = Cli::try_parse_from(["autumn", "a11y", "verify"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::A11y {
            action: A11ySubcommands::Verify {
                ref path,
                ref format,
                strict: false,
                ref features,
                all_features: false,
                no_default_features: false,
            }
        } if path == "." && format == "text" && features.is_empty()
    ));
}

#[test]
fn parse_a11y_verify_path_json_and_strict() {
    let cli = Cli::try_parse_from([
        "autumn",
        "a11y",
        "verify",
        "./crates/web",
        "--format",
        "json",
        "--strict",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Commands::A11y {
            action: A11ySubcommands::Verify {
                ref path,
                ref format,
                strict: true,
                ref features,
                all_features: false,
                no_default_features: false,
            }
        } if path == "./crates/web" && format == "json" && features.is_empty()
    ));
}

#[test]
fn parse_a11y_verify_features() {
    let cli = Cli::try_parse_from([
        "autumn",
        "a11y",
        "verify",
        "--features",
        "admin,db",
        "--features",
        "billing",
        "--all-features",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Commands::A11y {
            action: A11ySubcommands::Verify {
                ref features,
                all_features: true,
                no_default_features: false,
                ..
            }
        } if features == &["admin,db".to_owned(), "billing".to_owned()]
    ));
    let cli = Cli::try_parse_from(["autumn", "a11y", "verify", "--no-default-features"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::A11y {
            action: A11ySubcommands::Verify {
                no_default_features: true,
                ..
            }
        }
    ));
}

// ── autumn release tests ───────────────────────────────────────────────

#[test]
fn parse_release_init_defaults() {
    let cli = Cli::try_parse_from(["autumn", "release", "init"]).unwrap();
    let Commands::Release(ReleaseCommands::Init { force, target, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert!(!force);
    assert!(target.is_none());
}

#[test]
fn parse_release_init_with_force() {
    let cli = Cli::try_parse_from(["autumn", "release", "init", "--force"]).unwrap();
    let Commands::Release(ReleaseCommands::Init { force, target, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert!(force);
    assert!(target.is_none());
}

#[test]
fn parse_release_init_with_fly_target() {
    let cli = Cli::try_parse_from(["autumn", "release", "init", "--target", "fly"]).unwrap();
    let Commands::Release(ReleaseCommands::Init { force, target, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert!(!force);
    assert_eq!(target.as_deref(), Some("fly"));
}

#[test]
fn parse_release_init_with_docker_compose_target() {
    let cli =
        Cli::try_parse_from(["autumn", "release", "init", "--target", "docker-compose"]).unwrap();
    let Commands::Release(ReleaseCommands::Init { target, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert_eq!(target.as_deref(), Some("docker-compose"));
}

#[test]
fn parse_release_init_with_azure_container_apps_target() {
    let cli = Cli::try_parse_from([
        "autumn",
        "release",
        "init",
        "--target",
        "azure-container-apps",
    ])
    .unwrap();
    let Commands::Release(ReleaseCommands::Init { target, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert_eq!(target.as_deref(), Some("azure-container-apps"));
}

#[test]
fn parse_release_init_with_aws_app_runner_target() {
    let cli =
        Cli::try_parse_from(["autumn", "release", "init", "--target", "aws-app-runner"]).unwrap();
    let Commands::Release(ReleaseCommands::Init { target, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert_eq!(target.as_deref(), Some("aws-app-runner"));
}

#[test]
fn parse_release_init_with_aws_ecs_target() {
    let cli = Cli::try_parse_from(["autumn", "release", "init", "--target", "aws-ecs"]).unwrap();
    let Commands::Release(ReleaseCommands::Init { target, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert_eq!(target.as_deref(), Some("aws-ecs"));
}

#[test]
fn parse_release_init_with_gcp_cloud_run_target() {
    let cli =
        Cli::try_parse_from(["autumn", "release", "init", "--target", "gcp-cloud-run"]).unwrap();
    let Commands::Release(ReleaseCommands::Init { target, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert_eq!(target.as_deref(), Some("gcp-cloud-run"));
}

#[test]
fn parse_release_init_force_and_target() {
    let cli =
        Cli::try_parse_from(["autumn", "release", "init", "--force", "--target", "fly"]).unwrap();
    let Commands::Release(ReleaseCommands::Init { force, target, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert!(force);
    assert_eq!(target.as_deref(), Some("fly"));
}

#[test]
fn parse_release_init_split_workers_defaults_false() {
    let cli = Cli::try_parse_from(["autumn", "release", "init"]).unwrap();
    let Commands::Release(ReleaseCommands::Init { split_workers, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert!(!split_workers, "split_workers must default to false");
}

#[test]
fn parse_release_init_with_roles() {
    let cli = Cli::try_parse_from([
        "autumn",
        "release",
        "init",
        "--target",
        "kubernetes",
        "--roles",
        "web,worker",
        "--roles",
        "critical",
    ])
    .unwrap();
    let Commands::Release(ReleaseCommands::Init { roles, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert_eq!(roles, ["web", "worker", "critical"]);
}

#[test]
fn parse_release_init_roles_default_empty() {
    let cli = Cli::try_parse_from(["autumn", "release", "init"]).unwrap();
    let Commands::Release(ReleaseCommands::Init { roles, .. }) = cli.command else {
        panic!("expected release init");
    };
    assert!(roles.is_empty());
}

#[test]
fn parse_release_init_with_split_workers() {
    let cli = Cli::try_parse_from([
        "autumn",
        "release",
        "init",
        "--target",
        "docker-compose",
        "--split-workers",
    ])
    .unwrap();
    let Commands::Release(ReleaseCommands::Init {
        target,
        split_workers,
        ..
    }) = cli.command
    else {
        panic!("expected release init");
    };
    assert_eq!(target.as_deref(), Some("docker-compose"));
    assert!(split_workers, "--split-workers must set the flag");
}

#[test]
fn parse_release_without_subcommand_is_error() {
    assert!(Cli::try_parse_from(["autumn", "release"]).is_err());
}

// ── autumn new --with-seed tests ───────────────────────────────────────

#[test]
fn parse_new_without_with_seed_defaults_false() {
    let cli = Cli::try_parse_from(["autumn", "new", "my-app"]).unwrap();
    match cli.command {
        Commands::New {
            name, with_seed, ..
        } => {
            assert_eq!(name.as_deref(), Some("my-app"));
            assert!(!with_seed);
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_with_with_seed_flag() {
    let cli = Cli::try_parse_from(["autumn", "new", "my-app", "--with-seed"]).unwrap();
    match cli.command {
        Commands::New {
            name, with_seed, ..
        } => {
            assert_eq!(name.as_deref(), Some("my-app"));
            assert!(with_seed);
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_with_i18n_and_seed_flags() {
    let cli =
        Cli::try_parse_from(["autumn", "new", "my-app", "--with-i18n", "--with-seed"]).unwrap();
    match cli.command {
        Commands::New {
            name,
            with_i18n,
            with_seed,
            ..
        } => {
            assert_eq!(name.as_deref(), Some("my-app"));
            assert!(with_i18n);
            assert!(with_seed);
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_daemon_flag() {
    let cli = Cli::try_parse_from(["autumn", "new", "svc", "--daemon"]).unwrap();
    match cli.command {
        Commands::New {
            daemon, bundled_pg, ..
        } => {
            assert!(daemon);
            assert!(!bundled_pg);
        }
        _ => panic!("expected New command"),
    }
}

#[test]
fn parse_new_bundled_pg_flag() {
    let cli = Cli::try_parse_from(["autumn", "new", "svc", "--bundled-pg"]).unwrap();
    match cli.command {
        Commands::New { bundled_pg, .. } => assert!(bundled_pg),
        _ => panic!("expected New command"),
    }
}

// ── autumn token tests ─────────────────────────────────────────────────

#[test]
fn parse_token_issue() {
    let cli = Cli::try_parse_from([
        "autumn",
        "token",
        "issue",
        "user:42",
        "--name",
        "ci",
        "--scope",
        "posts:read",
        "--scope",
        "posts:write",
    ])
    .unwrap();
    let Commands::Token(TokenCommands::Issue {
        principal_id,
        name,
        scope,
        expires_at,
    }) = cli.command
    else {
        panic!("expected token issue");
    };
    assert_eq!(principal_id, "user:42");
    assert_eq!(name, "ci");
    assert_eq!(scope, vec!["posts:read", "posts:write"]);
    assert!(expires_at.is_none());
}

#[test]
fn parse_token_list() {
    let cli = Cli::try_parse_from(["autumn", "token", "list", "service:ci"]).unwrap();
    let Commands::Token(TokenCommands::List { principal_id }) = cli.command else {
        panic!("expected token list");
    };
    assert_eq!(principal_id, "service:ci");
}

#[test]
fn parse_token_rotate() {
    let cli = Cli::try_parse_from(["autumn", "token", "rotate", "abc123"]).unwrap();
    let Commands::Token(TokenCommands::Rotate { raw_token }) = cli.command else {
        panic!("expected token rotate");
    };
    assert_eq!(raw_token, "abc123");
}

#[test]
fn parse_token_revoke() {
    let cli = Cli::try_parse_from(["autumn", "token", "revoke", "abc123deadbeef"]).unwrap();
    let Commands::Token(TokenCommands::Revoke { raw_token }) = cli.command else {
        panic!("expected token revoke");
    };
    assert_eq!(raw_token, "abc123deadbeef");
}

#[test]
fn parse_token_without_subcommand_is_error() {
    assert!(Cli::try_parse_from(["autumn", "token"]).is_err());
}

#[test]
fn parse_token_issue_without_principal_is_error() {
    assert!(Cli::try_parse_from(["autumn", "token", "issue"]).is_err());
}

#[test]
fn parse_token_revoke_without_token_is_error() {
    assert!(Cli::try_parse_from(["autumn", "token", "revoke"]).is_err());
}

// ── autumn plugin (sandboxed) tests ────────────────────────────────────

#[test]
fn parse_plugin_package_requires_all_three_paths() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin",
        "package",
        "--manifest",
        "plugin.toml",
        "--module",
        "plugin.wasm",
        "--out",
        "hello.autumn-plugin",
    ])
    .expect("parses");
    match cli.command {
        Commands::Plugin {
            action:
                PluginSubcommands::Package {
                    manifest,
                    module,
                    out,
                },
        } => {
            assert_eq!(manifest, "plugin.toml");
            assert_eq!(module, "plugin.wasm");
            assert_eq!(out, "hello.autumn-plugin");
        }
        _ => panic!("expected plugin package"),
    }
    assert!(
        Cli::try_parse_from(["autumn", "plugin", "package", "--manifest", "plugin.toml"]).is_err()
    );
}

#[test]
fn parse_plugin_inspect_defaults_to_text() {
    let cli = Cli::try_parse_from(["autumn", "plugin", "inspect", "hello.autumn-plugin"])
        .expect("parses");
    match cli.command {
        Commands::Plugin {
            action:
                PluginSubcommands::Inspect {
                    artifact,
                    format,
                    against,
                },
        } => {
            assert_eq!(artifact, "hello.autumn-plugin");
            assert_eq!(format, "text");
            // Without `--against` the upgrade gate must not fire (#1632).
            assert_eq!(against, None);
        }
        _ => panic!("expected plugin inspect"),
    }
}

#[test]
fn parse_plugin_inspect_accepts_an_upgrade_baseline() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin",
        "inspect",
        "shop-0.2.autumn-plugin",
        "--against",
        "shop-0.1.autumn-plugin",
    ])
    .expect("parses");
    match cli.command {
        Commands::Plugin {
            action: PluginSubcommands::Inspect { against, .. },
        } => {
            assert_eq!(against.as_deref(), Some("shop-0.1.autumn-plugin"));
        }
        _ => panic!("expected plugin inspect"),
    }
}

#[test]
fn parse_plugin_inspect_accepts_json() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin",
        "inspect",
        "hello.autumn-plugin",
        "--format",
        "json",
    ])
    .expect("parses");
    match cli.command {
        Commands::Plugin {
            action: PluginSubcommands::Inspect { format, .. },
        } => {
            assert_eq!(format, "json");
        }
        _ => panic!("expected plugin inspect"),
    }
}

// ── autumn plugin index (issue #1625) ──────────────────────────────────

#[test]
fn parse_plugin_index_check() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin",
        "index",
        "check",
        "--index",
        "i.toml",
        "--against",
        "0.8.0",
        "--format",
        "json",
    ])
    .unwrap();
    match cli.command {
        Commands::Plugin {
            action:
                PluginSubcommands::Index {
                    action:
                        IndexSubcommands::Check {
                            index,
                            against,
                            format,
                        },
                },
        } => {
            assert_eq!(index.as_deref(), Some("i.toml"));
            assert_eq!(against.as_deref(), Some("0.8.0"));
            assert_eq!(format, "json");
        }
        _ => panic!("expected plugin index check"),
    }
}

#[test]
fn parse_plugin_index_record_takes_repeated_reports() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin",
        "index",
        "record",
        "--index",
        "i.toml",
        "--report",
        "a.json",
        "--report",
        "b.json",
        "--exempt",
        "autumn-storage-s3",
        "--date",
        "2026-10-01",
    ])
    .unwrap();
    match cli.command {
        Commands::Plugin {
            action:
                PluginSubcommands::Index {
                    action:
                        IndexSubcommands::Record {
                            index,
                            reports,
                            exempt,
                            against,
                            date,
                            ..
                        },
                },
        } => {
            assert_eq!(index, "i.toml");
            assert_eq!(reports, ["a.json", "b.json"]);
            assert_eq!(exempt, ["autumn-storage-s3"]);
            assert_eq!(against, None);
            assert_eq!(date.as_deref(), Some("2026-10-01"));
        }
        _ => panic!("expected plugin index record"),
    }
}

/// The documented `--report <dir>/*.json` expands to several values.
#[test]
fn parse_plugin_index_record_takes_a_glob_of_reports() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin",
        "index",
        "record",
        "--index",
        "i.toml",
        "--report",
        "a.json",
        "b.json",
        "--exempt",
        "autumn-storage-s3",
    ])
    .unwrap();
    match cli.command {
        Commands::Plugin {
            action:
                PluginSubcommands::Index {
                    action:
                        IndexSubcommands::Record {
                            reports, exempt, ..
                        },
                },
        } => {
            assert_eq!(reports, ["a.json", "b.json"]);
            assert_eq!(exempt, ["autumn-storage-s3"]);
        }
        _ => panic!("expected plugin index record"),
    }
}

// ── autumn plugin (list/add) tests ─────────────────────────────────────

#[test]
fn parse_plugin_list_defaults() {
    let cli = Cli::try_parse_from(["autumn", "plugin", "list"]).unwrap();
    match cli.command {
        Commands::Plugin {
            action: PluginSubcommands::List { json, offline },
        } => {
            assert!(!json);
            assert!(!offline);
        }
        _ => panic!("expected plugin list"),
    }
}

#[test]
fn parse_plugin_list_json_and_offline() {
    let cli = Cli::try_parse_from(["autumn", "plugin", "list", "--json", "--offline"]).unwrap();
    match cli.command {
        Commands::Plugin {
            action: PluginSubcommands::List { json, offline },
        } => {
            assert!(json);
            assert!(offline);
        }
        _ => panic!("expected plugin list"),
    }
}

#[test]
fn parse_plugin_add_requires_a_name() {
    assert!(Cli::try_parse_from(["autumn", "plugin", "add"]).is_err());
}

#[test]
fn parse_plugin_add_with_dry_run() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin",
        "add",
        "autumn-admin-plugin",
        "--dry-run",
    ])
    .unwrap();
    match cli.command {
        Commands::Plugin {
            action: PluginSubcommands::Add { name, dry_run, .. },
        } => {
            assert_eq!(name, "autumn-admin-plugin");
            assert!(dry_run);
        }
        _ => panic!("expected plugin add"),
    }
}

/// `autumn plugin-check` predates `autumn plugin` and must keep working
/// as its own top-level command.
#[test]
fn plugin_and_plugin_check_are_distinct_commands() {
    let check =
        Cli::try_parse_from(["autumn", "plugin-check", "--plugin-name", "myplugin"]).unwrap();
    assert!(matches!(check.command, Commands::PluginCheck { .. }));
}

// ── autumn plugin-check tests ──────────────────────────────────────────

#[test]
fn parse_plugin_check_required_plugin_name() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "--plugin-name",
        "autumn-admin-plugin",
    ])
    .unwrap();
    match cli.command {
        Commands::PluginCheck { plugin_name, .. } => {
            assert_eq!(plugin_name, "autumn-admin-plugin");
        }
        _ => panic!("expected PluginCheck"),
    }
}

#[test]
fn parse_plugin_check_missing_plugin_name_is_error() {
    assert!(Cli::try_parse_from(["autumn", "plugin-check"]).is_err());
}

#[test]
fn parse_plugin_check_with_prefix() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "--plugin-name",
        "autumn-admin-plugin",
        "--prefix",
        "/admin",
    ])
    .unwrap();
    match cli.command {
        Commands::PluginCheck { prefix, .. } => {
            assert_eq!(prefix.as_deref(), Some("/admin"));
        }
        _ => panic!("expected PluginCheck"),
    }
}

/// `--intentional-root` is repeatable and defaults to empty
/// (issue #2828: CLI parity with the library's
/// `ConformanceConfig::intentional_root_route`).
#[test]
fn parse_plugin_check_with_intentional_root() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "--plugin-name",
        "autumn-admin-plugin",
        "--prefix",
        "/admin",
        "--intentional-root",
        "/webhook",
        "--intentional-root",
        "/healthz",
    ])
    .unwrap();
    match cli.command {
        Commands::PluginCheck {
            intentional_root, ..
        } => {
            assert_eq!(intentional_root, vec!["/webhook", "/healthz"]);
        }
        _ => panic!("expected PluginCheck"),
    }

    let default =
        Cli::try_parse_from(["autumn", "plugin-check", "--plugin-name", "myplugin"]).unwrap();
    match default.command {
        Commands::PluginCheck {
            intentional_root, ..
        } => assert!(
            intentional_root.is_empty(),
            "no --intentional-root means nothing is exempt"
        ),
        _ => panic!("expected PluginCheck"),
    }
}

#[test]
fn parse_plugin_check_with_package() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "-p",
        "my-app",
        "--plugin-name",
        "myplugin",
    ])
    .unwrap();
    match cli.command {
        Commands::PluginCheck { package, .. } => {
            assert_eq!(package.as_deref(), Some("my-app"));
        }
        _ => panic!("expected PluginCheck"),
    }
}

#[test]
fn parse_plugin_check_with_json_format() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "--plugin-name",
        "myplugin",
        "--format",
        "json",
    ])
    .unwrap();
    match cli.command {
        Commands::PluginCheck { format, .. } => {
            assert_eq!(format, "json");
        }
        _ => panic!("expected PluginCheck"),
    }
}

/// `--deny-experimental` turns the `experimental-surface` report into a
/// gate (issue #1601). It has to be opt-in, so the default is asserted too.
#[test]
fn parse_plugin_check_deny_experimental_flag() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "--plugin-name",
        "myplugin",
        "--deny-experimental",
    ])
    .unwrap();
    match cli.command {
        Commands::PluginCheck {
            deny_experimental, ..
        } => assert!(deny_experimental),
        _ => panic!("expected PluginCheck"),
    }

    let default =
        Cli::try_parse_from(["autumn", "plugin-check", "--plugin-name", "myplugin"]).unwrap();
    match default.command {
        Commands::PluginCheck {
            deny_experimental, ..
        } => assert!(
            !deny_experimental,
            "experimental use is reported, not gated"
        ),
        _ => panic!("expected PluginCheck"),
    }
}

#[test]
fn parse_plugin_check_default_format_is_text() {
    let cli = Cli::try_parse_from(["autumn", "plugin-check", "--plugin-name", "myplugin"]).unwrap();
    match cli.command {
        Commands::PluginCheck { format, .. } => {
            assert_eq!(format, "text");
        }
        _ => panic!("expected PluginCheck"),
    }
}

#[test]
fn parse_plugin_check_with_sensitive_route() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "--plugin-name",
        "myplugin",
        "--sensitive-route",
        "/admin:Role admin required",
    ])
    .unwrap();
    match cli.command {
        Commands::PluginCheck {
            sensitive_route, ..
        } => {
            assert_eq!(sensitive_route, vec!["/admin:Role admin required"]);
        }
        _ => panic!("expected PluginCheck"),
    }
}

#[test]
fn parse_plugin_check_multiple_sensitive_routes() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "--plugin-name",
        "myplugin",
        "--sensitive-route",
        "/admin:Role admin required",
        "--sensitive-route",
        "/debug:Internal use only",
    ])
    .unwrap();
    match cli.command {
        Commands::PluginCheck {
            sensitive_route, ..
        } => {
            assert_eq!(sensitive_route.len(), 2);
        }
        _ => panic!("expected PluginCheck"),
    }
}

#[test]
fn parse_plugin_check_with_bin() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "--plugin-name",
        "myplugin",
        "--bin",
        "server",
    ])
    .unwrap();
    match cli.command {
        Commands::PluginCheck { bin, .. } => {
            assert_eq!(bin.as_deref(), Some("server"));
        }
        _ => panic!("expected PluginCheck"),
    }
}

#[test]
fn parse_plugin_check_all_options() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "-p",
        "my-app",
        "--bin",
        "server",
        "--plugin-name",
        "autumn-admin-plugin",
        "--prefix",
        "/admin",
        "--sensitive-route",
        "/admin:Role: admin required",
        "--format",
        "json",
    ])
    .unwrap();
    match cli.command {
        Commands::PluginCheck {
            package,
            bin,
            plugin_name,
            prefix,
            intentional_root,
            sensitive_route,
            format,
            deny_experimental,
            no_routes,
        } => {
            assert!(intentional_root.is_empty(), "no root routes by default");
            assert!(!deny_experimental, "the flag defaults off");
            assert!(!no_routes, "the flag defaults off");
            assert_eq!(package.as_deref(), Some("my-app"));
            assert_eq!(bin.as_deref(), Some("server"));
            assert_eq!(plugin_name, "autumn-admin-plugin");
            assert_eq!(prefix.as_deref(), Some("/admin"));
            assert_eq!(sensitive_route, vec!["/admin:Role: admin required"]);
            assert_eq!(format, "json");
        }
        _ => panic!("expected PluginCheck"),
    }
}

/// `--no-routes` parses, and contradicts `--prefix`.
#[test]
fn parse_plugin_check_no_routes() {
    let cli = Cli::try_parse_from([
        "autumn",
        "plugin-check",
        "--plugin-name",
        "x",
        "--no-routes",
    ])
    .unwrap();
    assert!(matches!(
        cli.command,
        Commands::PluginCheck {
            no_routes: true,
            ..
        }
    ));
    assert!(
        Cli::try_parse_from([
            "autumn",
            "plugin-check",
            "--plugin-name",
            "x",
            "--no-routes",
            "--prefix",
            "/x",
        ])
        .is_err()
    );
}

// ── autumn generate admin tests ────────────────────────────────────────

#[test]
fn parse_generate_admin_with_model_name_and_fields() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "admin",
        "Post",
        "title:String",
        "body:Text",
        "published:bool",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Admin {
        name,
        fields,
        hidden,
        readonly,
        password,
        select,
        exclude,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected generate admin");
    };
    assert_eq!(name, "Post");
    assert_eq!(fields, vec!["title:String", "body:Text", "published:bool"]);
    assert!(hidden.is_empty());
    assert!(readonly.is_empty());
    assert!(password.is_empty());
    assert!(select.is_empty());
    assert!(exclude.is_empty());
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_admin_with_dry_run_and_force() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "admin",
        "Post",
        "--dry-run",
        "--force",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Admin { dry_run, force, .. }) = cli.command else {
        panic!("expected generate admin");
    };
    assert!(dry_run);
    assert!(force);
}

#[test]
fn parse_generate_admin_with_option_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "admin",
        "User",
        "email:String",
        "password_hash:String",
        "--hidden",
        "password_hash",
        "--readonly",
        "email",
        "--exclude",
        "password_hash",
        "--password",
        "raw_password",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Admin {
        hidden,
        readonly,
        exclude,
        password,
        ..
    }) = cli.command
    else {
        panic!("expected generate admin");
    };
    assert_eq!(hidden, vec!["password_hash"]);
    assert_eq!(readonly, vec!["email"]);
    assert_eq!(exclude, vec!["password_hash"]);
    assert_eq!(password, vec!["raw_password"]);
}

#[test]
fn parse_generate_admin_snake_case_name() {
    let cli = Cli::try_parse_from(["autumn", "generate", "admin", "blog_post"]).unwrap();
    let Commands::Generate(GenerateCommands::Admin { name, .. }) = cli.command else {
        panic!("expected generate admin");
    };
    assert_eq!(name, "blog_post");
}

#[test]
fn parse_generate_admin_with_select_flag() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "admin",
        "Post",
        "status:String",
        "--select",
        "status=draft,published,archived",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Admin { select, .. }) = cli.command else {
        panic!("expected generate admin");
    };
    assert_eq!(select, vec!["status=draft,published,archived"]);
}

#[test]
fn parse_generate_admin_without_name_is_error() {
    assert!(Cli::try_parse_from(["autumn", "generate", "admin"]).is_err());
}

// ── autumn credentials tests ───────────────────────────────────────────

#[test]
fn parse_credentials_edit_defaults() {
    let cli = Cli::try_parse_from(["autumn", "credentials", "edit"]).unwrap();
    let Commands::Credentials(CredentialsCommands::Edit { env }) = cli.command else {
        panic!("expected credentials edit");
    };
    assert_eq!(env, "development", "default env should be 'development'");
}

#[test]
fn parse_credentials_edit_with_env_flag() {
    let cli =
        Cli::try_parse_from(["autumn", "credentials", "edit", "--env", "production"]).unwrap();
    let Commands::Credentials(CredentialsCommands::Edit { env }) = cli.command else {
        panic!("expected credentials edit");
    };
    assert_eq!(env, "production");
}

#[test]
fn parse_credentials_show_defaults() {
    let cli = Cli::try_parse_from(["autumn", "credentials", "show"]).unwrap();
    let Commands::Credentials(CredentialsCommands::Show { env, reveal }) = cli.command else {
        panic!("expected credentials show");
    };
    assert_eq!(env, "development");
    assert!(!reveal, "reveal should default to false");
}

#[test]
fn parse_credentials_show_with_reveal() {
    let cli = Cli::try_parse_from(["autumn", "credentials", "show", "--reveal"]).unwrap();
    let Commands::Credentials(CredentialsCommands::Show { reveal, .. }) = cli.command else {
        panic!("expected credentials show");
    };
    assert!(reveal);
}

#[test]
fn parse_credentials_show_with_env_and_reveal() {
    let cli = Cli::try_parse_from([
        "autumn",
        "credentials",
        "show",
        "--env",
        "staging",
        "--reveal",
    ])
    .unwrap();
    let Commands::Credentials(CredentialsCommands::Show { env, reveal }) = cli.command else {
        panic!("expected credentials show");
    };
    assert_eq!(env, "staging");
    assert!(reveal);
}

#[test]
fn parse_credentials_without_subcommand_is_error() {
    assert!(Cli::try_parse_from(["autumn", "credentials"]).is_err());
}

// ── autumn generate mailer tests ───────────────────────────────────────

#[test]
fn parse_generate_mailer_with_pascal_name() {
    let cli = Cli::try_parse_from(["autumn", "generate", "mailer", "Welcome"]).unwrap();
    let Commands::Generate(GenerateCommands::Mailer {
        name,
        dry_run,
        force,
        ..
    }) = cli.command
    else {
        panic!("expected generate mailer");
    };
    assert_eq!(name, "Welcome");
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_mailer_with_dry_run() {
    let cli =
        Cli::try_parse_from(["autumn", "generate", "mailer", "Welcome", "--dry-run"]).unwrap();
    let Commands::Generate(GenerateCommands::Mailer { dry_run, force, .. }) = cli.command else {
        panic!("expected generate mailer");
    };
    assert!(dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_mailer_with_force() {
    let cli = Cli::try_parse_from(["autumn", "generate", "mailer", "Welcome", "--force"]).unwrap();
    let Commands::Generate(GenerateCommands::Mailer { dry_run, force, .. }) = cli.command else {
        panic!("expected generate mailer");
    };
    assert!(!dry_run);
    assert!(force);
}

#[test]
fn parse_generate_mailer_snake_case_name() {
    let cli = Cli::try_parse_from(["autumn", "generate", "mailer", "welcome_email"]).unwrap();
    let Commands::Generate(GenerateCommands::Mailer { name, .. }) = cli.command else {
        panic!("expected generate mailer");
    };
    assert_eq!(name, "welcome_email");
}

#[test]
fn parse_generate_policy_with_pascal_name() {
    let cli = Cli::try_parse_from(["autumn", "generate", "policy", "Post"]).unwrap();
    let Commands::Generate(GenerateCommands::Policy {
        name,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected generate policy");
    };
    assert_eq!(name, "Post");
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_policy_with_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "policy",
        "Post",
        "--dry-run",
        "--force",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Policy { dry_run, force, .. }) = cli.command else {
        panic!("expected generate policy");
    };
    assert!(dry_run);
    assert!(force);
}

#[test]
fn parse_generate_scaffold_no_policy_flag() {
    let cli =
        Cli::try_parse_from(["autumn", "generate", "scaffold", "Post", "title:String"]).unwrap();
    let Commands::Generate(GenerateCommands::Scaffold { no_policy, .. }) = cli.command else {
        panic!("expected generate scaffold");
    };
    assert!(!no_policy, "policy is on by default");

    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "scaffold",
        "Post",
        "title:String",
        "--no-policy",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Scaffold { no_policy, .. }) = cli.command else {
        panic!("expected generate scaffold");
    };
    assert!(no_policy);
}

#[test]
fn parse_generate_scaffold_belongs_to_flag() {
    let cli =
        Cli::try_parse_from(["autumn", "generate", "scaffold", "Comment", "body:Text"]).unwrap();
    let Commands::Generate(GenerateCommands::Scaffold { belongs_to, .. }) = cli.command else {
        panic!("expected generate scaffold");
    };
    assert_eq!(belongs_to, None, "flat scaffolds have no parent");

    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "scaffold",
        "Comment",
        "body:Text",
        "post:references",
        "--belongs-to",
        "Post",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Scaffold { belongs_to, .. }) = cli.command else {
        panic!("expected generate scaffold");
    };
    assert_eq!(belongs_to.as_deref(), Some("Post"));
}

#[test]
fn parse_generate_mailer_without_name_is_error() {
    assert!(Cli::try_parse_from(["autumn", "generate", "mailer"]).is_err());
}

#[test]
fn parse_generate_mailer_with_no_layout() {
    let cli =
        Cli::try_parse_from(["autumn", "generate", "mailer", "Welcome", "--no-layout"]).unwrap();
    let Commands::Generate(GenerateCommands::Mailer { no_layout, .. }) = cli.command else {
        panic!("expected generate mailer");
    };
    assert!(no_layout, "--no-layout flag must set no_layout = true");
}

#[test]
fn parse_generate_mailer_no_layout_defaults_false() {
    let cli = Cli::try_parse_from(["autumn", "generate", "mailer", "Welcome"]).unwrap();
    let Commands::Generate(GenerateCommands::Mailer { no_layout, .. }) = cli.command else {
        panic!("expected generate mailer");
    };
    assert!(!no_layout, "no_layout must default to false");
}

// ── autumn generate channel tests ──────────────────────────────────────

#[test]
fn parse_generate_webhook_defaults() {
    let cli = Cli::try_parse_from(["autumn", "generate", "webhook", "stripe", "Payments"]).unwrap();
    let Commands::Generate(GenerateCommands::Webhook {
        provider,
        name,
        path,
        secret_env,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected generate webhook");
    };
    assert_eq!(provider, "stripe");
    assert_eq!(name, "Payments");
    assert!(path.is_none(), "--path defaults to /webhooks/<provider>");
    assert!(
        secret_env.is_none(),
        "--secret-env defaults to <PROVIDER>_WEBHOOK_SECRET"
    );
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_webhook_with_path_and_secret_env() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "webhook",
        "generic",
        "Partner",
        "--path",
        "/hooks/partner",
        "--secret-env",
        "PARTNER_WEBHOOK_SECRET",
        "--dry-run",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Webhook {
        provider,
        path,
        secret_env,
        dry_run,
        ..
    }) = cli.command
    else {
        panic!("expected generate webhook");
    };
    assert_eq!(provider, "generic");
    assert_eq!(path.as_deref(), Some("/hooks/partner"));
    assert_eq!(secret_env.as_deref(), Some("PARTNER_WEBHOOK_SECRET"));
    assert!(dry_run);
}

#[test]
fn parse_generate_webhook_requires_both_provider_and_name() {
    assert!(
        Cli::try_parse_from(["autumn", "generate", "webhook", "stripe"]).is_err(),
        "the endpoint name is required"
    );
    assert!(
        Cli::try_parse_from(["autumn", "generate", "webhook"]).is_err(),
        "the provider preset is required"
    );
}

#[test]
fn parse_destroy_webhook() {
    let cli = Cli::try_parse_from(["autumn", "destroy", "webhook", "stripe", "Payments"]).unwrap();
    let Commands::Destroy(GenerateCommands::Webhook { provider, name, .. }) = cli.command else {
        panic!("expected destroy webhook");
    };
    assert_eq!(provider, "stripe");
    assert_eq!(name, "Payments");
}

#[test]
fn parse_generate_channel_with_pascal_name() {
    let cli = Cli::try_parse_from(["autumn", "generate", "channel", "Chat"]).unwrap();
    let Commands::Generate(GenerateCommands::Channel {
        name,
        sse,
        ws,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected generate channel");
    };
    assert_eq!(name, "Chat");
    assert!(
        !sse,
        "--sse must default to false (SSE is the implicit default)"
    );
    assert!(!ws, "--ws must default to false");
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_channel_with_ws_flag() {
    let cli = Cli::try_parse_from(["autumn", "generate", "channel", "Chat", "--ws"]).unwrap();
    let Commands::Generate(GenerateCommands::Channel { ws, sse, .. }) = cli.command else {
        panic!("expected generate channel");
    };
    assert!(ws, "--ws flag must set ws = true");
    assert!(!sse);
}

#[test]
fn parse_generate_channel_with_explicit_sse_flag() {
    let cli = Cli::try_parse_from(["autumn", "generate", "channel", "Chat", "--sse"]).unwrap();
    let Commands::Generate(GenerateCommands::Channel { ws, sse, .. }) = cli.command else {
        panic!("expected generate channel");
    };
    assert!(sse, "--sse flag must set sse = true");
    assert!(!ws);
}

#[test]
fn parse_generate_channel_sse_and_ws_conflict_is_error() {
    assert!(
        Cli::try_parse_from(["autumn", "generate", "channel", "Chat", "--sse", "--ws"]).is_err(),
        "--sse and --ws are mutually exclusive"
    );
}

#[test]
fn parse_generate_channel_with_dry_run_and_force() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "channel",
        "Chat",
        "--dry-run",
        "--force",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Channel { dry_run, force, .. }) = cli.command else {
        panic!("expected generate channel");
    };
    assert!(dry_run);
    assert!(force);
}

#[test]
fn parse_generate_channel_snake_case_name() {
    let cli = Cli::try_parse_from(["autumn", "generate", "channel", "chat_room"]).unwrap();
    let Commands::Generate(GenerateCommands::Channel { name, .. }) = cli.command else {
        panic!("expected generate channel");
    };
    assert_eq!(name, "chat_room");
}

#[test]
fn parse_generate_channel_without_name_is_error() {
    assert!(Cli::try_parse_from(["autumn", "generate", "channel"]).is_err());
}

// ── autumn generate notifications tests ────────────────────────────────

#[test]
fn parse_generate_notifications_takes_no_name() {
    let cli = Cli::try_parse_from(["autumn", "generate", "notifications"]).unwrap();
    let Commands::Generate(GenerateCommands::Notifications { dry_run, force }) = cli.command else {
        panic!("expected generate notifications");
    };
    assert!(!dry_run);
    assert!(!force);
    // A fixed resource: a stray name argument must be rejected.
    assert!(Cli::try_parse_from(["autumn", "generate", "notifications", "Feed"]).is_err());
}

#[test]
fn parse_generate_notifications_with_dry_run_and_force() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "notifications",
        "--dry-run",
        "--force",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Notifications { dry_run, force }) = cli.command else {
        panic!("expected generate notifications");
    };
    assert!(dry_run);
    assert!(force);
}

#[test]
fn parse_destroy_notifications() {
    let cli = Cli::try_parse_from(["autumn", "destroy", "notifications"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Destroy(GenerateCommands::Notifications { .. })
    ));
}

#[test]
fn parse_load_shed_replay_takes_one_log_per_replica() {
    let parse = |extra: &[&str]| {
        let args = ["autumn", "load-shed", "replay"];
        Cli::try_parse_from(args.iter().chain(extra))
    };
    let cli = parse(&["--log", "a.log", "--log", "b.log", "--limit", "64"]).unwrap();
    let Commands::LoadShed(LoadShedCommands::Replay { log, limit }) = cli.command else {
        panic!("expected load-shed replay");
    };
    assert_eq!(log, [PathBuf::from("a.log"), PathBuf::from("b.log")]);
    assert_eq!(limit.map(std::num::NonZeroUsize::get), Some(64));
    assert!(parse(&[]).is_err());
    assert!(parse(&["--log", "a.log", "--limit", "0"]).is_err());
}

#[test]
fn parse_drain_replay_reads_the_limits() {
    let parse = |extra: &[&str]| {
        let args = ["autumn", "drain", "replay"];
        Cli::try_parse_from(args.iter().chain(extra))
    };
    let cli = parse(&["--log", "a.log", "--kill-after", "30", "--timeout", "0"]).unwrap();
    let Commands::Drain(DrainCommands::Replay {
        log,
        kill_after,
        timeout,
    }) = cli.command
    else {
        panic!("expected drain replay");
    };
    assert_eq!(log, [PathBuf::from("a.log")]);
    assert_eq!(kill_after.map(std::num::NonZeroU64::get), Some(30));
    assert_eq!(timeout, Some(0));
    assert!(parse(&[]).is_err());
    assert!(parse(&["--log", "a.log", "--kill-after", "0"]).is_err());
}

#[test]
fn parse_schedule_forecast_reads_the_window() {
    let parse = |extra: &[&str]| {
        let args = ["autumn", "schedule", "forecast"];
        Cli::try_parse_from(args.iter().chain(extra))
    };
    let cli = parse(&["--days", "31", "--from", "2027-03-01T00:00:00Z"]).unwrap();
    let Commands::Schedule(ScheduleCommands::Forecast(args)) = cli.command else {
        panic!("expected schedule forecast");
    };
    assert_eq!(args.days, 31);
    assert_eq!(args.from.unwrap().to_string(), "2027-03-01T00:00:00Z");
    assert!(parse(&[]).is_ok());
    assert!(parse(&["--days", "0"]).is_err());
    assert!(parse(&["--days", "32"]).is_err());
    assert!(parse(&["--from", "tomorrow"]).is_err());
    assert!(parse(&["--graph", "g.json", "--package", "shop"]).is_err());
}

// ── autumn maintenance tests ───────────────────────────────────────────────

#[test]
fn parse_maintenance_plan_reads_the_window_as_minutes() {
    let parse = |extra: &[&str]| {
        let args = ["autumn", "maintenance", "plan", "--log", "access.log"];
        Cli::try_parse_from(args.iter().chain(extra))
    };
    let cli = parse(&["--for", "1h30m", "--readonly"]).unwrap();
    let Commands::Maintenance(MaintenanceCommands::Plan {
        log,
        window,
        readonly,
        top,
    }) = cli.command
    else {
        panic!("expected maintenance plan");
    };
    assert_eq!(log, PathBuf::from("access.log"));
    assert_eq!((window, readonly, top), (90, true, 3));
    assert!(parse(&[]).is_err());
    assert!(parse(&["--for", "13h"]).is_err());
}

#[test]
fn parse_maintenance_on_defaults() {
    let cli = Cli::try_parse_from(["autumn", "maintenance", "on"]).unwrap();
    let Commands::Maintenance(MaintenanceCommands::On {
        message,
        allow_ips,
        readonly,
        bypass_header,
    }) = cli.command
    else {
        panic!("expected maintenance on");
    };
    assert!(message.is_none());
    assert!(allow_ips.is_empty());
    assert!(!readonly);
    assert!(bypass_header.is_none());
}

#[test]
fn parse_maintenance_on_with_message() {
    let cli = Cli::try_parse_from([
        "autumn",
        "maintenance",
        "on",
        "--message",
        "Upgrading database",
    ])
    .unwrap();
    let Commands::Maintenance(MaintenanceCommands::On { message, .. }) = cli.command else {
        panic!("expected maintenance on");
    };
    assert_eq!(message.as_deref(), Some("Upgrading database"));
}

#[test]
fn parse_maintenance_on_readonly() {
    let cli = Cli::try_parse_from(["autumn", "maintenance", "on", "--readonly"]).unwrap();
    let Commands::Maintenance(MaintenanceCommands::On { readonly, .. }) = cli.command else {
        panic!("expected maintenance on");
    };
    assert!(readonly);
}

#[test]
fn parse_maintenance_on_with_allow_ips() {
    let cli = Cli::try_parse_from([
        "autumn",
        "maintenance",
        "on",
        "--allow-ips",
        "10.0.0.0/8",
        "--allow-ips",
        "192.168.1.1",
    ])
    .unwrap();
    let Commands::Maintenance(MaintenanceCommands::On { allow_ips, .. }) = cli.command else {
        panic!("expected maintenance on");
    };
    assert_eq!(allow_ips, vec!["10.0.0.0/8", "192.168.1.1"]);
}

#[test]
fn parse_maintenance_on_with_bypass_header() {
    let cli = Cli::try_parse_from([
        "autumn",
        "maintenance",
        "on",
        "--bypass-header",
        "X-Bypass:secret",
    ])
    .unwrap();
    let Commands::Maintenance(MaintenanceCommands::On { bypass_header, .. }) = cli.command else {
        panic!("expected maintenance on");
    };
    assert_eq!(bypass_header.as_deref(), Some("X-Bypass:secret"));
}

#[test]
fn parse_maintenance_off() {
    let cli = Cli::try_parse_from(["autumn", "maintenance", "off"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Maintenance(MaintenanceCommands::Off)
    ));
}

#[test]
fn parse_maintenance_without_subcommand_is_error() {
    assert!(Cli::try_parse_from(["autumn", "maintenance"]).is_err());
}

#[test]
fn parse_shard_move_slot() {
    let cli = Cli::try_parse_from([
        "autumn",
        "shard",
        "move-slot",
        "--from",
        "shard0",
        "--to",
        "shard1",
        "--table",
        "bookmarks",
        "--tenant",
        "acme",
        "--tenant",
        "globex",
        "--confirm",
    ])
    .unwrap();
    let Commands::Shard(cmd) = cli.command else {
        panic!("expected shard");
    };
    let ShardSubcommand::MoveSlot {
        from,
        to,
        table,
        key_column,
        tenants,
        confirm,
        ..
    } = cmd.command;
    assert_eq!(from, "shard0");
    assert_eq!(to, "shard1");
    assert_eq!(table, "bookmarks");
    assert_eq!(key_column, "tenant_id"); // default
    assert_eq!(tenants, vec!["acme".to_owned(), "globex".to_owned()]);
    assert!(confirm);
}

#[test]
fn parse_shard_move_slot_requires_tenant() {
    assert!(
        Cli::try_parse_from([
            "autumn",
            "shard",
            "move-slot",
            "--from",
            "shard0",
            "--to",
            "shard1",
            "--table",
            "bookmarks",
        ])
        .is_err()
    );
}

#[test]
fn parse_migrate_with_maintenance() {
    let cli = Cli::try_parse_from(["autumn", "migrate", "--with-maintenance"]).unwrap();
    let Commands::Migrate {
        with_maintenance, ..
    } = cli.command
    else {
        panic!("expected migrate");
    };
    assert!(with_maintenance);
}

#[test]
fn parse_migrate_without_maintenance_defaults_false() {
    let cli = Cli::try_parse_from(["autumn", "migrate"]).unwrap();
    let Commands::Migrate {
        with_maintenance, ..
    } = cli.command
    else {
        panic!("expected migrate");
    };
    assert!(!with_maintenance);
}

#[test]
fn parse_migrate_with_maintenance_before_subcommand() {
    // --with-maintenance is a flag on the parent Migrate command;
    // it must appear before the subcommand name.
    let cli = Cli::try_parse_from(["autumn", "migrate", "--with-maintenance", "status"]).unwrap();
    let Commands::Migrate {
        action,
        with_maintenance,
        ..
    } = cli.command
    else {
        panic!("expected migrate");
    };
    assert!(matches!(action, Some(MigrateCommands::Status)));
    assert!(with_maintenance);
}

#[test]
fn parse_migrate_down_default() {
    let cli = Cli::try_parse_from(["autumn", "migrate", "down"]).unwrap();
    let Commands::Migrate { action, .. } = cli.command else {
        panic!("expected migrate");
    };
    assert!(matches!(
        action,
        Some(MigrateCommands::Down {
            steps: None,
            to: None,
            yes_i_mean_prod: false
        })
    ));
}

#[test]
fn parse_migrate_down_steps() {
    let cli = Cli::try_parse_from(["autumn", "migrate", "down", "--steps", "3"]).unwrap();
    let Commands::Migrate { action, .. } = cli.command else {
        panic!("expected migrate");
    };
    assert!(matches!(
        action,
        Some(MigrateCommands::Down {
            steps: Some(3),
            to: None,
            yes_i_mean_prod: false
        })
    ));
}

#[test]
fn parse_migrate_down_to_version() {
    let cli = Cli::try_parse_from(["autumn", "migrate", "down", "--to", "20260101000000"]).unwrap();
    let Commands::Migrate { action, .. } = cli.command else {
        panic!("expected migrate");
    };
    let Some(MigrateCommands::Down { to, steps, .. }) = action else {
        panic!("expected Down");
    };
    assert_eq!(to.as_deref(), Some("20260101000000"));
    assert!(steps.is_none());
}

#[test]
fn parse_migrate_down_yes_i_mean_prod() {
    let cli = Cli::try_parse_from(["autumn", "migrate", "down", "--yes-i-mean-prod"]).unwrap();
    let Commands::Migrate { action, .. } = cli.command else {
        panic!("expected migrate");
    };
    let Some(MigrateCommands::Down {
        yes_i_mean_prod, ..
    }) = action
    else {
        panic!("expected Down");
    };
    assert!(yes_i_mean_prod);
}

#[test]
fn parse_migrate_down_steps_and_to_are_mutually_exclusive() {
    let result = Cli::try_parse_from([
        "autumn", "migrate", "down", "--steps", "2", "--to", "20260101",
    ]);
    assert!(
        result.is_err(),
        "--steps and --to must be mutually exclusive"
    );
}

#[test]
fn parse_migrate_shard_flag() {
    let cli = Cli::try_parse_from(["autumn", "migrate", "--shard", "shard1"]).unwrap();
    let Commands::Migrate { shard, .. } = cli.command else {
        panic!("expected migrate");
    };
    assert_eq!(shard.as_deref(), Some("shard1"));
}

#[test]
fn parse_migrate_control_only_flag() {
    let cli = Cli::try_parse_from(["autumn", "migrate", "--control-only", "status"]).unwrap();
    let Commands::Migrate {
        action,
        control_only,
        ..
    } = cli.command
    else {
        panic!("expected migrate");
    };
    assert!(control_only);
    assert!(matches!(action, Some(MigrateCommands::Status)));
}

#[test]
fn parse_migrate_shard_conflicts_with_control_only() {
    assert!(
        Cli::try_parse_from(["autumn", "migrate", "--shard", "shard1", "--control-only"]).is_err()
    );
}

#[test]
fn parse_migrate_wait_flag() {
    let cli = Cli::try_parse_from(["autumn", "migrate", "--wait", "60"]).unwrap();
    let Commands::Migrate { wait, .. } = cli.command else {
        panic!("expected migrate");
    };
    assert_eq!(wait, Some(60u64));
}

#[test]
fn parse_migrate_wait_defaults_none() {
    let cli = Cli::try_parse_from(["autumn", "migrate"]).unwrap();
    let Commands::Migrate { wait, .. } = cli.command else {
        panic!("expected migrate");
    };
    assert_eq!(wait, None);
}

#[test]
fn parse_dev_loop_bench_defaults() {
    let cli = Cli::try_parse_from(["autumn", "dev-loop-bench"]).unwrap();
    let Commands::DevLoopBench {
        example,
        runs,
        output,
        json,
        fail_on_regression,
        dry_run,
        cold_start,
        include_db,
        scaling,
        sizes,
        baseline,
        overload,
        ceiling,
        block_ms,
        load_multiplier,
    } = cli.command
    else {
        panic!("expected dev-loop-bench");
    };
    assert_eq!(example, "examples/hello");
    assert_eq!(runs, 5);
    assert!(output.is_none());
    assert!(!json);
    assert!(!fail_on_regression);
    assert!(!dry_run);
    assert!(!cold_start);
    assert!(!include_db);
    assert!(!scaling);
    assert_eq!(sizes, crate::dev_loop_scaling::DEFAULT_SIZES);
    assert!(baseline.is_none());
    assert!(!overload);
    assert_eq!(ceiling, 64);
    assert_eq!(block_ms, 200);
    assert_eq!(load_multiplier, 2);
}

#[test]
fn parse_dev_loop_bench_dry_run() {
    let cli = Cli::try_parse_from(["autumn", "dev-loop-bench", "--dry-run"]).unwrap();
    let Commands::DevLoopBench { dry_run, .. } = cli.command else {
        panic!("expected dev-loop-bench");
    };
    assert!(dry_run);
}

#[test]
fn parse_dev_loop_bench_cold_start_flags() {
    let cli =
        Cli::try_parse_from(["autumn", "dev-loop-bench", "--cold-start", "--include-db"]).unwrap();
    let Commands::DevLoopBench {
        cold_start,
        include_db,
        ..
    } = cli.command
    else {
        panic!("expected dev-loop-bench");
    };
    assert!(cold_start);
    assert!(include_db);
}

#[test]
fn parse_dev_loop_bench_custom_example_and_runs() {
    let cli = Cli::try_parse_from([
        "autumn",
        "dev-loop-bench",
        "--example",
        "examples/todo-app",
        "--runs",
        "10",
    ])
    .unwrap();
    let Commands::DevLoopBench { example, runs, .. } = cli.command else {
        panic!("expected dev-loop-bench");
    };
    assert_eq!(example, "examples/todo-app");
    assert_eq!(runs, 10);
}

// ── autumn calibrate (#1733) ────────────────────────────────────

#[test]
fn parse_calibrate_defaults() {
    let cli = Cli::try_parse_from(["autumn", "calibrate"]).unwrap();
    let Commands::Calibrate {
        contract,
        check,
        seed,
        concurrency,
        rung_ms,
        warmup_ms,
        tolerance_rps,
        tolerance_p99,
        ..
    } = cli.command
    else {
        panic!("expected calibrate");
    };
    assert_eq!(contract, "capacity.lock");
    assert!(
        !check,
        "calibrate writes a contract unless --check is passed"
    );
    // Unspecified, so `--check` can replay whatever the committed
    // contract recorded rather than this invocation's defaults.
    assert_eq!(seed, None);
    assert!(concurrency.is_empty());
    assert_eq!(rung_ms, None);
    assert_eq!(warmup_ms, None);
    assert!((tolerance_rps - capacity::DEFAULT_RPS_TOLERANCE).abs() < f64::EPSILON);
    assert!((tolerance_p99 - capacity::DEFAULT_P99_TOLERANCE).abs() < f64::EPSILON);
}

/// The contract is TOML, and a TOML integer is a signed 64-bit number.
#[test]
fn parse_calibrate_refuses_a_seed_above_the_toml_integer_range() {
    let largest = i64::MAX.to_string();
    let cli = Cli::try_parse_from(["autumn", "calibrate", "--seed", &largest]).unwrap();
    let Commands::Calibrate { seed, .. } = cli.command else {
        panic!("expected Calibrate");
    };
    assert_eq!(seed, Some(u64::try_from(i64::MAX).unwrap()));

    let too_large = (u64::try_from(i64::MAX).unwrap() + 1).to_string();
    let Err(err) = Cli::try_parse_from(["autumn", "calibrate", "--seed", &too_large]) else {
        panic!("a seed above the range must not parse");
    };
    assert_eq!(err.kind(), clap::error::ErrorKind::ValueValidation);
}

#[test]
fn parse_calibrate_check_mode_with_custom_ladder_and_tolerances() {
    let cli = Cli::try_parse_from([
        "autumn",
        "calibrate",
        "--check",
        "-p",
        "blog",
        "--contract",
        "deploy/capacity.lock",
        "--concurrency",
        "1,8,64,256",
        "--tolerance-rps",
        "0.1",
        "--tolerance-p99",
        "0.3",
    ])
    .unwrap();
    let Commands::Calibrate {
        package,
        contract,
        check,
        concurrency,
        tolerance_rps,
        tolerance_p99,
        ..
    } = cli.command
    else {
        panic!("expected calibrate");
    };
    assert!(check);
    assert_eq!(package.as_deref(), Some("blog"));
    assert_eq!(contract, "deploy/capacity.lock");
    assert_eq!(concurrency, vec![1, 8, 64, 256]);
    assert!((tolerance_rps - 0.1).abs() < f64::EPSILON);
    assert!((tolerance_p99 - 0.3).abs() < f64::EPSILON);
}

#[test]
fn parse_dev_loop_bench_fail_on_regression() {
    let cli = Cli::try_parse_from(["autumn", "dev-loop-bench", "--fail-on-regression"]).unwrap();
    let Commands::DevLoopBench {
        fail_on_regression, ..
    } = cli.command
    else {
        panic!("expected dev-loop-bench");
    };
    assert!(fail_on_regression);
}

#[test]
fn parse_dev_loop_bench_json_output() {
    let cli = Cli::try_parse_from(["autumn", "dev-loop-bench", "--json"]).unwrap();
    let Commands::DevLoopBench { json, .. } = cli.command else {
        panic!("expected dev-loop-bench");
    };
    assert!(json);
}

#[test]
fn parse_dev_loop_bench_output_path() {
    let cli = Cli::try_parse_from(["autumn", "dev-loop-bench", "--output", "report.json"]).unwrap();
    let Commands::DevLoopBench { output, .. } = cli.command else {
        panic!("expected dev-loop-bench");
    };
    assert_eq!(output.as_deref(), Some("report.json"));
}

#[test]
fn parse_dev_loop_bench_scaling_flag() {
    let cli = Cli::try_parse_from(["autumn", "dev-loop-bench", "--scaling"]).unwrap();
    let Commands::DevLoopBench { scaling, .. } = cli.command else {
        panic!("expected dev-loop-bench");
    };
    assert!(scaling);
}

#[test]
fn parse_dev_loop_bench_scaling_custom_sizes() {
    let cli = Cli::try_parse_from([
        "autumn",
        "dev-loop-bench",
        "--scaling",
        "--sizes",
        "1,10,50",
    ])
    .unwrap();
    let Commands::DevLoopBench { scaling, sizes, .. } = cli.command else {
        panic!("expected dev-loop-bench");
    };
    assert!(scaling);
    assert_eq!(sizes, "1,10,50");
}

#[test]
fn parse_dev_loop_bench_scaling_baseline_path() {
    let cli = Cli::try_parse_from([
        "autumn",
        "dev-loop-bench",
        "--scaling",
        "--baseline",
        "benchmarks/dev-loop-scaling/baseline.json",
    ])
    .unwrap();
    let Commands::DevLoopBench {
        scaling, baseline, ..
    } = cli.command
    else {
        panic!("expected dev-loop-bench");
    };
    assert!(scaling);
    assert_eq!(
        baseline.as_deref(),
        Some("benchmarks/dev-loop-scaling/baseline.json")
    );
}

#[test]
fn parse_dev_loop_bench_overload_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "dev-loop-bench",
        "--overload",
        "--ceiling",
        "32",
        "--block-ms",
        "150",
        "--load-multiplier",
        "3",
    ])
    .unwrap();
    let Commands::DevLoopBench {
        overload,
        ceiling,
        block_ms,
        load_multiplier,
        ..
    } = cli.command
    else {
        panic!("expected dev-loop-bench");
    };
    assert!(overload);
    assert_eq!(ceiling, 32);
    assert_eq!(block_ms, 150);
    assert_eq!(load_multiplier, 3);
}

// ── autumn config tests ────────────────────────────────────────────────────

#[test]
fn parse_config_list() {
    let cli = Cli::try_parse_from(["autumn", "config", "list"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Config(ConfigCommands::List)
    ));
}

#[test]
fn parse_config_get() {
    let cli = Cli::try_parse_from(["autumn", "config", "get", "max_upload_mb"]).unwrap();
    let Commands::Config(ConfigCommands::Get { key }) = cli.command else {
        panic!("expected config get");
    };
    assert_eq!(key, "max_upload_mb");
}

#[test]
fn parse_config_get_requires_key() {
    assert!(Cli::try_parse_from(["autumn", "config", "get"]).is_err());
}

#[test]
fn parse_config_set() {
    let cli = Cli::try_parse_from(["autumn", "config", "set", "max_upload_mb", "200"]).unwrap();
    let Commands::Config(ConfigCommands::Set { key, value, actor }) = cli.command else {
        panic!("expected config set");
    };
    assert_eq!(key, "max_upload_mb");
    assert_eq!(value, "200");
    assert!(actor.is_none());
}

#[test]
fn parse_config_set_accepts_hyphen_prefixed_value() {
    let cli = Cli::try_parse_from(["autumn", "config", "set", "offset_seconds", "-30"]).unwrap();
    let Commands::Config(ConfigCommands::Set { key, value, actor }) = cli.command else {
        panic!("expected config set");
    };
    assert_eq!(key, "offset_seconds");
    assert_eq!(value, "-30");
    assert!(actor.is_none());
}

#[test]
fn parse_config_set_with_actor() {
    let cli = Cli::try_parse_from([
        "autumn",
        "config",
        "set",
        "max_upload_mb",
        "200",
        "--actor",
        "ops@example.com",
    ])
    .unwrap();
    let Commands::Config(ConfigCommands::Set { actor, .. }) = cli.command else {
        panic!("expected config set");
    };
    assert_eq!(actor.as_deref(), Some("ops@example.com"));
}

#[test]
fn parse_config_set_requires_key_and_value() {
    assert!(Cli::try_parse_from(["autumn", "config", "set"]).is_err());
    assert!(Cli::try_parse_from(["autumn", "config", "set", "key"]).is_err());
}

#[test]
fn parse_config_unset() {
    let cli = Cli::try_parse_from(["autumn", "config", "unset", "max_upload_mb"]).unwrap();
    let Commands::Config(ConfigCommands::Unset { key, actor }) = cli.command else {
        panic!("expected config unset");
    };
    assert_eq!(key, "max_upload_mb");
    assert!(actor.is_none());
}

#[test]
fn parse_config_unset_with_actor() {
    let cli = Cli::try_parse_from([
        "autumn",
        "config",
        "unset",
        "max_upload_mb",
        "--actor",
        "alice",
    ])
    .unwrap();
    let Commands::Config(ConfigCommands::Unset { actor, .. }) = cli.command else {
        panic!("expected config unset");
    };
    assert_eq!(actor.as_deref(), Some("alice"));
}

#[test]
fn parse_schema_org_commands() {
    let cli = Cli::try_parse_from([
        "autumn",
        "schema-org",
        "audit",
        "dist/",
        "http://x.test/",
        "--strict",
        "--format",
        "json",
    ])
    .unwrap();
    let Commands::SchemaOrg(SchemaOrgSubcommands::Audit {
        targets,
        strict,
        format,
    }) = cli.command
    else {
        panic!("expected schema-org audit");
    };
    assert_eq!(
        targets,
        vec!["dist/".to_owned(), "http://x.test/".to_owned()]
    );
    assert!(strict);
    assert_eq!(format, schema_org::Format::Json);
    assert!(Cli::try_parse_from(["autumn", "schema-org", "audit"]).is_err());
    let cli = Cli::try_parse_from(["autumn", "schema-org", "show", "Recipe", "--all"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::SchemaOrg(SchemaOrgSubcommands::Show { all: true, .. })
    ));
}

#[test]
fn parse_scaffold_schema_org_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "scaffold",
        "Mug",
        "cost:money",
        "--schema-org",
        "Product",
        "--schema-org-map",
        "cost=offers.price",
        "--schema-org-map",
        "label=name",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Scaffold {
        schema_org,
        schema_org_map,
        ..
    }) = cli.command
    else {
        panic!("expected generate scaffold");
    };
    assert_eq!(schema_org.as_deref(), Some("Product"));
    assert_eq!(
        schema_org_map,
        vec!["cost=offers.price".to_owned(), "label=name".to_owned()]
    );
}

#[test]
fn parse_config_unset_requires_key() {
    assert!(Cli::try_parse_from(["autumn", "config", "unset"]).is_err());
}

#[test]
fn parse_config_history() {
    let cli = Cli::try_parse_from(["autumn", "config", "history", "max_upload_mb"]).unwrap();
    let Commands::Config(ConfigCommands::History { key, limit }) = cli.command else {
        panic!("expected config history");
    };
    assert_eq!(key, "max_upload_mb");
    assert_eq!(limit, 20, "default limit should be 20");
}

#[test]
fn parse_config_history_with_limit() {
    let cli = Cli::try_parse_from([
        "autumn",
        "config",
        "history",
        "max_upload_mb",
        "--limit",
        "50",
    ])
    .unwrap();
    let Commands::Config(ConfigCommands::History { limit, .. }) = cli.command else {
        panic!("expected config history");
    };
    assert_eq!(limit, 50);
}

#[test]
fn parse_config_history_requires_key() {
    assert!(Cli::try_parse_from(["autumn", "config", "history"]).is_err());
}

#[test]
fn parse_config_without_subcommand_is_error() {
    assert!(Cli::try_parse_from(["autumn", "config"]).is_err());
}

// ── autumn generate auth --oauth tests ─────────────────────────────────

#[test]
fn parse_generate_auth_with_oauth_flag_single_provider() {
    let cli =
        Cli::try_parse_from(["autumn", "generate", "auth", "User", "--oauth", "github"]).unwrap();
    let Commands::Generate(GenerateCommands::Auth { name, oauth, .. }) = cli.command else {
        panic!("expected generate auth");
    };
    assert_eq!(name, "User");
    assert_eq!(oauth, vec!["github"]);
}

#[test]
fn parse_generate_auth_with_oauth_multiple_providers() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "auth",
        "User",
        "--oauth",
        "github,google",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Auth { oauth, .. }) = cli.command else {
        panic!("expected generate auth");
    };
    assert_eq!(oauth, vec!["github", "google"]);
}

#[test]
fn parse_generate_auth_without_oauth_defaults_empty() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "User"]).unwrap();
    let Commands::Generate(GenerateCommands::Auth { oauth, .. }) = cli.command else {
        panic!("expected generate auth");
    };
    assert!(
        oauth.is_empty(),
        "oauth must default to empty when flag not given"
    );
}

#[test]
fn parse_check_deprecations() {
    let cli = Cli::try_parse_from(["autumn", "check", "deprecations"]).unwrap();
    let Commands::Check { subcommand, .. } = cli.command else {
        panic!("expected check");
    };
    assert!(matches!(
        subcommand,
        Some(CheckSubcommands::Deprecations {
            package: None,
            bin: None
        })
    ));
}

#[test]
fn parse_check_deprecations_with_package_and_bin() {
    let cli = Cli::try_parse_from([
        "autumn",
        "check",
        "deprecations",
        "-p",
        "my-app",
        "--bin",
        "my-bin",
    ])
    .unwrap();
    let Commands::Check { subcommand, .. } = cli.command else {
        panic!("expected check");
    };
    assert_eq!(
        subcommand,
        Some(CheckSubcommands::Deprecations {
            package: Some("my-app".to_string()),
            bin: Some("my-bin".to_string())
        })
    );
}

#[test]
fn parse_check_patch_defaults_to_current_dir() {
    let cli = Cli::try_parse_from(["autumn", "check", "patch"]).unwrap();
    let Commands::Check { subcommand, .. } = cli.command else {
        panic!("expected Check");
    };
    assert_eq!(
        subcommand,
        Some(CheckSubcommands::Patch {
            path: ".".to_string()
        })
    );
}

#[test]
fn parse_check_patch_with_path() {
    let cli = Cli::try_parse_from(["autumn", "check", "patch", "crates/api"]).unwrap();
    let Commands::Check { subcommand, .. } = cli.command else {
        panic!("expected Check");
    };
    assert_eq!(
        subcommand,
        Some(CheckSubcommands::Patch {
            path: "crates/api".to_string()
        })
    );
}

#[test]
fn parse_generate_auth_passkeys_flag() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "User", "--passkeys"]).unwrap();
    let Commands::Generate(GenerateCommands::Auth { name, passkeys, .. }) = cli.command else {
        panic!("wrong variant");
    };
    assert_eq!(name, "User");
    assert!(passkeys, "--passkeys must set the passkeys flag");
}

#[test]
fn generate_auth_passkeys_defaults_off() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "User"]).unwrap();
    let Commands::Generate(GenerateCommands::Auth { passkeys, .. }) = cli.command else {
        panic!("wrong variant");
    };
    assert!(!passkeys, "passkeys must default to off");
}

#[test]
fn parse_generate_auth_magic_link_flag() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "User", "--magic-link"]).unwrap();
    let Commands::Generate(GenerateCommands::Auth {
        name, magic_link, ..
    }) = cli.command
    else {
        panic!("wrong variant");
    };
    assert_eq!(name, "User");
    assert!(magic_link, "--magic-link must set the magic_link flag");
}

#[test]
fn generate_auth_magic_link_defaults_off() {
    let cli = Cli::try_parse_from(["autumn", "generate", "auth", "User"]).unwrap();
    let Commands::Generate(GenerateCommands::Auth { magic_link, .. }) = cli.command else {
        panic!("wrong variant");
    };
    assert!(!magic_link, "magic_link must default to off");
}

#[test]
fn parse_generate_system_test() {
    let cli = Cli::try_parse_from(["autumn", "generate", "system-test", "TodoFlow"]).unwrap();
    let Commands::Generate(GenerateCommands::SystemTest {
        ref name,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected SystemTest variant");
    };
    assert_eq!(name, "TodoFlow");
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_system_test_dry_run() {
    let cli =
        Cli::try_parse_from(["autumn", "generate", "system-test", "MyTest", "--dry-run"]).unwrap();
    let Commands::Generate(GenerateCommands::SystemTest { dry_run, .. }) = cli.command else {
        panic!("expected SystemTest variant");
    };
    assert!(dry_run);
}

#[test]
fn parse_generate_system_test_force() {
    let cli =
        Cli::try_parse_from(["autumn", "generate", "system-test", "MyTest", "--force"]).unwrap();
    let Commands::Generate(GenerateCommands::SystemTest { force, .. }) = cli.command else {
        panic!("expected SystemTest variant");
    };
    assert!(force);
}

// ── autumn generate pwa ────────────────────────────────────────────────

#[test]
fn parse_generate_pwa() {
    let cli = Cli::try_parse_from(["autumn", "generate", "pwa"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Generate(GenerateCommands::Pwa {
            dry_run: false,
            force: false
        })
    ));
}

#[test]
fn parse_generate_pwa_dry_run() {
    let cli = Cli::try_parse_from(["autumn", "generate", "pwa", "--dry-run"]).unwrap();
    let Commands::Generate(GenerateCommands::Pwa { dry_run, force }) = cli.command else {
        panic!("expected Pwa variant");
    };
    assert!(dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_pwa_force() {
    let cli = Cli::try_parse_from(["autumn", "generate", "pwa", "--force"]).unwrap();
    let Commands::Generate(GenerateCommands::Pwa { dry_run, force }) = cli.command else {
        panic!("expected Pwa variant");
    };
    assert!(!dry_run);
    assert!(force);
}

// ── autumn generate tauri ──────────────────────────────────────────────

#[test]
fn parse_generate_tauri() {
    let cli = Cli::try_parse_from(["autumn", "generate", "tauri"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Generate(GenerateCommands::Tauri {
            dry_run: false,
            force: false,
            remote_url: None
        })
    ));
}

#[test]
fn parse_generate_tauri_dry_run() {
    let cli = Cli::try_parse_from(["autumn", "generate", "tauri", "--dry-run"]).unwrap();
    let Commands::Generate(GenerateCommands::Tauri {
        dry_run,
        force,
        remote_url,
    }) = cli.command
    else {
        panic!("expected Tauri variant");
    };
    assert!(dry_run);
    assert!(!force);
    assert!(remote_url.is_none());
}

#[test]
fn parse_generate_tauri_force() {
    let cli = Cli::try_parse_from(["autumn", "generate", "tauri", "--force"]).unwrap();
    let Commands::Generate(GenerateCommands::Tauri {
        dry_run,
        force,
        remote_url,
    }) = cli.command
    else {
        panic!("expected Tauri variant");
    };
    assert!(!dry_run);
    assert!(force);
    assert!(remote_url.is_none());
}

#[test]
fn parse_generate_tauri_remote_url() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "tauri",
        "--remote-url",
        "https://app.example.com",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Tauri {
        dry_run,
        force,
        remote_url,
    }) = cli.command
    else {
        panic!("expected Tauri variant");
    };
    assert!(!dry_run);
    assert!(!force);
    assert_eq!(remote_url.as_deref(), Some("https://app.example.com"));
}

#[test]
fn parse_generate_tauri_remote_url_defaults_none() {
    let cli = Cli::try_parse_from(["autumn", "generate", "tauri"]).unwrap();
    let Commands::Generate(GenerateCommands::Tauri { remote_url, .. }) = cli.command else {
        panic!("expected Tauri variant");
    };
    assert!(
        remote_url.is_none(),
        "--remote-url must default to None so the desktop sidecar path stays the default"
    );
}

// ── autumn generate tauri-mobile ───────────────────────────────────────

#[test]
fn parse_generate_tauri_mobile() {
    let cli = Cli::try_parse_from(["autumn", "generate", "tauri-mobile"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Generate(GenerateCommands::TauriMobile {
            offline_sync: false,
            dry_run: false,
            force: false
        })
    ));
}

#[test]
fn parse_generate_tauri_mobile_dry_run() {
    let cli = Cli::try_parse_from(["autumn", "generate", "tauri-mobile", "--dry-run"]).unwrap();
    let Commands::Generate(GenerateCommands::TauriMobile {
        offline_sync,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected TauriMobile variant");
    };
    assert!(!offline_sync);
    assert!(dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_tauri_mobile_force() {
    let cli = Cli::try_parse_from(["autumn", "generate", "tauri-mobile", "--force"]).unwrap();
    let Commands::Generate(GenerateCommands::TauriMobile {
        offline_sync,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected TauriMobile variant");
    };
    assert!(!offline_sync);
    assert!(!dry_run);
    assert!(force);
}

#[test]
fn parse_generate_tauri_mobile_offline_sync() {
    let cli =
        Cli::try_parse_from(["autumn", "generate", "tauri-mobile", "--offline-sync"]).unwrap();
    let Commands::Generate(GenerateCommands::TauriMobile {
        offline_sync,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected TauriMobile variant");
    };
    assert!(offline_sync);
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_generate_tauri_mobile_offline_sync_composes_with_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "tauri-mobile",
        "--offline-sync",
        "--dry-run",
        "--force",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::TauriMobile {
        offline_sync,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected TauriMobile variant");
    };
    assert!(offline_sync);
    assert!(dry_run);
    assert!(force);
}

#[test]
fn parse_generate_plugin() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "plugin",
        "foo",
        "--path",
        "custom-path",
        "--dry-run",
        "--force",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Plugin {
        name,
        path,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected Plugin variant");
    };
    assert_eq!(name, "foo");
    assert_eq!(path.as_deref(), Some("custom-path"));
    assert!(dry_run);
    assert!(force);
}

#[test]
fn parse_generate_plugin_defaults() {
    let cli = Cli::try_parse_from(["autumn", "generate", "plugin", "foo"]).unwrap();
    let Commands::Generate(GenerateCommands::Plugin {
        name,
        path,
        dry_run,
        force,
    }) = cli.command
    else {
        panic!("expected Plugin variant");
    };
    assert_eq!(name, "foo");
    assert!(path.is_none());
    assert!(!dry_run);
    assert!(!force);
}

#[test]
fn parse_scaffold_sharded_flags() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "scaffold",
        "Post",
        "title:String",
        "--sharded",
        "--shard-key",
        "tenant_id",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Scaffold {
        name,
        sharded,
        shard_key,
        ..
    }) = cli.command
    else {
        panic!("expected Scaffold variant");
    };
    assert_eq!(name, "Post");
    assert!(sharded, "--sharded flag must set sharded=true");
    assert_eq!(
        shard_key.as_deref(),
        Some("tenant_id"),
        "--shard-key must capture the field name"
    );
}

#[test]
fn parse_scaffold_sharded_without_shard_key() {
    let cli = Cli::try_parse_from([
        "autumn",
        "generate",
        "scaffold",
        "Post",
        "name:String",
        "--sharded",
    ])
    .unwrap();
    let Commands::Generate(GenerateCommands::Scaffold {
        sharded, shard_key, ..
    }) = cli.command
    else {
        panic!("expected Scaffold variant");
    };
    assert!(sharded);
    assert!(
        shard_key.is_none(),
        "shard_key should be None when not specified"
    );
}

#[test]
fn parse_check_config() {
    let cli = Cli::try_parse_from(["autumn", "check", "--config"]).unwrap();
    let Commands::Check { config, .. } = cli.command else {
        panic!("expected check");
    };
    assert!(config);
}
