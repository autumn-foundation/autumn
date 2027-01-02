//! Runs one parsed command.

use crate::{
    a11y, aeo, agents, alert, assets, build, cache_audit, canary, canary_verdict, capacity,
    capacity_driver, capsule, check, cold_start_driver, config, console, contracts, credentials,
    data, data_flow, db, db_pull, dev, dev_loop_bench, doctor, drain, edge, edge_bundle, exit,
    experiments, export, flags, fleet, generate, graph, i18n, iroh, jobs, latency_driver,
    lifecycle, load_shed, logs_triage, maintenance, migrate, monitor, new, openapi,
    overload_driver, patch_check, plugin, plugin_sandbox, posture, retention, routes, routes_audit,
    sbom, scaling_driver, schedule, schema, schema_org, search, seed, serve, service, setup, shard,
    slo, starters, test_cmd, token, upgrade, webhook,
};

use super::api_args::{ContractsSubcommands, OpenApiSubcommands};
use super::audit_args::{CheckSubcommands, PostureSubcommands, RoutesSubcommands};
use super::commands::{Commands, UpgradeArgs};
use super::data_args::{DataCommands, run_data_capsule};
use super::db_args::{DbCommands, OffsiteCommands};
use super::edge_args::{CapsuleCommands, EdgeCommands, JobsSubcommands};
use super::fleet_args::ShardSubcommand;
use super::migrate_args::MigrateCommands;
use super::ops_args::{
    AlertCommands, CanaryCommands, DrainCommands, LoadShedCommands, LogsCommands,
    MaintenanceCommands, ScheduleCommands, SloCommands,
};
use super::plugin_args::{PluginSubcommands, run_plugin_index};
use super::project_args::{AssetsCommands, ConfigCommands, CredentialsCommands};
use super::run_generate::run_generate_command;
use super::run_helpers::{
    ApplyMode, db_retention_mode, or_fail, resolve_scaffold_plugins, run_deploy_command,
    run_deprecations_check, run_graph, run_plugin_check_command, run_release_command,
    run_replay_command, run_routes_command, run_task_command, wire_scaffold_plugins_into,
};
use super::serve_args::{ServeCommands, normalize_pin};
use super::site_args::{
    A11ySubcommands, AeoSubcommands, AgentsSubcommands, CacheSubcommands, I18nSubcommands,
    LifecycleSubcommands, SchemaOrgSubcommands, SearchSubcommands,
};
use super::webhook_flag_args::{
    ExperimentsCommands, FlagsCommands, TokenCommands, WebhookCommands,
};

/// Run one command. A failed command returns how the process ends, and
/// `main` ends it.
#[allow(clippy::too_many_lines)]
pub fn run_command(command: Commands) -> Result<(), exit::Exit> {
    match command {
        Commands::Build {
            debug,
            package,
            bin,
            embed,
            features,
            edge,
            auditable,
        } => build::run(&build::BuildOptions {
            profile: build::BuildProfile::from_debug_flag(debug),
            embed,
            edge: build::EdgeRequest::from_flag(edge),
            package: package.as_deref(),
            bin: bin.as_deref(),
            features: features.as_deref(),
            auditable,
        })?,
        Commands::Dev {
            package,
            show_config,
            ui,
            with_ui,
        } => dev::run(
            package.as_deref(),
            show_config,
            dev::ui::UiMode::from_flags(ui, with_ui),
        )?,
        Commands::Serve {
            action,
            daemon,
            release,
            bundled_pg,
            package,
            role,
            pin,
        } => {
            // The service journeys are their own command family: they build
            // and register rather than start, so they never reach `serve::run`.
            let service_action = action.as_ref().and_then(ServeCommands::service_action);
            let lifecycle = action.as_ref().and_then(ServeCommands::lifecycle_action);
            let opts = serve::ServeOptions {
                package,
                // --bundled-pg implies --daemon, and a service always hosts one.
                daemon: daemon || bundled_pg || service_action.is_some(),
                release,
                bundled_pg,
                // Normal start: the child inherits this shell's env. Only
                // `restart` sets this, to restore a lost profile.
                profile: None,
                // Forwarded to the app binary via `AUTUMN_ROLE`. `None` lets
                // the child pick its default (combined) or read its own env.
                role,
                // Forwarded via `AUTUMN_JOBS__PIN` (#1623).
                pin: normalize_pin(&pin),
            };
            if let Some(service_action) = service_action {
                return exit::Exit::check(service::run(service_action, &opts));
            }
            serve::run(lifecycle, &opts)?;
        }
        Commands::Schema { action } => schema::run(action)?,
        Commands::Migrate {
            action,
            with_maintenance,
            shard,
            control_only,
            profile,
            wait,
        } => {
            // `new` and `check-collisions` touch only files and git, so they run before the
            // database target is resolved.
            match &action {
                Some(MigrateCommands::New { name }) => {
                    migrate::versions::run_new(name)?;
                    return Ok(());
                }
                Some(MigrateCommands::CheckCollisions) => {
                    migrate::versions::run_check_collisions()?;
                    return Ok(());
                }
                _ => {}
            }
            let action = action.map_or(migrate::MigrateAction::Run, MigrateCommands::into_action);
            let target = match (shard, control_only) {
                (Some(name), _) => migrate::MigrateTarget::Shard(name),
                (None, true) => migrate::MigrateTarget::ControlOnly,
                (None, false) => migrate::MigrateTarget::All,
            };
            migrate::run(&action, with_maintenance, &target, profile.as_deref(), wait)?;
        }
        Commands::Db(cmd) => match cmd {
            DbCommands::Pull {
                tables,
                profile,
                with_repository,
                dry_run,
                force,
            } => db_pull::run(&db_pull::PullArgs {
                profile,
                tables,
                with_repository,
                dry_run,
                force,
            })?,
            DbCommands::Backup {
                profile,
                dir,
                format,
                keep,
                shard,
                control_only,
                upload,
            } => {
                let format = db::backup::BackupFormat::parse(&format)
                    .map_err(|e| exit::Exit::failure(format!("\u{2717} {e}")).with_code(2))?;
                let target = match (shard, control_only) {
                    (Some(name), _) => db::backup::TargetSelector::Shard(name),
                    (None, true) => db::backup::TargetSelector::ControlOnly,
                    (None, false) => db::backup::TargetSelector::All,
                };
                db::backup::run_backup(&db::backup::BackupArgs {
                    profile,
                    dir,
                    format,
                    keep,
                    target,
                    upload,
                })?;
            }
            DbCommands::Restore {
                artifact,
                profile,
                force,
                shard,
                offsite,
            } => db::backup::run_restore(&db::backup::RestoreArgs {
                artifact,
                profile,
                force,
                shard,
                offsite,
            })?,
            DbCommands::Scrub {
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
            } => db::scrub::run(&db::scrub::ScrubArgs {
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
            })?,
            DbCommands::Retention {
                package,
                bin,
                profile,
                dataset,
                dry_run,
                purge,
                force,
                json,
            } => db::retention::run(&db::retention::RetentionOptions {
                package: package.as_deref(),
                bin: bin.as_deref(),
                profile: &profile,
                mode: db_retention_mode(dry_run, purge),
                dataset: dataset.as_deref(),
                force,
                json,
            })?,
            DbCommands::Offsite(OffsiteCommands::List { profile }) => {
                db::backup::run_offsite_list(profile.as_deref())?;
            }
            DbCommands::Replica(cmd) => db::replica::run(&cmd.into_command())?,
            DbCommands::Grants {
                profile,
                config,
                apply,
                json,
            } => db::grants::run(&db::grants::GrantsArgs {
                profile,
                config,
                apply,
                json,
            })?,
            other => {
                let (command, profile) = other.into_command();
                db::run(&command, profile.as_deref())?;
            }
        },
        Commands::Test { reset, cargo_args } => test_cmd::run(reset, &cargo_args)?,
        Commands::Fleet(cmd) => fleet::run(&cmd.into_command())?,
        Commands::Shard(cmd) => match cmd.command {
            ShardSubcommand::MoveSlot {
                from,
                to,
                table,
                key_column,
                id_column,
                tenants,
                confirm,
                profile,
            } => shard::run_move_slot(&shard::MoveSlotArgs {
                from,
                to,
                table,
                key_column,
                id_column,
                tenants,
                confirm,
                profile,
            })?,
        },
        Commands::Maintenance(cmd) => match cmd {
            MaintenanceCommands::On {
                message,
                allow_ips,
                readonly,
                bypass_header,
            } => {
                let parsed_bypass = bypass_header
                    .as_deref()
                    .map(maintenance::parse_bypass_header)
                    .transpose()
                    .map_err(|e| exit::Exit::failure(format!("autumn maintenance on: {e}")))?;
                maintenance::run_on(&maintenance::MaintenanceOnOptions {
                    message: message.as_deref(),
                    allow_ips: &allow_ips,
                    readonly,
                    bypass_header: parsed_bypass,
                    flag_file: None,
                })?;
            }
            MaintenanceCommands::Off => {
                maintenance::run_off(None)?;
            }
            MaintenanceCommands::Plan {
                log,
                window,
                readonly,
                top,
            } => maintenance::plan::run(&log, window, readonly, top)?,
        },
        Commands::Canary(cmd) => match cmd {
            CanaryCommands::Rollback { reason, by } => {
                canary::run_rollback(&canary::RollbackOptions {
                    reason: reason.as_deref(),
                    requested_by: by.as_deref(),
                    flag_file: None,
                })?;
            }
            CanaryCommands::Promote => canary::run_promote(None)?,
            CanaryCommands::Status => canary::run_status(None)?,
            CanaryCommands::Verdict {
                baseline,
                candidate,
                significance,
                accuracy,
                rollback,
                by_route,
                min_requests,
                max_routes,
                errors,
                log_families,
            } => {
                let code = canary_verdict::run(&canary_verdict::VerdictOptions {
                    baseline: &baseline,
                    candidate: &candidate,
                    significance,
                    accuracy,
                    rollback,
                    flag_file: None,
                    by_route,
                    min_requests,
                    max_routes,
                    errors,
                    log_families,
                });
                if code != 0 {
                    return Err(exit::Exit::silent(code));
                }
            }
            CanaryCommands::Watch {
                baseline,
                candidate,
                significance,
                slow_quantile,
                accuracy,
                max_requests,
                warmup,
                rollback,
            } => {
                let code = canary_verdict::watch::run(&canary_verdict::watch::WatchOptions {
                    baseline: &baseline,
                    candidate: &candidate,
                    significance,
                    slow_quantile,
                    accuracy,
                    max_requests,
                    warmup,
                    rollback,
                    flag_file: None,
                });
                if code != 0 {
                    return Err(exit::Exit::silent(code));
                }
            }
        },
        Commands::LoadShed(LoadShedCommands::Replay { log, limit }) => {
            load_shed::run(&log, limit.map(std::num::NonZeroUsize::get))?;
        }
        Commands::Drain(DrainCommands::Replay {
            log,
            kill_after,
            timeout,
        }) => {
            drain::run(&log, timeout, kill_after.map(std::num::NonZeroU64::get))?;
        }
        Commands::Schedule(ScheduleCommands::Forecast(args)) => {
            schedule::run(&schedule::ForecastOptions {
                graph: args.graph.as_deref(),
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
                from: args.from,
                days: args.days,
            })?;
        }
        Commands::Logs(LogsCommands::Triage {
            log,
            baseline,
            level,
            similarity,
            top,
            max_templates,
        }) => {
            let code = logs_triage::run(&logs_triage::TriageOptions {
                log,
                baseline,
                min_level: level,
                similarity,
                top,
                max_templates,
            });
            if code != 0 {
                return Err(exit::Exit::silent(code));
            }
        }
        Commands::Monitor {
            url,
            interval,
            iroh,
        } => monitor::run(&or_fail(iroh::local_url(&url, &iroh))?, interval),
        Commands::Export { url, output, iroh } => {
            export::run(&or_fail(iroh::local_url(&url, &iroh))?, &url, &output)?;
        }
        Commands::Iroh(command) => or_fail(iroh::run(command))?,
        Commands::Data(DataCommands::Export {
            model,
            url,
            out,
            search,
            cookie,
        }) => data::run_export(
            &model,
            &url,
            out.as_deref(),
            search.as_deref(),
            cookie.as_deref(),
        )?,
        Commands::Data(DataCommands::Import {
            model,
            url,
            input,
            dry_run,
            upsert_by,
            cookie,
        }) => data::run_import(
            &model,
            &url,
            &input,
            dry_run,
            upsert_by.as_deref(),
            cookie.as_deref(),
        )?,
        Commands::Data(DataCommands::Capsule(command)) => run_data_capsule(command)?,
        Commands::New {
            name,
            starter,
            starter_ref,
            list_starters,
            yes,
            with_i18n,
            with_seed,
            daemon,
            bundled_pg,
            api,
            ui,
            with,
        } => {
            if list_starters {
                starters::print_list();
                return Ok(());
            }
            let Some(name) = name else {
                return Err(exit::Exit::failure(
                    "Error: a project name is required (e.g. `autumn new my-app`), \
                     unless --list-starters is given",
                ));
            };
            if let Some(starter) = starter {
                // A starter brings a complete composition; the base-project
                // scaffolding toggles do not apply.
                if with_i18n || with_seed || daemon || bundled_pg || api || ui {
                    return Err(exit::Exit::failure(
                        "Error: --starter cannot be combined with --with-i18n, \
                         --with-seed, --daemon, --bundled-pg, --api, or --ui (a \
                         starter brings its own composition)",
                    ));
                }
                // Every `--with` name is resolved and version-checked before the scaffold
                // writes a byte, so a typo or an incompatible plugin never leaves a
                // half-built project behind.
                let plugins = resolve_scaffold_plugins(&with, None)?;
                starters::run(
                    &name,
                    &starter,
                    starter_ref.as_deref(),
                    yes,
                    generate::Flags::default(),
                )?;
                wire_scaffold_plugins_into(&name, &plugins)?;
            } else {
                let opts = new::GenerateOptions {
                    with_i18n,
                    with_seed,
                    // --bundled-pg is a daemon flavor that keeps the database.
                    with_daemon: daemon || bundled_pg,
                    with_bundled_pg: bundled_pg,
                    with_api: api,
                    with_ui: ui,
                };
                // Before the preflight: it queries the network, and a
                // contradictory request must fail first.
                new::check_with_plugins(opts, with.len())
                    .map_err(|err| exit::Exit::failure(format!("Error: {err}")))?;
                let plugins = resolve_scaffold_plugins(&with, Some(plugin::first_party_version()))?;
                new::run(&name, opts)?;
                wire_scaffold_plugins_into(&name, &plugins)?;
            }
        }

        Commands::Webhook(WebhookCommands::Sim {
            provider,
            url,
            secret,
            payload,
            event,
        }) => webhook::run_sim(&provider, &url, &secret, &payload, event.as_deref())?,
        Commands::Alert(AlertCommands::Test { channel }) => alert::run_test(channel.as_deref())?,
        Commands::Slo(SloCommands::Generate(args)) => slo::run_generate(&slo::GenerateArgs {
            out_dir: args.out_dir,
            app: args.app,
            selector: args.selector,
            prometheus_url: args.prometheus_url,
            rule_labels: args.rule_label,
            check: args.check,
        })?,
        Commands::Slo(SloCommands::Check { log }) => {
            let code = slo::check::run(&log);
            if code != 0 {
                return Err(exit::Exit::silent(code));
            }
        }
        Commands::Slo(SloCommands::Replay { log }) => {
            let code = slo::replay::run(&log);
            if code != 0 {
                return Err(exit::Exit::silent(code));
            }
        }
        Commands::Slo(SloCommands::Suggest { log, routes }) => {
            let code = slo::suggest::run(&log, routes);
            if code != 0 {
                return Err(exit::Exit::silent(code));
            }
        }
        Commands::Console {
            profile,
            package,
            force,
            scaffold_only,
            repl,
        } => console::run(
            &profile,
            package.as_deref(),
            console::ConsoleFlags {
                force,
                scaffold_only,
                repl,
            },
        )?,
        Commands::Seed {
            profile,
            package,
            count,
            model,
            yes_i_mean_prod,
        } => seed::run(
            &profile,
            package.as_deref(),
            count,
            model.as_deref(),
            yes_i_mean_prod,
        )?,
        Commands::Edge { command } => match command {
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
            } => edge::serve(&edge::ServeOptions {
                capsule: &capsule,
                origin: &origin,
                listen: &listen,
                kv: kv.as_deref(),
                probe_path: &probe_path,
                no_probe,
                response_headers: &response_headers,
                trusted_proxies: &trusted_proxies,
                quiet,
            })?,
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
            } => edge_bundle::run(&edge_bundle::BundleOptions {
                target,
                capsule: &capsule,
                origin: origin.as_deref(),
                out: &out,
                name: name.as_deref(),
                response_headers: &response_headers,
                probe_path: &probe_path,
                no_probe,
                store,
                shard,
                base_domain: base_domain.as_deref(),
                identity,
                session_cookie: session_cookie.as_deref(),
            })?,
            EdgeCommands::Ttfb {
                edge: edge_url,
                origin,
                paths,
                rounds,
                min_reduction,
                divergence_only,
            } => edge::ttfb(&edge::TtfbOptions {
                edge: &edge_url,
                origin: &origin,
                paths: &paths,
                rounds,
                min_reduction,
                divergence_only,
            })?,
        },
        Commands::Capsule { command } => match command {
            CapsuleCommands::Test {
                capsule: path,
                name,
                tests_dir,
                force,
            } => capsule::generate(&capsule::GenerateOptions {
                capsule: &path,
                name: name.as_deref(),
                tests_dir: &tests_dir,
                force,
            })?,
            CapsuleCommands::Verify { dir, check_only } => {
                capsule::verify(&capsule::VerifyOptions {
                    dir: &dir,
                    check_only,
                })?;
            }
        },
        Commands::Replay {
            capsule,
            package,
            bin,
            profile,
            release,
            debug,
            features,
            no_default_features,
        } => run_replay_command(
            &capsule,
            package.as_deref(),
            bin.as_deref(),
            profile.as_deref(),
            match (release, debug) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            },
            features.as_deref(),
            no_default_features,
        )?,
        Commands::Task {
            package,
            bin,
            profile,
            list,
            name,
            args,
        } => run_task_command(
            package.as_deref(),
            bin.as_deref(),
            &profile,
            list,
            name.as_deref(),
            &args,
        )?,
        Commands::Retention {
            package,
            bin,
            profile,
            dry_run,
            model,
        } => retention::run(&retention::RetentionOptions {
            package: package.as_deref(),
            bin: bin.as_deref(),
            profile: &profile,
            dry_run,
            model: model.as_deref(),
        })?,
        Commands::Setup { force } => setup::run(force)?,
        Commands::Sbom {
            manifest_path,
            output,
            verify,
            binary,
            locked,
            all_features,
            features,
            no_default_features,
            filter_platform,
            expect_version,
        } => sbom::run(&sbom::SbomOptions {
            manifest_path,
            output,
            verify,
            binary,
            locked,
            all_features,
            features,
            no_default_features,
            filter_platform,
            expect_version,
        })?,
        Commands::Assets { action } => match action {
            AssetsCommands::Add { spec, url } => assets::run_add(&spec, url.as_deref())?,
            AssetsCommands::List => assets::run_list()?,
            AssetsCommands::Update { name } => assets::run_update(name.as_deref())?,
            AssetsCommands::Verify => {
                let manifest_path = std::path::PathBuf::from(assets::VENDOR_MANIFEST_PATH);
                let static_dir = std::path::PathBuf::from("static");
                assets::run_verify(&manifest_path, &static_dir)?;
            }
        },
        Commands::Aeo(AeoSubcommands::Dns {
            base_url,
            mcp_path,
            ttl,
            profile,
        }) => aeo::dns(base_url, mcp_path.as_deref(), ttl, profile.as_deref())?,
        Commands::SchemaOrg(sub) => match sub {
            SchemaOrgSubcommands::List { format } => schema_org::run_list(format),
            SchemaOrgSubcommands::Show { name, all, format } => {
                schema_org::run_show(&name, all, format)?;
            }
            SchemaOrgSubcommands::Audit {
                targets,
                strict,
                format,
            } => schema_org::audit::run(&targets, strict, format)?,
        },
        Commands::Agents(AgentsSubcommands::Manifest(args)) => {
            let features = routes::CargoFeatures {
                features: args.features,
                all: args.all_features,
                no_default: args.no_default_features,
            };
            agents::run(&agents::AgentsManifestOptions {
                package: args.package.as_deref(),
                bin: args.bin.as_deref(),
                manifest: args.manifest.as_deref(),
                json: args.json,
                check: args.check.as_deref(),
                allow_ungoverned: args.allow_ungoverned,
                allow_unaudited: args.allow_unaudited,
                features,
                release: args.release,
            })?;
        }
        Commands::Cache(CacheSubcommands::Audit(args)) => {
            let features = routes::CargoFeatures {
                features: args.features,
                all: args.all_features,
                no_default: args.no_default_features,
            };
            cache_audit::run(&cache_audit::CacheAuditOptions {
                package: args.package.as_deref(),
                bin: args.bin.as_deref(),
                manifest: args.manifest.as_deref(),
                json: args.json,
                strict: args.strict,
                features,
                profile: routes::CargoProfile {
                    release: args.release,
                    profile: args.profile,
                },
            })?;
        }
        Commands::Openapi(OpenApiSubcommands::Export(args)) => {
            let features = routes::CargoFeatures {
                features: args.features,
                all: args.all_features,
                no_default: args.no_default_features,
            };
            openapi::run(&openapi::ExportOptions {
                package: args.package.as_deref(),
                bin: args.bin.as_deref(),
                out: args.out.as_deref(),
                check: args.check.as_deref(),
                strict: args.strict,
                features,
                release: args.release,
            })?;
        }
        Commands::Graph(command) => run_graph(command)?,
        Commands::Contracts(ContractsSubcommands::Export {
            out,
            from,
            proto,
            pass,
        }) => {
            contracts::run_export(&contracts::ExportOptions {
                out,
                from,
                pass: pass.into_pass(),
                avro: proto.to_avro(),
                proto: proto.into_proto(),
            })?;
        }
        Commands::Contracts(ContractsSubcommands::Check {
            against,
            current,
            order,
            allow_http,
            pass,
        }) => {
            contracts::run_check(&contracts::CheckOptions {
                against,
                current,
                order,
                allow_http,
                pass: pass.into_pass(),
            })?;
        }
        Commands::DataFlow(args) => {
            let features = routes::CargoFeatures {
                features: args.features,
                all: args.all_features,
                no_default: args.no_default_features,
            };
            data_flow::run(&data_flow::DataFlowOptions {
                package: args.package.as_deref(),
                bin: args.bin.as_deref(),
                manifest: args.manifest.as_deref(),
                json: args.json,
                check: args.check.as_deref(),
                features,
                release: args.release,
            })?;
        }
        Commands::Calibrate {
            package,
            bin,
            contract,
            check,
            profile,
            features,
            all_features,
            no_default_features,
            targets,
            seed,
            concurrency,
            rung_ms,
            warmup_ms,
            runs,
            tolerance_rps,
            tolerance_p99,
            json,
        } => {
            let exit_code = capacity_driver::run(&capacity_driver::CalibrateOptions {
                package: package.as_deref(),
                bin: bin.as_deref(),
                contract_path: &contract,
                check,
                profile,
                named_features: !features.is_empty() || all_features || no_default_features,
                features: routes::CargoFeatures {
                    features,
                    all: all_features,
                    no_default: no_default_features,
                },
                targets,
                seed,
                concurrency,
                rung_ms,
                warmup_ms,
                runs,
                tolerances: capacity::Tolerances {
                    rps: tolerance_rps,
                    p99: tolerance_p99,
                },
                json,
            });
            exit::Exit::check(exit_code)?;
        }
        Commands::Routes {
            package,
            bin,
            format,
            prefix,
            filter,
            method,
            user_only,
            command,
        } => match command {
            Some(RoutesSubcommands::Audit(args)) => {
                // Fall back to the parent `routes` target flags so both
                // `autumn routes -p blog audit` and `autumn routes audit -p blog`
                // select the same binary in multi-target workspaces.
                let package = args.package.or(package);
                let bin = args.bin.or(bin);
                routes_audit::run(&routes_audit::AuditOptions {
                    package: package.as_deref(),
                    bin: bin.as_deref(),
                    manifest: args.manifest.as_deref(),
                    json: args.json,
                    strict: args.strict,
                    features: routes::CargoFeatures {
                        features: args.features,
                        all: args.all_features,
                        no_default: args.no_default_features,
                    },
                    profile: routes::CargoProfile {
                        release: args.release,
                        profile: args.profile,
                    },
                })?;
            }
            Some(RoutesSubcommands::Usage(args)) => {
                let package = args.package.or(package);
                let bin = args.bin.or(bin);
                let code = routes::usage::run(&routes::usage::UsageOptions {
                    package: package.as_deref(),
                    bin: bin.as_deref(),
                    features: routes::CargoFeatures {
                        features: args.features,
                        all: args.all_features,
                        no_default: args.no_default_features,
                    },
                    profile: routes::CargoProfile {
                        release: args.release,
                        profile: args.profile,
                    },
                    log: &args.log,
                    routes: args.routes.as_deref(),
                    old_routes: args.old_routes.as_deref(),
                    ignore: &args.ignore,
                })?;
                return exit::Exit::check(code);
            }
            Some(RoutesSubcommands::Posture(command)) => {
                let code = match &command {
                    PostureSubcommands::Diff {
                        base,
                        head,
                        format,
                        output,
                        ack,
                        ack_file,
                        ack_dir,
                        allow_missing_base,
                    } => posture::run_diff(&posture::DiffOptions {
                        base,
                        head,
                        format,
                        output: output.as_deref(),
                        acks: ack,
                        ack_file: ack_file.as_deref(),
                        ack_dir: ack_dir.as_deref(),
                        allow_missing_base: *allow_missing_base,
                    }),
                    PostureSubcommands::Digest { manifest, format } => {
                        posture::run_digest(manifest, format)
                    }
                    PostureSubcommands::Verify {
                        manifest,
                        expect_digest,
                        repo,
                        skip_signature,
                    } => posture::run_verify(&posture::verify::VerifyOptions {
                        manifest,
                        expect_digest: expect_digest.as_deref(),
                        repo: repo.as_deref(),
                        skip_signature: *skip_signature,
                    }),
                };
                return exit::Exit::check(code);
            }
            None => run_routes_command(
                package.as_deref(),
                bin.as_deref(),
                &format,
                prefix.as_deref(),
                filter.as_deref(),
                &method,
                user_only,
            )?,
        },
        Commands::Release(cmd) => run_release_command(cmd)?,
        Commands::Deploy(cmd) => run_deploy_command(&cmd)?,
        Commands::Token(cmd) => match cmd {
            TokenCommands::Issue {
                principal_id,
                name,
                scope,
                expires_at,
            } => token::run_issue(&principal_id, &name, &scope, expires_at.as_deref())?,
            TokenCommands::List { principal_id } => token::run_list(&principal_id)?,
            TokenCommands::Rotate { raw_token } => token::run_rotate(&raw_token)?,
            TokenCommands::Revoke { raw_token } => token::run_revoke(&raw_token)?,
        },
        Commands::Check {
            a11y,
            url,
            html,
            critical_only,
            config,
            subcommand,
        } => {
            if let Some(sub) = subcommand {
                match sub {
                    CheckSubcommands::Deprecations { package, bin } => {
                        run_deprecations_check(package.as_deref(), bin.as_deref())?;
                    }
                    CheckSubcommands::Patch { path } => {
                        return exit::Exit::check(patch_check::run(std::path::Path::new(&path)));
                    }
                }
            } else if config {
                match check::run_config_check() {
                    Ok(()) => {
                        println!(
                            "Configuration check passed: all keys in autumn.toml and profile configurations are valid."
                        );
                    }
                    Err(e) => {
                        return Err(exit::Exit::failure(format!(
                            "Configuration check failed:\n{e}"
                        )));
                    }
                }
            } else if a11y {
                let opts = check::A11yCheckOptions {
                    url: url.clone(),
                    html,
                };
                let label = url.as_deref().unwrap_or("<inline>");
                match check::run_a11y_check(&opts) {
                    Ok(violations) => {
                        if check::print_report(&violations, label, critical_only) {
                            return Err(exit::Exit::silent(1));
                        }
                    }
                    Err(e) => {
                        return Err(exit::Exit::failure(format!("autumn check --a11y: {e}")));
                    }
                }
            } else {
                return Err(exit::Exit::failure(
                    "autumn check: specify at least one check flag (e.g. --a11y, --config) or a subcommand (e.g. deprecations)",
                ));
            }
        }
        Commands::Upgrade(UpgradeArgs {
            path,
            from,
            to,
            apply,
            json,
            list_migrations,
            check,
            accept,
        }) => {
            let code = upgrade::run_in(
                std::path::Path::new(&path),
                &upgrade::UpgradeOptions {
                    from,
                    to,
                    apply,
                    json,
                    list: list_migrations,
                    check,
                    accept,
                },
            );
            return exit::Exit::check(code);
        }
        Commands::Doctor {
            json,
            strict,
            online,
        } => {
            doctor::run(doctor::DoctorOptions {
                json,
                strict,
                online,
            })?;
        }
        Commands::ConfigLoad => doctor::run_config_load(),
        Commands::I18n { action } => match action {
            I18nSubcommands::Check { format, strict } => {
                let format = match format.as_str() {
                    "json" => i18n::OutputFormat::Json,
                    "text" => i18n::OutputFormat::Text,
                    other => {
                        return Err(exit::Exit::failure(format!(
                            "autumn i18n check: unknown --format `{other}` (expected `text` or `json`)"
                        )).with_code(2));
                    }
                };
                i18n::run(i18n::I18nCheckOptions { format, strict })?;
            }
        },
        Commands::A11y { action } => match action {
            A11ySubcommands::Verify {
                path,
                format,
                strict,
                features,
                all_features,
                no_default_features,
            } => {
                let format = match format.as_str() {
                    "json" => a11y::OutputFormat::Json,
                    "text" => a11y::OutputFormat::Text,
                    other => {
                        return Err(exit::Exit::failure(format!(
                            "autumn a11y verify: unknown --format `{other}` (expected `text` or `json`)"
                        )).with_code(2));
                    }
                };
                let code = a11y::run_in_with(
                    std::path::Path::new(&path),
                    a11y::A11yVerifyOptions { format, strict },
                    &routes::CargoFeatures {
                        features,
                        all: all_features,
                        no_default: no_default_features,
                    },
                );
                return exit::Exit::check(code);
            }
        },
        Commands::Lifecycle { action } => match action {
            LifecycleSubcommands::Check { path, format } => {
                let format = match format.as_str() {
                    "json" => lifecycle::OutputFormat::Json,
                    "text" => lifecycle::OutputFormat::Text,
                    other => {
                        return Err(exit::Exit::failure(format!(
                            "autumn lifecycle check: unknown --format `{other}` (expected `text` or `json`)"
                        )).with_code(2));
                    }
                };
                let code = lifecycle::run_check(
                    std::path::Path::new(&path),
                    lifecycle::CheckOptions { format },
                );
                return exit::Exit::check(code);
            }
            LifecycleSubcommands::Diagram { path, format, out } => {
                let format = match format.as_str() {
                    "mermaid" => lifecycle::DiagramFormat::Mermaid,
                    "dot" => lifecycle::DiagramFormat::Dot,
                    other => {
                        return Err(exit::Exit::failure(format!(
                            "autumn lifecycle diagram: unknown --format `{other}` (expected `mermaid` or `dot`)"
                        )).with_code(2));
                    }
                };
                let code = lifecycle::run_diagram(
                    std::path::Path::new(&path),
                    &lifecycle::DiagramOptions {
                        format,
                        out: out.map(std::path::PathBuf::from),
                    },
                );
                return exit::Exit::check(code);
            }
        },
        Commands::Jobs { action } => match action {
            JobsSubcommands::Manifest { path, package, bin } => {
                jobs::run(&jobs::ManifestOptions {
                    package: package.as_deref(),
                    bin: bin.as_deref(),
                    output: &path,
                })?;
            }
            JobsSubcommands::Forecast {
                workers,
                replicas,
                within,
                history,
                run_times,
            } => jobs::forecast::run(&jobs::forecast::ForecastOptions {
                workers: workers.map(usize::from),
                replicas: replicas.map(usize::from),
                within,
                history,
                run_times,
            })?,
        },
        Commands::Search { action } => match action {
            SearchSubcommands::Reindex {
                index,
                profile,
                purge,
                package,
                bin,
            } => {
                search::run(&search::ReindexOptions {
                    package: package.as_deref(),
                    bin: bin.as_deref(),
                    index: index.as_deref(),
                    profile: profile.as_deref(),
                    purge,
                })?;
            }
        },
        Commands::Plugin { action } => {
            let root = std::path::Path::new(".");
            let code = match action {
                PluginSubcommands::List { json, offline } => {
                    plugin::run_list(&plugin::ListOptions {
                        root,
                        json,
                        offline,
                    })
                }
                PluginSubcommands::Add {
                    name,
                    dry_run,
                    offline,
                } => plugin::run_add(&plugin::AddOptions {
                    root,
                    name: &name,
                    dry_run,
                    offline,
                }),
                PluginSubcommands::Remove {
                    name,
                    dry_run,
                    drop_data,
                    yes,
                } => plugin::run_remove(&plugin::RemoveOptions {
                    root,
                    name: &name,
                    dry_run,
                    drop_data,
                    yes,
                }),
                PluginSubcommands::Package {
                    manifest,
                    module,
                    out,
                } => {
                    plugin_sandbox::run_package(&plugin_sandbox::PackageOptions {
                        manifest: std::path::Path::new(&manifest),
                        module: std::path::Path::new(&module),
                        out: std::path::Path::new(&out),
                    })?;
                    0
                }
                PluginSubcommands::Inspect {
                    artifact,
                    format,
                    against,
                } => {
                    let format = format
                        .parse()
                        .map_err(|e| exit::Exit::failure(format!("autumn plugin inspect: {e}")))?;
                    plugin_sandbox::run_inspect(
                        std::path::Path::new(&artifact),
                        &format,
                        against.as_deref().map(std::path::Path::new),
                    )?;
                    0
                }
                PluginSubcommands::Index { action } => run_plugin_index(action),
            };
            if code != 0 {
                return exit::Exit::check(code);
            }
        }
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
            run_plugin_check_command(
                package.as_deref(),
                bin.as_deref(),
                &plugin_name,
                (prefix.as_deref(), &intentional_root),
                &sensitive_route,
                &format,
                (deny_experimental, no_routes),
            )?;
        }
        Commands::Generate(cmd) => run_generate_command(cmd, ApplyMode::Generate)?,
        Commands::Destroy(cmd) => run_generate_command(cmd, ApplyMode::Destroy)?,
        Commands::Credentials(cmd) => match cmd {
            CredentialsCommands::Edit { env } => {
                if let Err(e) = credentials::run_edit(&credentials::EditOptions { env }) {
                    return Err(exit::Exit::failure(format!("autumn credentials edit: {e}")));
                }
            }
            CredentialsCommands::Show { env, reveal } => {
                credentials::run_show(&credentials::ShowOptions { env, reveal })?;
            }
        },
        Commands::Config(cmd) => match cmd {
            ConfigCommands::List => config::run_list(&config::ListOptions)?,
            ConfigCommands::Get { key } => config::run_get(&config::GetOptions { key })?,
            ConfigCommands::Set { key, value, actor } => {
                config::run_set(&config::SetOptions { key, value, actor })?;
            }
            ConfigCommands::Unset { key, actor } => {
                config::run_unset(&config::UnsetOptions { key, actor })?;
            }
            ConfigCommands::History { key, limit } => {
                config::run_history(&config::HistoryOptions { key, limit })?;
            }
        },
        Commands::Flags(cmd) => match cmd {
            FlagsCommands::List => flags::run_list(&flags::ListOptions)?,
            FlagsCommands::Enable { key, actor } => {
                flags::run_enable(&flags::EnableOptions { key, actor })?;
            }
            FlagsCommands::Disable { key, actor } => {
                flags::run_disable(&flags::DisableOptions { key, actor })?;
            }
            FlagsCommands::SetRollout { key, pct, actor } => {
                flags::run_set_rollout(&flags::SetRolloutOptions { key, pct, actor })?;
            }
            FlagsCommands::Allow {
                key,
                actor_id,
                actor,
            } => {
                flags::run_allow(&flags::AllowOptions {
                    key,
                    actor_id,
                    actor,
                })?;
            }
        },
        Commands::Experiments(cmd) => match cmd {
            ExperimentsCommands::List => experiments::run_list(&experiments::ListOptions)?,
            ExperimentsCommands::Status { name } => {
                experiments::run_status(&experiments::StatusOptions { name })?;
            }
            ExperimentsCommands::SetWeights {
                name,
                weights,
                actor,
            } => {
                experiments::run_set_weights(&experiments::SetWeightsOptions {
                    name,
                    weights,
                    actor,
                })?;
            }
            ExperimentsCommands::Conclude {
                name,
                winner,
                actor,
            } => {
                experiments::run_conclude(&experiments::ConcludeOptions {
                    name,
                    winner,
                    actor,
                })?;
            }
            ExperimentsCommands::Override {
                name,
                actor_id,
                variant,
                actor,
            } => {
                experiments::run_override(&experiments::OverrideOptions {
                    name,
                    actor_id,
                    variant,
                    actor,
                })?;
            }
            ExperimentsCommands::Plan {
                name,
                baseline,
                detect,
                weights,
                control,
                per_day,
                alpha,
                power,
                json,
            } => {
                experiments::run_plan(&experiments::PlanOptions {
                    name,
                    weights,
                    control,
                    goal: experiments::plan::Goal {
                        baseline,
                        lift: detect,
                        alpha,
                        power,
                    },
                    per_day,
                    json,
                })?;
            }
            ExperimentsCommands::Srm {
                name,
                alpha,
                json,
                settle,
            } => {
                experiments::run_srm(&experiments::SrmOptions {
                    name,
                    alpha,
                    json,
                    settle_secs: settle,
                })?;
            }
        },
        Commands::DevLoopBench {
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
        } => {
            let sink = dev_loop_bench::ReportSink {
                format: dev_loop_bench::ReportFormat::from_json_flag(json),
                output: output.as_deref(),
                fail_on_regression,
            };
            let mode = dev_loop_bench::BenchMode::from_dry_run_flag(dry_run);
            let exit_code = if overload {
                overload_driver::run_overload(ceiling, block_ms, load_multiplier, runs, sink, mode)
            } else if scaling {
                scaling_driver::run_scaling(&sizes, runs, sink, mode, baseline.as_deref())
            } else if cold_start {
                cold_start_driver::run_cold_start(runs, sink, mode, include_db)
            } else {
                latency_driver::run_latency(&example, runs, sink, mode)
            };
            exit::Exit::check(exit_code)?;
        }
    }
    Ok(())
}
