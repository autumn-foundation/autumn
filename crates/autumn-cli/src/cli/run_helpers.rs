//! Helpers that `run_command` calls for single commands.

use crate::exit::OrExit as _;
use crate::{
    boundaries, db, deploy, exit, generate, graph, maintenance, plugin, plugin_check, release,
    replay, routes, task,
};

use super::api_args::GraphSubcommands;
use super::release_args::{DeployCommands, DeployMaintenanceCommands, ReleaseCommands};

pub fn run_replay_command(
    capsule: &str,
    package: Option<&str>,
    bin: Option<&str>,
    profile: Option<&str>,
    build: Option<bool>,
    features: Option<&str>,
    no_default_features: bool,
) {
    replay::run(&replay::ReplayOptions {
        capsule,
        package,
        bin,
        profile,
        build,
        features,
        no_default_features,
    });
}

/// Map the `--dry-run` / `--purge` flags onto a [`db::retention::RetentionMode`]
/// (issue #1605).
///
/// Neither flag means "report": the default is always read-only. Clap already
/// rejects passing both, but the ordering here makes the safe direction the
/// fallback rather than a coincidence — a future flag-handling change can only
/// ever fail towards *not* deleting.
/// The valid `autumn db retention --dataset` values, mirroring
/// `autumn_web::data_retention::RETENTION_DATASETS` (issue #1605).
///
/// A clap `value_parser` so a typo is rejected before the app binary is even
/// compiled, rather than after a full build-and-boot round trip.
pub const RETENTION_DATASET_KEYS: [&str; 8] = [
    "job_history",
    "commit_hooks",
    "job_tracking",
    "idempotency",
    "experiment_assignments",
    "webhook_replay",
    "sessions",
    "audit_archives",
];

pub const fn db_retention_mode(dry_run: bool, purge: bool) -> db::retention::RetentionMode {
    if purge {
        db::retention::RetentionMode::Purge
    } else if dry_run {
        db::retention::RetentionMode::DryRun
    } else {
        db::retention::RetentionMode::Report
    }
}

pub fn run_task_command(
    package: Option<&str>,
    bin: Option<&str>,
    profile: &str,
    list: bool,
    name: Option<&str>,
    args: &[String],
) -> Result<(), task::TaskError> {
    task::run(&task::TaskOptions {
        package,
        bin,
        profile,
        list,
        name,
        args,
    })
}

/// Resolve every `autumn new --with` name, exiting before the scaffold runs if
/// any of them cannot be installed (issue #1631, AC #6).
///
/// The whole point of doing this here is ordering: `autumn new` creates a
/// directory tree, and a project that exists but is missing the plugin the user
/// asked for is worse than no project at all.
///
/// `scaffold_autumn_web` is the `autumn-web` the scaffold will pin, or `None`
/// when that is not knowable yet. `autumn new`'s own template pins this CLI's
/// version, so the gate is exact there. A `--starter` brings its own manifest,
/// which does not exist until the starter is fetched — so only the half that
/// IS knowable (does this name resolve at all, and to what version) runs
/// before the write, and the compatibility answer comes from
/// `plugin::wire_scaffold_plugins` reading the starter's real manifest
/// afterwards.
#[allow(clippy::exit)]
pub fn resolve_scaffold_plugins(
    names: &[String],
    scaffold_autumn_web: Option<&str>,
) -> Vec<plugin::ScaffoldPlugin> {
    if names.is_empty() {
        return Vec::new();
    }
    let loaded = plugin::load_index().unwrap_or_else(|err| {
        eprintln!("autumn new: {err}");
        std::process::exit(1);
    });
    // The trust review runs before any file is written and before a refusal, so
    // a refused listing still shows its facts (#1625).
    let mut shown: Vec<String> = Vec::new();
    for name in names {
        let standing = plugin::standing(&loaded.index, name);
        let listed_name = match &standing {
            plugin::Standing::Listed(l) | plugin::Standing::Delisted(l) => l.name.clone(),
            plugin::Standing::Unlisted => name.clone(),
        };
        if !shown.contains(&listed_name) {
            println!("{}", plugin::render_trust(&listed_name, &standing));
            shown.push(listed_name);
        }
    }
    match plugin::preflight_scaffold_plugins(
        names,
        &loaded.index,
        scaffold_autumn_web,
        plugin::registry::latest_version,
    ) {
        Ok(plugins) => plugins,
        Err(err) => {
            eprintln!("autumn new: {err}");
            std::process::exit(1);
        }
    }
}

/// Wire the preflighted plugins into the project `autumn new` just created.
#[allow(clippy::exit)]
pub fn wire_scaffold_plugins_into(project_name: &str, plugins: &[plugin::ScaffoldPlugin]) {
    if plugins.is_empty() {
        return;
    }
    // Built the same way the scaffolders build it (`new::run` joins onto
    // `current_dir`), rather than leaning on the process CWD staying put.
    let root = std::env::current_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join(project_name);
    let code = plugin::wire_scaffold_plugins(&root, plugins);
    if code != 0 {
        std::process::exit(code);
    }
}

#[allow(clippy::exit)]
pub fn run_plugin_check_command(
    package: Option<&str>,
    bin: Option<&str>,
    plugin_name: &str,
    (prefix, intentional_root): (Option<&str>, &[String]),
    sensitive_route_args: &[String],
    format: &str,
    (deny_experimental, no_routes): (bool, bool),
) {
    let fmt = format.parse().unwrap_or_else(|e| {
        eprintln!("autumn plugin-check: {e}");
        std::process::exit(1);
    });

    let mut sensitive_routes: Vec<plugin_check::SensitiveRoute> = Vec::new();
    for arg in sensitive_route_args {
        if let Some((path, desc)) = arg.split_once(':') {
            sensitive_routes.push(plugin_check::SensitiveRoute {
                path_pattern: path.to_owned(),
                auth_mechanism: desc.to_owned(),
            });
        } else {
            eprintln!(
                "autumn plugin-check: invalid --sensitive-route '{arg}'; expected PATH:DESCRIPTION"
            );
            std::process::exit(1);
        }
    }

    plugin_check::run(&plugin_check::PluginCheckOptions {
        package,
        bin,
        plugin_name,
        expected_prefix: prefix,
        intentional_root_routes: intentional_root,
        sensitive_routes: &sensitive_routes,
        format: fmt,
        // Populated by `run` from the built binary's contract dump.
        contracts: &plugin_check::ContractDump::Absent,
        deny_experimental,
        no_routes,
    });
}

#[allow(clippy::exit)]
pub fn run_deprecations_check(package: Option<&str>, bin: Option<&str>) {
    routes::compile_binary(package, bin).or_exit();
    let binary = routes::find_binary(package, bin).or_exit();

    let mut command = std::process::Command::new(&binary);
    command.env(routes::DUMP_ENV, "1");
    routes::clear_other_dump_modes(&mut command, routes::DUMP_ENV);
    let output = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .output()
        .unwrap_or_else(|e| {
            eprintln!("\u{2717} Failed to run {}: {e}", binary.display());
            std::process::exit(1);
        });

    if !output.status.success() {
        eprintln!(
            "\u{2717} Binary exited with status {} while dumping routes",
            output.status
        );
        std::process::exit(output.status.code().unwrap_or(1));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let routes: Vec<routes::RouteInfo> = serde_json::from_str(&stdout).unwrap_or_else(|e| {
        eprintln!("\u{2717} Failed to parse route listing JSON: {e}");
        eprintln!("Raw output: {stdout}");
        std::process::exit(1);
    });

    let mut sunsetted_routes = Vec::new();
    let mut opted_out_routes = Vec::new();
    for route in &routes {
        if route.status.as_deref() == Some("sunset") {
            if route.sunset_opt_out == Some(true) {
                opted_out_routes.push(route);
            } else {
                sunsetted_routes.push(route);
            }
        }
    }

    let failed = !opted_out_routes.is_empty() || !sunsetted_routes.is_empty();

    if !opted_out_routes.is_empty() {
        eprintln!(
            "\u{2717} Found {} active past-sunset route(s) (opted out):",
            opted_out_routes.len()
        );
        for route in &opted_out_routes {
            eprintln!(
                "  {} {} (handler: {}, version: {})",
                route.method,
                route.path,
                route.handler,
                route.api_version.as_deref().unwrap_or("-")
            );
        }
    }

    if !sunsetted_routes.is_empty() {
        eprintln!(
            "\u{2717} Found {} inactive past-sunset route(s) (returning 410 Gone):",
            sunsetted_routes.len()
        );
        for route in &sunsetted_routes {
            eprintln!(
                "  {} {} (handler: {}, version: {})",
                route.method,
                route.path,
                route.handler,
                route.api_version.as_deref().unwrap_or("-")
            );
        }
    }

    if failed {
        std::process::exit(1);
    }
    println!("\u{2705} No past-sunset routes detected.");
}

pub fn run_routes_command(
    package: Option<&str>,
    bin: Option<&str>,
    format: &str,
    prefix: Option<&str>,
    filter: Option<&str>,
    method: &[String],
    user_only: bool,
) -> Result<(), exit::Exit> {
    let fmt = format
        .parse()
        .map_err(|e| exit::Exit::failure(format!("autumn routes: {e}")))?;
    // Positional prefix takes precedence over --filter when both are given.
    let effective_filter = prefix.or(filter);
    routes::run(&routes::RoutesOptions {
        package,
        bin,
        format: fmt,
        filter: effective_filter,
        methods: method,
        user_only,
    })?;
    Ok(())
}

#[allow(clippy::exit)]
pub fn run_release_command(cmd: ReleaseCommands) {
    match cmd {
        ReleaseCommands::Init {
            force,
            target,
            split_workers,
            roles,
        } => {
            let t = target.as_deref().map_or(release::Target::Default, |s| {
                s.parse().unwrap_or_else(|e| {
                    eprintln!("autumn release init: {e}");
                    std::process::exit(1);
                })
            });
            release::run(release::ReleaseAction::Init {
                force,
                target: t,
                split_workers,
                roles,
            });
        }
    }
}

/// Map a `deploy` subcommand onto the (action, options) pair `deploy::run` takes.
///
/// [`deploy::DeployAction`] stays a fieldless `Copy` enum and the flags travel
/// beside it in [`deploy::DeployOptions`] (issue #1621, §3.1), so adding a flag
/// never ripples through the action enum or its call sites. Every construction here
/// spreads `..Default::default()` for the same reason.
#[allow(clippy::exit)]
pub fn run_deploy_command(cmd: &DeployCommands) {
    let (action, options) = match cmd {
        DeployCommands::Check => (
            deploy::DeployAction::Check,
            deploy::DeployOptions::default(),
        ),
        DeployCommands::Plan => (deploy::DeployAction::Plan, deploy::DeployOptions::default()),
        DeployCommands::Rollback { only } => (
            deploy::DeployAction::Rollback,
            deploy::DeployOptions {
                only: only.clone(),
                ..deploy::DeployOptions::default()
            },
        ),
        DeployCommands::Up {
            only,
            no_rollback,
            bake_secs,
        } => (
            deploy::DeployAction::Up,
            deploy::DeployOptions {
                only: only.clone(),
                no_rollback: *no_rollback,
                bake_secs: *bake_secs,
                ..deploy::DeployOptions::default()
            },
        ),
        DeployCommands::Status { json, strict } => (
            deploy::DeployAction::Status,
            deploy::DeployOptions {
                json: *json,
                strict: *strict,
                ..deploy::DeployOptions::default()
            },
        ),
        DeployCommands::Maintenance(cmd) => match cmd {
            DeployMaintenanceCommands::On {
                message,
                allow_ips,
                readonly,
                bypass_header,
            } => {
                // Same parse (and same failure behavior) as the local
                // `autumn maintenance on`, so the two surfaces reject a malformed
                // NAME:VALUE identically.
                let parsed_bypass = bypass_header.as_deref().map(|s| {
                    maintenance::parse_bypass_header(s).map_or_else(
                        |e| {
                            eprintln!("autumn deploy maintenance on: {e}");
                            std::process::exit(1);
                        },
                        |(name, value)| (name.to_owned(), value.to_owned()),
                    )
                });
                (
                    deploy::DeployAction::MaintenanceOn,
                    deploy::DeployOptions {
                        maintenance: Some(deploy::MaintenanceOnArgs {
                            message: message.clone(),
                            allow_ips: allow_ips.clone(),
                            readonly: *readonly,
                            bypass_header: parsed_bypass,
                        }),
                        ..deploy::DeployOptions::default()
                    },
                )
            }
            DeployMaintenanceCommands::Off => (
                deploy::DeployAction::MaintenanceOff,
                deploy::DeployOptions::default(),
            ),
        },
    };
    if let Err(e) = deploy::run(action, &options) {
        eprintln!("autumn deploy: {e}");
        std::process::exit(1);
    }
}

#[allow(clippy::too_many_lines)]
/// Whether a [`GenerateCommands`] invocation should apply its plan forward
/// (`autumn generate`) or in reverse (`autumn destroy`, issue #1048). Both
/// subcommands share the same argument parsing and plan-building code —
/// `destroy` recomputes the identical [`generate::emit::Plan`] a matching
/// `generate` call would have built, then interprets it in reverse.
///
/// [`GenerateCommands`]: super::generate_args::GenerateCommands
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyMode {
    Generate,
    Destroy,
}

/// Resolve the current working directory, or print an error and exit(1).
#[allow(clippy::exit)]
pub fn resolve_cwd() -> std::path::PathBuf {
    std::env::current_dir().unwrap_or_else(|e| {
        eprintln!("Error: cannot determine current directory: {e}");
        std::process::exit(1);
    })
}

/// Execute or revert `plan` depending on `mode`, printing `Error: ...` and
/// exiting non-zero on failure — the shared tail every `generate`/`destroy`
/// subcommand arm ends with.
#[allow(clippy::exit)]
pub fn apply_plan(
    plan: Result<generate::emit::Plan, generate::GenerateError>,
    flags: generate::Flags,
    mode: ApplyMode,
) {
    let result = plan.and_then(|p| run_plan(p, flags, mode));
    if let Err(e) = result {
        eprintln!("Error: {e}");
        std::process::exit(1);
    }
}

/// Execute or revert `plan`, as the sole resource of this invocation.
///
/// Each `generate`/`destroy` process applies one plan, so the claim is true
/// here. It lets `destroy` sweep files the templates no longer name (issue
/// #2557).
pub fn run_plan(
    mut plan: generate::emit::Plan,
    flags: generate::Flags,
    mode: ApplyMode,
) -> Result<(), generate::GenerateError> {
    plan.claim_sole_resource();
    match mode {
        ApplyMode::Generate => plan.execute(flags),
        ApplyMode::Destroy => plan.revert(flags),
    }
}

/// Run one `autumn graph` subcommand.
pub fn run_graph(command: GraphSubcommands) -> Result<(), graph::GraphError> {
    let (query, args) = match command {
        GraphSubcommands::Show(args) => (graph::Query::Show, args),
        GraphSubcommands::Touches { name, args } => (graph::Query::Touches(name), args),
        GraphSubcommands::Impact { name, args } => (graph::Query::Impact(name), args),
        GraphSubcommands::CheckBoundaries(args) => {
            boundaries::run(&boundaries::CheckBoundariesOptions {
                config: &args.config,
                graph: args.graph.as_deref(),
                baseline: args.baseline.as_deref(),
                update_baseline: args.update_baseline,
                json: args.json,
                build: graph::BuildTarget {
                    package: args.package.as_deref(),
                    bin: args.bin.as_deref(),
                    features: routes::CargoFeatures {
                        features: args.features,
                        all: args.all_features,
                        no_default: args.no_default_features,
                    },
                    release: args.release,
                },
            });
            return Ok(());
        }
    };
    let features = routes::CargoFeatures {
        features: args.features,
        all: args.all_features,
        no_default: args.no_default_features,
    };
    graph::run(&graph::GraphOptions {
        query,
        package: args.package.as_deref(),
        bin: args.bin.as_deref(),
        manifest: args.manifest.as_deref(),
        json: args.json,
        check: args.check.as_deref(),
        features,
        release: args.release,
    })
}

/// The value of `result`, or print its error and exit with status 1.
#[allow(clippy::exit)]
pub fn or_exit<T>(result: Result<T, String>) -> T {
    result.unwrap_or_else(|err| {
        eprintln!("error: {err}");
        std::process::exit(1);
    })
}
