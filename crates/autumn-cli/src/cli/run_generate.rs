//! Runs `autumn generate`.

use crate::generate;

use super::generate_args::GenerateCommands;
use super::run_helpers::{ApplyMode, apply_plan, resolve_cwd, run_plan};

#[allow(
    clippy::too_many_lines,
    reason = "one match arm per GenerateCommands variant, each a short, independent \
              plan-then-apply dispatch — splitting the match itself would not make any \
              single arm clearer"
)]
#[allow(clippy::exit)]
pub fn run_generate_command(cmd: GenerateCommands, mode: ApplyMode) {
    match cmd {
        GenerateCommands::Model {
            name,
            fields,
            unique,
            soft_delete,
            id,
            dry_run,
            force,
        } => {
            // Precedence: CLI --id > [generate] id in autumn.generate.toml > BigSerial.
            // A valid --id wins outright, so a stale or invalid project default cannot
            // block it.
            let id_type = id.as_deref().map_or_else(
                || {
                    let auto_cfg = std::env::current_dir()
                        .unwrap_or_default()
                        .join(generate::config::GENERATE_CONFIG_FILENAME);
                    if auto_cfg.exists() {
                        generate::config::read_generate_defaults(&auto_cfg).unwrap_or_else(|e| {
                            eprintln!(
                                "Error reading {}: {e}",
                                generate::config::GENERATE_CONFIG_FILENAME
                            );
                            std::process::exit(1);
                        })
                    } else {
                        generate::dsl::IdType::default()
                    }
                },
                |s| {
                    generate::dsl::IdType::parse(s).unwrap_or_else(|e| {
                        eprintln!("Error: {e}");
                        std::process::exit(1);
                    })
                },
            );
            let options = generate::model::ModelOptions {
                uniques: unique,
                soft_delete,
                id_type,
                ..Default::default()
            };
            let timestamp = generate::timestamp_now();
            // `destroy model` skips the generation-only semantic checks: a model created
            // before those checks existed must stay removable, and a refusal would land
            // before `Plan::revert` ever sees `--force`.
            let project_root = std::env::current_dir().unwrap_or_default();
            let plan = match mode {
                ApplyMode::Generate => generate::model::plan_model_with_options(
                    &project_root,
                    &name,
                    &fields,
                    &timestamp,
                    &options,
                ),
                ApplyMode::Destroy => generate::model::plan_model_with_options_for_revert(
                    &project_root,
                    &name,
                    &fields,
                    &timestamp,
                    &options,
                ),
            };
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Migration {
            name,
            fields,
            unique,
            dry_run,
            force,
        } => {
            let timestamp = generate::timestamp_now();
            let project_root = resolve_cwd();
            let plan = generate::migration::plan_migration_with_options(
                &project_root,
                &name,
                &fields,
                &timestamp,
                &unique,
            );
            // The real plan reads the model's `#[searchable]` config, which fails once the
            // model is gone (`destroy model Post`, then `destroy migration
            // AddSearchToPosts`). Destroy falls back to a suffix-only removal plan so the
            // migration directory is not stranded (#1048).
            let plan = if mode == ApplyMode::Destroy && plan.is_err() {
                generate::migration::plan_migration_destroy_fallback(
                    &project_root,
                    &name,
                    &timestamp,
                )
            } else {
                plan
            };
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Ui {
            name,
            dry_run,
            force,
        } => {
            let plan = generate::ui::plan_ui(&resolve_cwd(), &name);
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Task {
            name,
            dry_run,
            force,
        } => {
            let plan = generate::task::plan_task(&resolve_cwd(), &name);
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Job {
            name,
            fields,
            dry_run,
            force,
        } => {
            let plan = generate::job::plan_job(&resolve_cwd(), &name, &fields);
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Mailer {
            name,
            list_unsubscribe,
            no_layout,
            dry_run,
            force,
        } => {
            // Generate and destroy compute the same plan; destroy reverts it.
            let plan = generate::mailer::plan_mailer(
                &resolve_cwd(),
                &name,
                list_unsubscribe.as_deref(),
                no_layout,
            );
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Policy {
            name,
            dry_run,
            force,
        } => {
            let plan =
                generate::policy::plan_policy(&resolve_cwd(), &name, mode == ApplyMode::Destroy);
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Teams { dry_run, force } => {
            let plan = generate::teams::plan_teams(
                &resolve_cwd(),
                &generate::timestamp_now(),
                mode == ApplyMode::Destroy,
            );
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Channel {
            name,
            sse: _,
            ws,
            dry_run,
            force,
        } => {
            let transport = if ws {
                generate::channel::Transport::Ws
            } else {
                generate::channel::Transport::Sse
            };
            let plan = generate::channel::plan_channel(&resolve_cwd(), &name, transport);
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Notifications { dry_run, force } => {
            let plan = generate::notifications::plan_notifications(&resolve_cwd());
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::InboundMail {
            name,
            dry_run,
            force,
        } => {
            let plan = generate::inbound_mail::plan_inbound_mail(&resolve_cwd(), &name);
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Webhook {
            provider,
            name,
            path,
            secret_env,
            dry_run,
            force,
        } => {
            let options = generate::webhook::WebhookOptions { path, secret_env };
            let project_root = resolve_cwd();
            // `destroy` recovers a `--path`/`--secret-env` it was not given from the
            // endpoint block `generate` recorded, so the user need not repeat flags (#1366).
            let plan = match mode {
                ApplyMode::Generate => {
                    generate::webhook::plan_webhook(&project_root, &provider, &name, &options)
                }
                ApplyMode::Destroy => generate::webhook::plan_webhook_for_revert(
                    &project_root,
                    &provider,
                    &name,
                    &options,
                ),
            };
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
            // Only a real generate run has next steps; `apply_plan` already exited on
            // failure.
            if mode == ApplyMode::Generate
                && !dry_run
                && let Some(steps) = generate::webhook::next_steps(&provider, &name, &options)
            {
                println!("{steps}");
            }
        }
        GenerateCommands::SystemTest {
            name,
            dry_run,
            force,
        } => {
            let plan = generate::system_test::plan_system_test(&resolve_cwd(), &name);
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Pwa { dry_run, force } => {
            let project_root = resolve_cwd();
            // `plan_pwa` validates the `layout()` arity in `src/main.rs`. Destroy does not
            // need it, and it would block cleanup once `main.rs` no longer matches (#1048).
            let plan = match mode {
                ApplyMode::Generate => generate::pwa::plan_pwa(&project_root),
                ApplyMode::Destroy => generate::pwa::plan_pwa_destroy_fallback(&project_root),
            };
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Tauri {
            dry_run,
            force,
            remote_url,
        } => {
            let flags = generate::Flags { dry_run, force };
            let project_root = resolve_cwd();
            // Generating one Tauri mode over the other's files is rejected even with
            // --force (#1506): the other mode's leftovers break the new build (stale
            // capability files fail tauri-build on desktop; stale per-OS overlays run the
            // sidecar staging scripts for a thin client). Destroy is exempt: it is the
            // documented remedy for a mixed tree.
            let guard = if mode == ApplyMode::Generate {
                generate::tauri::ensure_no_opposite_mode_scaffold(
                    &project_root,
                    remote_url.is_some(),
                )
            } else {
                Ok(())
            };
            let plan = guard.and_then(|()| {
                remote_url.as_ref().map_or_else(
                    || generate::tauri::plan_tauri(&project_root),
                    |url| generate::tauri::plan_tauri_thin_client(&project_root, url),
                )
            });
            let result = plan.and_then(|p| run_plan(p, flags, mode));
            match result {
                Ok(()) => {
                    if mode == ApplyMode::Generate && !dry_run {
                        match &remote_url {
                            Some(url) => println!(
                                "\n{}",
                                generate::tauri::render_thin_client_prerequisites(url)
                            ),
                            None => println!("\n{}", generate::tauri::render_prerequisites()),
                        }
                    }
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
        }
        GenerateCommands::TauriMobile {
            offline_sync,
            dry_run,
            force,
        } => {
            let flags = generate::Flags { dry_run, force };
            let opts = generate::tauri_mobile::TauriMobileOptions { offline_sync };
            let project_root = resolve_cwd();
            // As in the `tauri` arm: generating the mobile shell over a desktop-sidecar or
            // thin-client src-tauri/ is rejected even with --force, since the leftovers
            // break the mobile build. Destroy is exempt.
            let guard = if mode == ApplyMode::Generate {
                generate::tauri_mobile::ensure_no_other_mode_scaffold(&project_root)
            } else {
                Ok(())
            };
            let plan =
                guard.and_then(|()| generate::tauri_mobile::plan_tauri_mobile(&project_root, opts));
            let result = plan.and_then(|p| run_plan(p, flags, mode));
            match result {
                Ok(()) => {
                    if mode == ApplyMode::Generate && !dry_run {
                        println!(
                            "\n{}",
                            generate::tauri_mobile::render_mobile_prerequisites(opts)
                        );
                    }
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
        }
        GenerateCommands::Auth {
            name,
            oauth,
            totp,
            passkeys,
            magic_link,
            dry_run,
            force,
        } => {
            let oauth_options = generate::auth::AuthOAuthOptions { providers: oauth };
            let timestamp = generate::timestamp_now();
            // The shared-layout preflight is generate-only: on destroy it would fail
            // cleanup when `pub fn layout` is missing or renamed (#1353).
            let plan = match mode {
                ApplyMode::Generate => generate::auth::plan_auth_full_ex(
                    &resolve_cwd(),
                    &name,
                    &timestamp,
                    &oauth_options,
                    generate::auth::AuthFeatures {
                        totp,
                        passkeys,
                        magic_link,
                    },
                ),
                ApplyMode::Destroy => generate::auth::plan_auth_full_for_revert(
                    &resolve_cwd(),
                    &name,
                    &timestamp,
                    &oauth_options,
                    generate::auth::AuthFeatures {
                        totp,
                        passkeys,
                        magic_link,
                    },
                ),
            };
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Admin {
            name,
            fields,
            hidden,
            readonly,
            password,
            select,
            exclude,
            dry_run,
            force,
        } => {
            let select_specs = generate::admin::parse_select_specs(&select).unwrap_or_else(|e| {
                eprintln!("autumn generate admin: {e}");
                std::process::exit(1);
            });
            let options = generate::admin::AdminOptions {
                hidden,
                readonly,
                password,
                select: select_specs,
                exclude,
                for_destroy: mode == ApplyMode::Destroy,
                // Encrypted-column flags are auto-detected from the model source.
                ..Default::default()
            };
            let project_root = resolve_cwd();
            // `plan_admin_with_options` reads `src/models/<name>.rs`, which fails once the
            // model is gone (`destroy model Post`, then `destroy admin Post`). Destroy falls
            // back to a model-independent plan so `src/admin/post.rs` is not stranded (#1048).
            let model_missing = mode == ApplyMode::Destroy
                && !project_root
                    .join("src")
                    .join("models")
                    .join(format!("{}.rs", generate::naming::snake(&name)))
                    .exists();
            let plan = if model_missing {
                generate::admin::plan_admin_destroy_fallback(&project_root, &name)
            } else {
                generate::admin::plan_admin_with_options(&project_root, &name, &fields, &options)
            };
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Wizard {
            name,
            steps,
            dry_run,
            force,
        } => {
            let plan = generate::wizard::plan_wizard(&resolve_cwd(), &name, &steps);
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Controller {
            name,
            actions,
            api,
            dry_run,
            force,
        } => {
            let plan = generate::controller::plan_controller(&resolve_cwd(), &name, &actions, api);
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Scaffold {
            name,
            fields,
            index,
            unique,
            validate,
            default,
            query,
            config,
            soft_delete,
            id,
            api,
            sharded,
            shard_key,
            live,
            live_validation,
            no_policy,
            belongs_to,
            counter_cache,
            searchable,
            i18n,
            import,
            schema_org,
            schema_org_map,
            dry_run,
            force,
        } => {
            // id_type precedence: CLI --id > [scaffold.X] id > [generate] id > BigSerial.
            //
            // An explicit --config is strict: a missing [scaffold.X] section is an error
            // unless the file holds only [generate] defaults or the fields came from the CLI.
            //
            // An auto-discovered autumn.generate.toml contributes only its [generate]
            // defaults, so a checked-in [scaffold.X] recipe cannot silently change a CLI
            // scaffold.
            let cli_has_fields = !fields.is_empty();
            let exit_on_err = |result| match result {
                Ok(e) => e,
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            };
            let config_entry = config.as_deref().map_or_else(
                || {
                    let auto = std::env::current_dir()
                        .unwrap_or_default()
                        .join(generate::config::GENERATE_CONFIG_FILENAME);
                    if auto.exists() {
                        exit_on_err(generate::config::read_generate_defaults_entry(&auto))
                    } else {
                        generate::config::ScaffoldConfigEntry::default()
                    }
                },
                |path| {
                    exit_on_err(generate::config::read_explicit_scaffold_config(
                        path,
                        &name,
                        cli_has_fields,
                    ))
                },
            );
            let (fields, mut options) = match generate::config::merge_config_with_cli(
                config_entry,
                &generate::config::ScaffoldCli {
                    fields: &fields,
                    indexes: &index,
                    uniques: &unique,
                    validations: &validate,
                    defaults: &default,
                    queries: &query,
                    soft_delete,
                    api,
                    sharded,
                    shard_key: shard_key.as_deref(),
                    live,
                    id: id.as_deref(),
                    live_validation,
                    no_policy,
                    belongs_to: belongs_to.as_deref(),
                    counter_cache,
                    searchable: &searchable,
                    i18n,
                    import,
                },
            ) {
                Ok(result) => result,
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            };
            // `--schema-org` and `--schema-org-map` from the CLI win over the TOML entry.
            if schema_org.is_some() {
                options.schema_org = schema_org;
            }
            if !schema_org_map.is_empty() {
                options.schema_org_map = schema_org_map;
            }
            let timestamp = generate::timestamp_now();
            // The shared-layout preflight is generate-only: on destroy it would fail
            // cleanup when `pub fn layout` is missing or renamed (#1834).
            let plan = match mode {
                ApplyMode::Generate => generate::scaffold::plan_scaffold_with_options(
                    &resolve_cwd(),
                    &name,
                    &fields,
                    &timestamp,
                    &options,
                ),
                ApplyMode::Destroy => generate::scaffold::plan_scaffold_with_options_for_revert(
                    &resolve_cwd(),
                    &name,
                    &fields,
                    &timestamp,
                    &options,
                ),
            };
            apply_plan(plan, generate::Flags { dry_run, force }, mode);
        }
        GenerateCommands::Plugin {
            name,
            path,
            dry_run,
            force,
        } => {
            let cwd = resolve_cwd();
            let flags = generate::Flags { dry_run, force };
            // `plan_plugin` refuses a non-empty target directory without `--force`, but on
            // destroy that directory holds the files being removed. Force only the plan;
            // `revert` still gets the real `flags`, so its per-file divergence check
            // applies (#1048).
            let plan_flags = match mode {
                ApplyMode::Generate => flags,
                ApplyMode::Destroy => generate::Flags {
                    force: true,
                    ..flags
                },
            };
            match generate::plugin::plan_plugin(
                &cwd,
                &name,
                path.as_deref().map(std::path::Path::new),
                plan_flags,
            ) {
                Ok(plugin_plan) => {
                    let result = run_plan(plugin_plan.plan, flags, mode);
                    match result {
                        Ok(()) => {
                            if mode == ApplyMode::Generate && !dry_run {
                                println!("\nNext steps:");
                                println!(
                                    "  1. Add the plugin to your workspace members in `Cargo.toml`:"
                                );
                                println!("       [workspace]");
                                println!("       members = [");
                                println!("           # ...,");
                                println!("           \"{}\",", plugin_plan.target_dir_relative);
                                println!("       ]");
                                println!(
                                    "  2. Add the dependency to your host app's `Cargo.toml`:"
                                );
                                println!("       [dependencies]");
                                println!(
                                    "       autumn-{}-plugin = {{ path = \"./{}\" }}",
                                    plugin_plan.name_kebab, plugin_plan.target_dir_relative
                                );
                                println!(
                                    "  3. Register the plugin with your host app in `src/main.rs`:"
                                );
                                println!(
                                    "       app.plugin(autumn_{}_plugin::{}::new())",
                                    plugin_plan.name_snake, plugin_plan.struct_name
                                );
                                println!("  4. Run the conformance test to verify:");
                                println!(
                                    "       cargo test -p autumn-{}-plugin\n",
                                    plugin_plan.name_kebab
                                );
                            }
                        }
                        Err(e) => {
                            eprintln!("Error: {e}");
                            std::process::exit(1);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
        }
    }
}
