//! The top-level parser and its list of commands.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::{iroh, schema};

use super::api_args::{ContractsSubcommands, GraphSubcommands, OpenApiSubcommands};
use super::audit_args::{CheckSubcommands, DataFlowArgs, RoutesSubcommands};
use super::data_args::DataCommands;
use super::db_args::DbCommands;
use super::edge_args::{CapsuleCommands, EdgeCommands, JobsSubcommands};
use super::fleet_args::{FleetCommands, ShardCommands};
use super::generate_args::GenerateCommands;
use super::migrate_args::MigrateCommands;
use super::ops_args::{
    AlertCommands, CanaryCommands, DrainCommands, LoadShedCommands, LogsCommands,
    MaintenanceCommands, ScheduleCommands, SloCommands,
};
use super::plugin_args::PluginSubcommands;
use super::project_args::{AssetsCommands, ConfigCommands, CredentialsCommands};
use super::release_args::{DeployCommands, ReleaseCommands};
use super::serve_args::{ServeCommands, parse_serve_role};
use super::site_args::{
    A11ySubcommands, AeoSubcommands, AgentsSubcommands, CacheSubcommands, I18nSubcommands,
    LifecycleSubcommands, SchemaOrgSubcommands, SearchSubcommands,
};
use super::webhook_flag_args::{
    ExperimentsCommands, FlagsCommands, TokenCommands, WebhookCommands,
};

/// The Autumn web framework CLI.
#[derive(Parser)]
#[command(name = "autumn", version, about = "The Autumn web framework CLI")]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

/// Arguments for [`Commands::Upgrade`].
///
/// A separate `Args` struct rather than inline variant fields, deliberately.
/// clap's derive builds every inline field of every variant inside one
/// `Commands::augment_subcommands` frame, and with this many subcommands that
/// frame is within a kilobyte of libtest's 2 MiB thread stack — close enough
/// that a codegen difference between two rustc builds decides whether the
/// argument-parsing tests overflow. An `Args` struct moves this command's share
/// into `UpgradeArgs::augment_args`, which gets its own frame and pops.
#[allow(clippy::struct_excessive_bools)]
#[derive(clap::Args, Debug)]
pub struct UpgradeArgs {
    /// Project directory to migrate (defaults to the current directory).
    #[arg(value_name = "PATH", default_value = ".")]
    pub path: String,
    /// Release this app is upgrading from. Defaults to the `autumn-web`
    /// requirement recorded in the project's `Cargo.toml`.
    #[arg(long, value_name = "VERSION")]
    pub from: Option<String>,
    /// Release to upgrade to. Defaults to this CLI's own version.
    #[arg(long, value_name = "VERSION")]
    pub to: Option<String>,
    /// Write the rewrites. Without it the command only previews them.
    #[arg(long)]
    pub apply: bool,
    /// Emit the machine-readable report instead of the human one.
    #[arg(long)]
    pub json: bool,
    /// List the shipped app-code migrations and exit without scanning.
    #[arg(long = "list-migrations")]
    pub list_migrations: bool,
    /// Report framework-owned scaffold files that have drifted from this
    /// release and exit 3 if any have. Writes nothing; for CI.
    #[arg(long, conflicts_with = "apply")]
    pub check: bool,
    /// Record a framework-owned file as yours, so reconciliation leaves it
    /// alone from now on. Repeatable. Writes only the provenance manifest.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["apply", "check"])]
    pub accept: Vec<String>,
}

/// Available subcommands.
#[derive(Subcommand)]
pub enum Commands {
    /// Create a new Autumn project
    New {
        /// Project name (must be a valid Rust package name). Optional only when
        /// `--list-starters` is given.
        name: Option<String>,
        /// Scaffold from a starter instead of the minimal base project. Accepts
        /// a built-in name (see `--list-starters`), a local directory, a full
        /// git URL, or an `owner/repo` GitHub shorthand (optionally `@ref`).
        #[arg(long)]
        starter: Option<String>,
        /// Pin a git starter to a tag, branch, or revision. Mutually exclusive
        /// with an inline `@ref` suffix on `--starter`.
        #[arg(long)]
        starter_ref: Option<String>,
        /// List the available built-in starters and exit.
        #[arg(long)]
        list_starters: bool,
        /// Skip the provenance confirmation prompt for community (git/local)
        /// starters. Required to apply a community starter non-interactively.
        #[arg(long)]
        yes: bool,
        /// Scaffold the optional i18n module (Project Fluent translations
        /// at `i18n/en.ftl`, the `[i18n]` block in `autumn.toml`, and the
        /// `i18n` feature flag on `autumn-web`).
        #[arg(long)]
        with_i18n: bool,
        /// Scaffold a stub `src/bin/seed.rs` for database seeding (default off)
        #[arg(long)]
        with_seed: bool,
        /// Daemon starter: a model-free app that builds with no Postgres,
        /// ready to run as a local daemon via `autumn serve`.
        #[arg(long)]
        daemon: bool,
        /// Managed/bundled-Postgres daemon starter: keeps the database and
        /// wires a managed local Postgres provider (implies a daemon app).
        #[arg(long = "bundled-pg")]
        bundled_pg: bool,
        /// JSON-first API starter: a lean skeleton with no HTML/CSS/Tailwind
        /// artifacts. Handlers return JSON; the view stack (maud/htmx/tailwind)
        /// is dropped. Keeps the database/migrations. Composes with --with-i18n
        /// and --with-seed; not combinable with --daemon or --bundled-pg.
        #[arg(long)]
        api: bool,
        /// Put the markup in a `<name>-ui` workspace member (maud and
        /// autumn-ui only). `autumn dev --ui` previews it with no database,
        /// and `autumn generate ui <name>` adds a component. Not with --api.
        #[arg(long)]
        ui: bool,
        /// Scaffold the app with this plugin already wired (repeatable).
        ///
        /// Takes the same names as `autumn plugin add`: a first-party plugin,
        /// or a community `autumn-plugin-<name>` crate. Every name is resolved
        /// and version-checked BEFORE any file is written, so an unknown or
        /// incompatible plugin leaves no half-scaffolded project behind.
        #[arg(long = "with", value_name = "PLUGIN", conflicts_with = "list_starters")]
        with: Vec<String>,
    },
    /// Pre-render static routes to dist/
    Build {
        /// Build in debug mode instead of release
        #[arg(long)]
        debug: bool,
        /// Package to build (for workspaces)
        #[arg(short, long)]
        package: Option<String>,
        /// Binary target to build (for packages with multiple \[\[bin\]\] targets)
        #[arg(long)]
        bin: Option<String>,
        /// Embed static assets + i18n locales into the binary for a true
        /// single-binary deploy (enables the `autumn-web/embed-assets` feature
        /// and fingerprints before compiling so the manifest is baked in).
        #[arg(long)]
        embed: bool,
        /// Extra Cargo features to enable (comma-separated). Forwarded to both
        /// the fingerprint phase and the embed compile so features like
        /// `autumn-web/managed-pg-bundled` are active throughout all build steps.
        #[arg(long, value_name = "FEATURES")]
        features: Option<String>,
        /// Also compile the `#[edge]` routes into a `wasm32-wasip1` edge
        /// capsule. Release builds do this automatically when the project has
        /// `#[edge]` routes; pass `--edge` to build it from a `--debug` build
        /// too (the capsule itself is always compiled in release profile).
        /// Errors when the project has no `#[edge]` routes.
        #[arg(long)]
        edge: bool,
        /// Compile through `cargo auditable`, embedding the resolved dependency
        /// list into the binary.
        ///
        /// The binary can then report exactly which crate versions are inside
        /// it with no source tree and no lockfile — `autumn sbom --binary
        /// <path>`. Requires `cargo-auditable` on PATH (`cargo install
        /// --locked cargo-auditable`); the production Dockerfile `autumn
        /// release init` generates installs it and passes this flag.
        #[arg(long)]
        auditable: bool,
    },
    /// Start the dev server with hot reload (watch mode)
    Dev {
        /// Package to run (for workspaces)
        #[arg(short, long)]
        package: Option<String>,
        /// Log all registered routes, tasks, middleware, and config at startup
        #[arg(long)]
        show_config: bool,
        /// Run only the app's UI preview (its `-ui` crate, or `[dev] ui_package`)
        #[arg(long, conflicts_with = "with_ui")]
        ui: bool,
        /// Run the app and its UI preview side by side
        #[arg(long)]
        with_ui: bool,
    },
    /// Run the app as a production (non-watch) server, optionally as a daemon.
    ///
    /// Unlike `autumn dev`, `serve` does not watch files or hot-reload. With
    /// `--daemon` it backgrounds the server under a PID lockfile and binds a
    /// Unix domain socket under a platform runtime dir; `stop`, `status`, and
    /// `restart` manage that daemon.
    Serve {
        /// Lifecycle action (omit to start in the foreground / with --daemon).
        #[command(subcommand)]
        action: Option<ServeCommands>,
        /// Run in the background as a managed daemon.
        #[arg(long)]
        daemon: bool,
        /// Build and run in release mode (optimized production binary).
        #[arg(long)]
        release: bool,
        /// Bundled/managed-Postgres build (implies --daemon). Recorded in the
        /// address file; the app must be built with the managed-pg feature.
        #[arg(long = "bundled-pg")]
        bundled_pg: bool,
        /// Package to run (for workspaces)
        #[arg(short, long)]
        package: Option<String>,
        /// Process role: web serves HTTP only, worker runs jobs+scheduler only,
        /// combined (default) does both. A `[roles.<name>]` preset name is
        /// accepted too; the app checks that it is declared.
        #[arg(long, value_parser = parse_serve_role)]
        role: Option<String>,
        /// Pin this process to a subset of job queues (issue #1623). Repeatable
        /// and comma-separated: `--pin critical,default` or `--pin critical
        /// --pin default`. A pinned process never claims jobs from queues
        /// outside the subset, on every backend. Forwarded to the app binary as
        /// `AUTUMN_JOBS__PIN`; omit it to let the app read `[jobs] pin` from its
        /// own config (the default: drain every configured queue). The `pin`
        /// of a `[roles.<name>]` preset replaces it.
        #[arg(long, value_delimiter = ',', value_name = "QUEUE")]
        pin: Vec<String>,
    },
    /// Download and configure external tools (Tailwind CSS)
    Setup {
        /// Re-download even if the binary already exists
        #[arg(long)]
        force: bool,
    },
    /// Generate or verify a `CycloneDX` Software Bill of Materials.
    ///
    /// With no flags, reads `cargo metadata` for the project in the current
    /// directory and writes a deterministic `CycloneDX` 1.5 document to stdout.
    ///
    ///   autumn sbom --output sbom.cdx.json
    ///     Write the SBOM for this source tree to a file.
    ///
    ///   autumn sbom --verify sbom.cdx.json --locked
    ///     Regenerate from the source tree and fail if the file drifted. This
    ///     is the release gate: it reports which components were added,
    ///     removed, or changed rather than a byte diff.
    ///
    ///   autumn sbom --binary /usr/local/bin/my-app
    ///     Report the exact crate versions compiled into a binary, using the
    ///     dependency list cargo-auditable embeds — no source tree, no
    ///     lockfile, no network. See docs/guide/supply-chain.md.
    Sbom {
        /// Path to a `Cargo.toml` to describe (defaults to the current directory).
        #[arg(long, value_name = "PATH")]
        manifest_path: Option<PathBuf>,
        /// Write the SBOM here instead of stdout.
        #[arg(long, short, value_name = "FILE", conflicts_with = "verify")]
        output: Option<PathBuf>,
        /// Regenerate and compare against this SBOM; exit non-zero if it drifted.
        #[arg(long, value_name = "FILE")]
        verify: Option<PathBuf>,
        /// Read the embedded dependency list out of an already-compiled binary.
        ///
        /// Mutually exclusive with every flag that only means something when
        /// reading a source tree — a compiled binary has no manifest, no
        /// lockfile and no feature set to resolve.
        #[arg(
            long,
            value_name = "FILE",
            conflicts_with_all = ["manifest_path", "locked", "all_features", "verify"]
        )]
        binary: Option<PathBuf>,
        /// Pass `--locked` to `cargo metadata`, failing if `Cargo.lock` is stale.
        #[arg(long)]
        locked: bool,
        /// Resolve with every optional feature enabled.
        ///
        /// Off by default: the default feature set is what a build actually
        /// links, so it is what the document should describe.
        #[arg(long, conflicts_with = "binary")]
        all_features: bool,
        /// Extra Cargo features to enable, comma-separated.
        ///
        /// Pass the same features the binary was built with, so the SBOM
        /// describes the crates that are actually linked. The generated
        /// production Dockerfile does this for `embed-assets` builds.
        #[arg(long, value_name = "FEATURES", conflicts_with = "binary")]
        features: Option<String>,
        /// Resolve with the `default` feature disabled.
        ///
        /// An app built with `cargo build --no-default-features` links fewer
        /// crates than the default set; without this the SBOM would list the
        /// optional dependencies the default feature set pulls in. Composes
        /// with `--features`.
        #[arg(long, conflicts_with = "binary")]
        no_default_features: bool,
        /// Restrict resolution to one target triple.
        ///
        /// Without it the document lists target-specific dependencies for
        /// every platform — the whole `windows-*` family in a Linux image.
        /// The generated production Dockerfile passes the builder's host
        /// triple. Leave unset for a source release consumed on every
        /// platform, which is why it is not the default.
        #[arg(long, value_name = "TRIPLE", conflicts_with = "binary")]
        filter_platform: Option<String>,
        /// Require the SBOM's top-level component to be exactly this version.
        ///
        /// The release gate passes the tag being released, so an SBOM that is
        /// internally consistent but describes the wrong source tree still fails.
        #[arg(long, value_name = "VERSION")]
        expect_version: Option<String>,
    },
    /// Pin, vendor, and integrity-verify JS dependencies
    Assets {
        #[command(subcommand)]
        action: AssetsCommands,
    },
    /// Bring an app up to a release: its own code, and its scaffold files.
    ///
    /// For each release between the `autumn-web` version this app records and
    /// the target, `autumn upgrade` applies that release's machine-applyable
    /// migrations -- today, API renames -- to the app's own Rust code. In the
    /// same run it reconciles the project's framework-owned files (Dockerfile,
    /// build.rs, autumn.toml, the toolchain/style configs, the CI workflow)
    /// against the current release's scaffold. Application source under src/ is
    /// out of bounds for that half.
    ///
    /// It writes nothing by default: a bare `autumn upgrade` prints a per-file
    /// diff plus a count of affected sites, and `--apply` is the explicit write
    /// step. Anything it cannot safely rewrite (a call site inside a macro
    /// invocation, or a change with no mechanical form) is listed with its
    /// location and a link to the guide section, never guessed at. A scaffold
    /// file you have edited since it was generated is reported as a conflict
    /// with its diff, never overwritten.
    ///
    /// Run it BEFORE bumping the `autumn-web` dependency: the release it
    /// migrates *from* is the one the project manifest records. If the bump
    /// already happened, pass `--from <previous-version>`.
    ///
    ///   autumn upgrade                     # preview
    ///   autumn upgrade --apply             # write the rewrites
    ///   autumn upgrade --check             # CI gate: exit 3 on scaffold drift
    ///   autumn upgrade --accept Dockerfile # this file is mine; stop offering it
    ///   autumn upgrade --list-migrations   # what ships today
    #[allow(clippy::doc_markdown)]
    #[command(verbatim_doc_comment)]
    Upgrade(UpgradeArgs),
    /// Run or inspect database migrations
    Migrate {
        #[command(subcommand)]
        action: Option<MigrateCommands>,
        /// Enable maintenance mode before running migrations and disable it
        /// after a successful run. If migrations fail, maintenance mode stays
        /// on so no corrupt traffic reaches the database.
        #[arg(long)]
        with_maintenance: bool,
        /// Target a single shard by its configured `[[database.shards]]`
        /// name instead of all databases.
        #[arg(long, value_name = "NAME", conflicts_with = "control_only")]
        shard: Option<String>,
        /// Target only the control database (`database.primary_url`),
        /// skipping any configured shards.
        #[arg(long)]
        control_only: bool,
        /// Resolve database URLs through a profile overlay: deep-merge
        /// `autumn-<profile>.toml` over `autumn.toml` before reading the
        /// control and shard URLs. When omitted, the profile is selected from
        /// `AUTUMN_ENV` (preferred) or the legacy `AUTUMN_PROFILE`, matching the
        /// app's runtime precedence — so env vars are not overridden by this flag.
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Wait up to SECS seconds for the database to become reachable before
        /// failing, retrying with capped exponential backoff. Overrides
        /// `database.startup_wait_secs` from the config file and
        /// `AUTUMN_DATABASE__STARTUP_WAIT_SECS` from the environment.
        /// When omitted, the config value is used (default `0` = fail fast).
        #[arg(long, value_name = "SECS")]
        wait: Option<u64>,
    },
    /// Declarative schema tooling (experimental; wave-15).
    ///
    /// Reads `#[model]` structs into the shared schema IR. Slice 2 ships only
    /// the read-only `parse` action; `diff`/`snapshot`/… arrive in later slices.
    Schema {
        #[command(subcommand)]
        action: schema::SchemaAction,
    },
    /// Create, drop, or reset the database itself.
    ///
    /// These commands resolve the connection the same way `autumn migrate`
    /// does (defaults → `autumn.toml` → `autumn-{profile}.toml` → `AUTUMN_*`,
    /// plus `DATABASE_URL` / `primary_url`) and operate only on the primary
    /// write role, connecting to the server's maintenance database to issue
    /// `CREATE`/`DROP`.
    ///
    ///   autumn db create
    ///   autumn db drop --force
    ///   autumn db reset
    #[command(subcommand, verbatim_doc_comment, name = "db")]
    Db(DbCommands),
    /// Provision the test database, migrate it, then run `cargo test`.
    ///
    /// A safety-first wrapper around `cargo test` for database-backed apps.
    /// It always runs under the test profile and exports these for the suite:
    ///
    ///   AUTUMN_ENV=test
    ///   DATABASE_URL / AUTUMN_DATABASE__PRIMARY_URL = `<resolved test URL>`
    ///
    /// Lifecycle (create → migrate → run):
    ///
    ///   1. Resolve the test database URL with the same precedence as
    ///      `autumn migrate` (autumn.toml → AUTUMN_DATABASE__* → DATABASE_URL),
    ///      defaulting the database name to `*_test` when only a base URL is
    ///      given (a bare `…/myapp` targets `…/myapp_test`).
    ///   2. Create the database if missing (existing data is left intact).
    ///   3. Run all pending app + framework migrations against it.
    ///   4. Shell out to `cargo test`, forwarding trailing args to the test
    ///      harness after `--` (like `cargo test -- <args>`), and exit with its
    ///      exit code (a failing suite fails the command). A root package with
    ///      workspace members and no default-members gets `--workspace`.
    ///
    /// `--reset` drops and recreates the database first (clean slate for schema
    /// drift). The command refuses to run against a non-test database name.
    ///
    ///   autumn test
    ///   autumn test --reset
    ///   autumn test -- --nocapture some_test
    // Help text is shown verbatim by clap; backticks would leak into `--help`
    // output, so keep the identifiers bare and silence the doc-markdown lint.
    #[allow(clippy::doc_markdown)]
    #[command(verbatim_doc_comment)]
    Test {
        /// Drop and recreate the test database before migrating, for a clean
        /// slate (otherwise the database is created only if missing and existing
        /// data is left intact).
        #[arg(long)]
        reset: bool,
        /// Arguments forwarded to the test harness after `--` (mirroring
        /// `cargo test -- <args>`), e.g. `autumn test -- --nocapture some_test`
        /// runs `cargo test -- --nocapture some_test`.
        #[arg(
            value_name = "CARGO_TEST_ARGS",
            trailing_var_arg = true,
            allow_hyphen_values = true
        )]
        cargo_args: Vec<String>,
    },
    /// Shard operations (e.g. moving a tenant's data between shards)
    Shard(ShardCommands),
    /// Operate a `SQLite` database fleet: list, migrate, back up, import, delete,
    /// restore, query the lake.
    ///
    /// Reads `[database.fleet]` from the app config. `delete`, `import`,
    /// `restore` and `lake` also read `[replication]`. Run it from the app
    /// directory: the fleet root must exist, except for `lake`, which reads
    /// object storage and the control database (or the markers only, with
    /// `--markers-only`). Works when the app is stopped and when it runs.
    /// Needs the `sqlite` build of the CLI.
    ///
    /// # Examples
    ///
    ///   autumn fleet list --open
    ///   autumn fleet migrate --concurrency 4
    ///   autumn fleet backup tenant:acme /backups/acme.db
    ///   autumn fleet import tenant:acme /backups/acme.db
    ///   autumn fleet restore tenant:acme --timestamp 2026-10-01T12:00:00Z --force
    ///   autumn fleet restore tenant:acme --from /backups/acme.db --force
    ///   autumn fleet lake report.sql --out report.csv
    #[command(subcommand, verbatim_doc_comment)]
    Fleet(FleetCommands),
    /// Live monitoring dashboard for a running Autumn application
    Monitor {
        /// URL of the running Autumn application. An `iroh://` URL goes
        /// over iroh (feature `iroh`).
        #[arg(short, long, default_value = "http://localhost:3000")]
        url: String,
        /// Polling interval in seconds
        #[arg(short, long, default_value = "1")]
        interval: u64,
        #[command(flatten)]
        iroh: iroh::IrohArgs,
    },
    /// Export an offline diagnostic snapshot of the application
    Export {
        /// URL of the running Autumn application. An `iroh://` URL goes
        /// over iroh (feature `iroh`).
        #[arg(short, long, default_value = "http://localhost:3000")]
        url: String,
        /// Output file for diagnostics
        #[arg(short, long, default_value = "autumn-diag.json")]
        output: String,
        #[command(flatten)]
        iroh: iroh::IrohArgs,
    },
    /// Reach an app over iroh, by its endpoint id. To go through NAT, set
    /// `--iroh-relay`.
    ///
    /// `autumn iroh id` prints this machine's endpoint id. Add it to the
    /// app's `[iroh] allowed_peers`. `autumn iroh forward` opens a local HTTP
    /// port to the app. Needs the `iroh` feature.
    ///
    /// Examples:
    ///   autumn iroh id
    ///   autumn iroh forward iroh://<endpoint-id>@203.0.113.7:7947
    ///   autumn monitor --url iroh://<endpoint-id>@203.0.113.7:7947
    #[command(subcommand, verbatim_doc_comment)]
    Iroh(iroh::IrohCommands),
    /// Export or import model data as CSV.
    ///
    /// `autumn data export` streams all rows of a model to a CSV file.
    /// `autumn data import` reads a CSV file and inserts (or upserts) rows.
    ///
    /// Both commands call the application's admin HTTP layer, so the app must
    /// be running and the admin plugin must be mounted.
    ///
    /// # Examples
    ///
    ///   autumn data export posts --out posts.csv
    ///   autumn data export posts --search hello --out results.csv
    ///   autumn data import posts --in posts.csv
    ///   autumn data import posts --in posts.csv --dry-run
    ///   autumn data import posts --in posts.csv --upsert-by id
    #[command(subcommand, verbatim_doc_comment, name = "data")]
    Data(DataCommands),

    /// Run a pre-wired data playground against the project's database.
    ///
    /// Autumn's answer to `rails console` / `manage.py shell`. Rust has no
    /// stable `eval`, so instead of a line-by-line REPL this scaffolds an
    /// editable binary — `src/bin/playground.rs` — already wired with the same
    /// config and database-URL resolution `autumn dev` and `autumn seed` use
    /// (`AUTUMN_DATABASE__*` → `DATABASE_URL` → `autumn.toml`), a constructed
    /// async pool, and a checked-out connection. Put a query in the marked
    /// region, re-run `autumn console`, and it compiles and executes against
    /// the live database.
    ///
    /// An existing playground is never overwritten; pass `--force` to
    /// regenerate it from the template.
    ///
    /// `--repl` opens an interactive Rhai prompt on the same playground
    /// instead: no compile per query, reads only.
    ///
    /// # Examples
    ///
    ///   autumn console
    ///   autumn console --repl
    ///   autumn console --profile demo
    ///   autumn console --force
    #[command(visible_alias = "c", verbatim_doc_comment)]
    Console {
        /// Profile forwarded to the playground via `AUTUMN_ENV`
        /// (default: `dev`).
        #[arg(long, default_value = "dev")]
        profile: String,
        /// Package to run (for workspaces).
        #[arg(short, long)]
        package: Option<String>,
        /// Overwrite an existing playground with a fresh copy of the template.
        #[arg(long)]
        force: bool,
        /// Scaffold and wire the playground, then stop without building or
        /// running it.
        #[arg(long)]
        scaffold_only: bool,
        /// Open an interactive Rhai prompt instead of running the playground
        /// code. Builds once with `autumn-web/repl`; `Cargo.toml` does not
        /// change. Reads only: `<Repository>::find_all()`, `find_by_id(id)`,
        /// `count()`.
        #[arg(long)]
        repl: bool,
    },

    /// Run the project's seed binary to populate the database with representative data.
    ///
    /// Requires `src/bin/seed.rs` (a Cargo binary named `seed`) to exist.
    /// If it is missing, `autumn seed` prints an actionable error and exits 1.
    ///
    /// `autumn seed` checks for pending migrations before running and exits 1
    /// if any are found — run `autumn migrate` first.
    ///
    /// A `--count`/`--model` fake-seed request against a `prod`/`production`
    /// profile is blocked unless `--yes-i-mean-prod` is also given.
    Seed {
        /// Profile forwarded to the seed binary via `AUTUMN_ENV`
        /// (default: `dev`).
        #[arg(long, default_value = "dev")]
        profile: String,
        /// Package to run (for workspaces)
        #[arg(short, long)]
        package: Option<String>,
        /// Number of faked rows to generate. Requires --model.
        ///
        /// When both `--count` and `--model` are given, the seed binary
        /// generates and inserts that many faked rows for the model via its
        /// factory, instead of running its hand-written seed body.
        #[arg(long, requires = "model")]
        count: Option<usize>,
        /// Model to fake rows for (e.g. `Post`). Requires --count.
        #[arg(long, requires = "count")]
        model: Option<String>,
        /// Confirm generating faked rows (`--count`/`--model`) against a
        /// `prod`/`production` profile. Required to bypass the production
        /// guard; has no effect otherwise.
        #[arg(long)]
        yes_i_mean_prod: bool,
    },
    /// Convert failure capsules into committed regression tests, and check a
    /// committed corpus.
    ///
    /// `autumn replay` answers "is this bug still there?" once. This answers
    /// "can it ever come back?": the capsule is copied into `tests/capsules/`
    /// and a `#[tokio::test]` is generated beside it, so `cargo test` re-checks
    /// the failure from then on — with no network, database or queue.
    ///
    /// Nothing is committed for you: the files land in the working tree for
    /// review, and the generated router hook is scaffolded once and then left
    /// alone.
    ///
    /// # Examples
    ///
    ///   autumn capsule test tmp/autumn-capsules/01JB2K7Q.json
    ///   autumn capsule test tmp/autumn-capsules/01JB2K7Q.json --name `checkout_500`
    ///   autumn capsule verify
    #[command(verbatim_doc_comment)]
    Capsule {
        #[command(subcommand)]
        command: CapsuleCommands,
    },
    /// Run and measure the edge capsule.
    ///
    /// `serve` runs an edge node: the capsule from `autumn build` in front of
    /// your origin. `ttfb` measures time to first byte at the node and at the
    /// origin, and checks that both send the same bytes.
    ///
    /// # Examples
    ///
    ///   autumn edge serve --origin https://origin.example.com
    ///   autumn edge ttfb --edge http://127.0.0.1:8787 --origin https://origin.example.com --path /
    #[allow(clippy::doc_markdown)]
    #[command(verbatim_doc_comment)]
    Edge {
        #[command(subcommand)]
        command: EdgeCommands,
    },
    /// Replay a recorded failure capsule against the application.
    ///
    /// A capsule is written by `[failure_capture] enabled = true` whenever a
    /// request fails (a 5xx or a caught panic). Replaying one rebuilds the app
    /// offline — the clock and the database are served from the capsule, no
    /// socket is opened — drives the recorded request through it, and reports
    /// whether the failure still happens.
    ///
    /// Exit codes: 0 the failure reproduced, 1 it did not (a mismatch, or the
    /// code left the recorded database tape), 2 the capsule was refused and
    /// nothing was replayed.
    ///
    /// # Examples
    ///
    ///   autumn replay tmp/autumn-capsules/01JB2K7Q.json
    ///   autumn replay --package api tmp/autumn-capsules/01JB2K7Q.json
    #[command(verbatim_doc_comment)]
    Replay {
        /// Path to the capsule JSON file to replay.
        capsule: String,
        /// Package to run (for workspaces).
        #[arg(short, long)]
        package: Option<String>,
        /// Binary target to run (for packages with multiple bin targets).
        #[arg(long, value_name = "BIN")]
        bin: Option<String>,
        /// Profile forwarded to the app binary via `AUTUMN_ENV`.
        ///
        /// Defaults to the profile the capsule recorded, so profile-gated
        /// routes and configuration match the failing run; falls back to
        /// `dev` for capsules that recorded none.
        #[arg(long)]
        profile: Option<String>,
        /// Compile the replay binary with `cargo build --release`.
        ///
        /// Defaults to the build kind the capsule recorded, so
        /// `cfg(debug_assertions)`-gated code and release-only behaviour
        /// match the failing run; falls back to a debug build for capsules
        /// that recorded none.
        #[arg(long, conflicts_with = "debug")]
        release: bool,
        /// Compile the replay binary as a debug build, even when the capsule
        /// was recorded by a release build.
        #[arg(long)]
        debug: bool,
        /// Cargo features to compile the replay binary with (forwarded to
        /// `cargo build --features`).
        ///
        /// The capsule does not record the recording binary's feature set;
        /// pass the features the failing binary was built with when they
        /// gate code the failure depends on.
        #[arg(long, value_name = "FEATURES")]
        features: Option<String>,
        /// Compile without default features (forwarded to `cargo build`).
        #[arg(long)]
        no_default_features: bool,
    },
    /// Run or list one-off operational tasks registered by the application.
    Task {
        /// Package to run (for workspaces).
        #[arg(short, long)]
        package: Option<String>,
        /// Binary target to run (for packages with multiple bin targets).
        #[arg(long, value_name = "BIN")]
        bin: Option<String>,
        /// Profile forwarded to the app binary via `AUTUMN_ENV`.
        #[arg(long, default_value = "dev")]
        profile: String,
        /// List registered tasks instead of running one.
        #[arg(long)]
        list: bool,
        /// Task name to run.
        name: Option<String>,
        /// Arguments forwarded to the task, e.g. `--user-id 42`.
        #[arg(
            value_name = "ARGS",
            trailing_var_arg = true,
            allow_hyphen_values = true
        )]
        args: Vec<String>,
    },
    /// Report what declared `#[repository(..., retention(...))]` policies
    /// would sweep, without deleting anything.
    ///
    /// Validates a policy before it runs for real: every recurring sweep a
    /// declared policy registers is otherwise fully automatic (issue #1342).
    ///
    /// # Examples
    ///
    ///   autumn retention --dry-run
    ///   autumn retention --dry-run --model Session
    #[command(verbatim_doc_comment)]
    Retention {
        /// Package to run (for workspaces).
        #[arg(short, long)]
        package: Option<String>,
        /// Binary target to run (for packages with multiple bin targets).
        #[arg(long, value_name = "BIN")]
        bin: Option<String>,
        /// Profile forwarded to the app binary via `AUTUMN_ENV`.
        #[arg(long, default_value = "dev")]
        profile: String,
        /// Report what would be swept without deleting anything. Currently
        /// required — there is no separate command to trigger a real sweep.
        #[arg(long)]
        dry_run: bool,
        /// Narrow the report to a single model's policy. Accepts either the
        /// model name or the table name; if two different modules declare
        /// same-named models with their own policy, the model name is
        /// ambiguous and the table name is required instead.
        #[arg(long, value_name = "MODEL")]
        model: Option<String>,
    },
    /// Scaffold models, migrations, and CRUD code for a new resource.
    ///
    /// Four subcommands collapse the repetitive five-file dance of adding
    /// a resource — `#[model]` struct, Diesel migration, schema entry,
    /// `#[repository]`, route handlers, Maud templates, `routes![]`
    /// registration, smoke test — into a single command.
    ///
    /// # Field-type DSL
    ///
    /// Fields are passed as `name:Type` tokens. Supported types:
    ///
    ///   String, Text                 (TEXT)
    ///   i32, i64                     (INTEGER, BIGINT)
    ///   bool                         (BOOLEAN)
    ///   f32, f64                     (REAL, DOUBLE PRECISION)
    ///   Uuid                         (UUID)
    ///   `CivilDateTime`, `NaiveDateTime` (TIMESTAMP, `civil::DateTime`)
    ///   Timestamp, `DateTime`          (TIMESTAMPTZ, `Timestamp`)
    ///   Date                         (DATE, `civil::Date`)
    ///   `Vec<u8>`, Bytea               (BYTEA)
    ///   decimal{precision,scale}     (NUMERIC, default {12,2})
    ///   Option<...>                  (any of the above, nullable)
    ///
    /// # Field modifiers
    ///
    ///   String{encrypted}                    at-rest encrypted column
    ///   String{encrypted:deterministic}      ...and equality-queryable
    ///
    /// `{encrypted}` emits `#[encrypted]` on the generated model field, so the
    /// column is stored as an opaque base64 ciphertext envelope (unbounded
    /// TEXT) and is redacted in the generated admin. Use
    /// `{encrypted:deterministic}` when the column still needs
    /// `find_by`/`exists_by` lookups or a UNIQUE index. Requires key material
    /// under `[active_record_encryption]` — run `autumn credentials edit`.
    ///
    /// # Example
    ///
    ///   autumn generate scaffold Post title:String body:Text published:bool
    ///   autumn generate scaffold Account 'token:String{encrypted}'
    #[command(subcommand, verbatim_doc_comment)]
    Generate(GenerateCommands),

    /// Cleanly reverse a matching `autumn generate` invocation (issue #1048).
    ///
    /// Deletes every file that invocation would have created (refusing when
    /// a targeted file's content has diverged from what `generate` would
    /// produce, unless `--force`), removes exactly the lines it inserted
    /// into shared files (`mod` declarations, `routes![]` entries,
    /// `Cargo.toml` deps/features, `schema.rs` table blocks), and prunes any
    /// now-empty generated directories.
    ///
    /// Takes the same subcommand and positional arguments as the matching
    /// `autumn generate` call — pass the identical resource name, fields,
    /// and flags (`--api`, `--live`, `--id`, `--soft-delete`, ...) so the
    /// recomputed plan matches what was originally generated.
    ///
    /// A migration directory is matched by resource-name suffix (a fresh
    /// timestamp won't match the original) and removed only when it is not
    /// yet applied to a configured database — `destroy` never touches the
    /// database itself.
    ///
    /// # Examples
    ///
    ///   autumn generate scaffold Post title:String
    ///   autumn destroy scaffold Post title:String
    ///   autumn destroy model Post title:String --dry-run
    #[command(subcommand, verbatim_doc_comment)]
    Destroy(GenerateCommands),

    /// Scaffold production deployment artifacts (Dockerfile, .dockerignore,
    /// runtime config template, and optional target-specific files).
    ///
    /// Run from the project root directory. Does not overwrite existing files
    /// unless `--force` is given.
    ///
    /// # Examples
    ///
    ///   autumn release init
    ///   autumn release init --force
    ///   autumn release init --target fly
    ///   autumn release init --target docker-compose
    ///   autumn release init --target azure-container-apps
    ///   autumn release init --target gcp-cloud-run
    #[command(subcommand, verbatim_doc_comment)]
    Release(ReleaseCommands),

    /// Push-button, zero-downtime deploys to a VPS or a fleet (issues #1607, #1621).
    ///
    /// Run from the project root. `check` runs a preflight against every configured
    /// host, `plan` prints the dry-run plan, `up` performs a real rolling deploy over
    /// SSH, and `rollback` returns the fleet to its previous release. Configure the
    /// target under `[deploy] host` (one server) or `[deploy] hosts` (a fleet, in
    /// rollout order) in autumn.toml.
    ///
    /// Fleet flags:
    ///   --only <HOST>   repeatable; restrict `up`/`rollback` to these hosts. A
    ///                   REPAIR LEVER: it leaves the skipped hosts on their current
    ///                   release, so the fleet may end up mixed.
    ///   --no-rollback   on `up`, halt and FREEZE a failed rollout for inspection
    ///                   instead of automatically rolling the cut-over hosts back.
    ///
    /// Fleet visibility and control (issue #1621):
    ///   status          read-only per-host state (release, readiness, maintenance,
    ///                   proxy) plus version/state drift; `--json` for machines,
    ///                   `--strict` exits non-zero on drift (cron-alertable).
    ///   maintenance     turn maintenance mode on|off on EVERY configured host over
    ///                   SSH (the local `autumn maintenance` only writes this
    ///                   machine's working directory). NOTE: maintenance does not
    ///                   drain a host from your load balancer — /ready stays 200.
    ///
    /// # Examples
    ///
    ///   autumn deploy check
    ///   autumn deploy plan
    ///   autumn deploy rollback
    ///   autumn deploy rollback --only web-2.example.com
    ///   autumn deploy up
    ///   autumn deploy up --only web-2.example.com
    ///   autumn deploy up --no-rollback
    ///   autumn deploy status --json --strict
    ///   autumn deploy maintenance on --message "Upgrading database schema"
    ///   autumn deploy maintenance off
    #[command(subcommand, verbatim_doc_comment)]
    Deploy(DeployCommands),

    /// Simulate a signed webhook request to the local application.
    #[command(subcommand, verbatim_doc_comment)]
    Webhook(WebhookCommands),

    /// Fire a synthetic operator alert through configured delivery channels.
    #[command(subcommand)]
    Alert(AlertCommands),

    /// Turn the `[[slo]]` tables in autumn.toml into monitoring files, or
    /// suggest and grade them from a request log.
    ///
    /// `generate` writes Prometheus burn-rate rules, a Grafana dashboard, and
    /// Argo Rollouts and Flagger analysis templates. `suggest` picks a first
    /// set of SLOs from an access log, and `check` grades every SLO against
    /// one. See docs/guide/slo.md.
    #[command(subcommand)]
    Slo(SloCommands),
    /// Issue and revoke API bearer tokens backed by the `api_tokens` table.
    ///
    /// Requires the `api_tokens` table to exist. Run `autumn migrate` first;
    /// it applies both your app migrations and Autumn's framework migration
    /// for the token table.
    /// The database URL is read from `autumn.toml` or the `DATABASE_URL` /
    /// `AUTUMN_DATABASE__URL` environment variables.
    ///
    /// # Examples
    ///
    ///   autumn token issue user:42
    ///   autumn token revoke `<RAW_TOKEN>`
    #[command(subcommand, verbatim_doc_comment)]
    Token(TokenCommands),

    /// Inspect and toggle feature flags at runtime without redeploying.
    ///
    /// Feature flags control which actors see a feature. Running replicas
    /// poll the database and see a change within one poll interval.
    ///
    /// The database URL is resolved from `autumn.toml`, profile overrides, or
    /// the `AUTUMN_DATABASE__PRIMARY_URL` / `AUTUMN_DATABASE__URL` /
    /// `DATABASE_URL` environment variables.
    ///
    /// # Examples
    ///
    ///   autumn flags list
    ///   autumn flags enable dark_mode
    ///   autumn flags disable dark_mode --actor ops@example.com
    ///   autumn flags set-rollout new_checkout 10
    ///   autumn flags allow beta_inbox user:42
    #[command(subcommand, verbatim_doc_comment)]
    #[allow(clippy::doc_markdown)]
    Flags(FlagsCommands),

    /// Manage A/B experiments at runtime.
    ///
    /// Experiments declare named variants with weights, assign actors to variants
    /// deterministically, and emit structured exposure events to your analytics
    /// pipeline.  Weight changes propagate to new actors immediately; existing
    /// sticky assignments are preserved.
    ///
    /// The database URL is resolved from `autumn.toml`, profile overrides, or
    /// the `AUTUMN_DATABASE__PRIMARY_URL` / `AUTUMN_DATABASE__URL` /
    /// `DATABASE_URL` environment variables.
    ///
    /// # Examples
    ///
    ///   autumn experiments list
    ///   autumn experiments status checkout_v2
    ///   autumn experiments set-weights checkout_v2 control=50,treatment=50
    ///   autumn experiments conclude checkout_v2 treatment
    ///   autumn experiments override checkout_v2 qa@example.com treatment
    ///   autumn experiments plan checkout_v2 --baseline 4% --detect 10%
    #[command(subcommand, verbatim_doc_comment)]
    #[allow(clippy::doc_markdown)]
    Experiments(ExperimentsCommands),

    /// Run accessibility (WCAG 2.1 AA) checks against rendered HTML.
    ///
    /// `autumn check --a11y` runs a pure-Rust static HTML analysis pass and
    /// reports Critical and Serious violations that would block a11y compliance.
    /// Point it at a running Autumn app with `--url`, or supply raw HTML via
    /// `--html` for CI pre-render workflows.
    ///
    /// # Examples
    ///
    ///   autumn check --a11y --url <http://localhost:3000>
    ///   autumn check --a11y --html "$(cat dist/index.html)"
    #[command(verbatim_doc_comment)]
    Check {
        /// Run the WCAG 2.1 AA accessibility audit.
        #[arg(long)]
        a11y: bool,
        /// URL of a running Autumn app to audit (fetches the root page).
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Inline HTML string to audit instead of fetching from a URL.
        #[arg(long, value_name = "HTML")]
        html: Option<String>,
        /// Fail only on Critical violations; treat Serious as warnings.
        #[arg(long)]
        critical_only: bool,
        /// Run the config typo/validity check on autumn.toml and profiles.
        #[arg(long)]
        config: bool,

        #[command(subcommand)]
        subcommand: Option<CheckSubcommands>,
    },

    /// Check the local environment and project configuration for common
    /// first-run problems (Rust MSRV, autumn.toml validity, database
    /// connectivity, port availability, Tailwind binary, and more).
    Doctor {
        /// Emit machine-readable JSON instead of human-readable text.
        #[arg(long)]
        json: bool,
        /// Treat warnings as failures (exit 1 on any ⚠️).
        #[arg(long)]
        strict: bool,
        /// Run active network probes (ACME preflight: port 80/443 reachability
        /// and DNS-points-here for the configured domains). Off by default so
        /// `doctor` stays offline and non-flaky.
        #[arg(long, alias = "preflight")]
        online: bool,
    },

    /// Internal: load the config as the app does and print the outcome as
    /// JSON. `autumn doctor` starts it.
    #[command(hide = true)]
    ConfigLoad,

    /// Inspect the project's Fluent i18n translations.
    I18n {
        #[command(subcommand)]
        action: I18nSubcommands,
    },

    /// Statically audit accessibility of raw `html!` markup at build time.
    ///
    /// The typed `autumn_web::a11y` primitives prove accessible-name
    /// obligations at compile time. `autumn a11y verify` covers the escape
    /// hatch they cannot see: raw
    /// markup written directly in `html!` blocks. It scans the project's `.rs`
    /// files, reports WCAG-keyed findings, and exits non-zero when any exist.
    /// Findings are keyed to the routes that reach them, and rolled up per
    /// WCAG success criterion.
    ///
    /// # Examples
    ///
    ///   autumn a11y verify
    ///   autumn a11y verify --format json
    ///   autumn a11y verify ./crates/web --strict
    #[command(verbatim_doc_comment)]
    A11y {
        #[command(subcommand)]
        action: A11ySubcommands,
    },

    /// Verify the soundness of `#[lifecycle]` state machines and render their
    /// lifecycle diagrams.
    ///
    /// The `#[lifecycle]` macro proves the same properties at compile time:
    /// every referenced state exists, a terminal has no exit, no edge is
    /// declared twice, every state is reachable from the initial state, and
    /// every reachable non-terminal state can reach some terminal. `autumn lifecycle check` re-proves them by
    /// scanning source, which reports a whole workspace without a build and
    /// emits a machine-readable artifact. Exits non-zero when any lifecycle is
    /// unsound.
    ///
    /// # Examples
    ///
    ///   autumn lifecycle check
    ///   autumn lifecycle check --format json
    ///   autumn lifecycle diagram --format mermaid
    #[command(verbatim_doc_comment)]
    Lifecycle {
        #[command(subcommand)]
        action: LifecycleSubcommands,
    },

    /// Inspect the application's background jobs.
    Jobs {
        #[command(subcommand)]
        action: JobsSubcommands,
    },

    /// Operate the application's search indexes (`autumn-search`).
    Search {
        #[command(subcommand)]
        action: SearchSubcommands,
    },

    /// Discover, install, package and review Autumn plugins.
    ///
    /// `list` reads the curated plugin index first: each listing shows its
    /// trust class, API tier and last conformance result. Then it queries
    /// crates.io (unless `--offline`) and marks those results unlisted.
    /// `add` prints the trust review, writes the dependency, mounts the plugin
    /// in the `autumn_web::app()` builder chain, and prints the post-install
    /// steps. `index` checks and updates the index (maintainers).
    ///
    /// `package` and `inspect` are the capability-sandboxed lane: a sandboxed
    /// plugin runs as a `wasm32-wasip1` module inside a deny-by-default
    /// sandbox, serving HTTP under the one prefix its manifest declares with no
    /// filesystem, no network, no environment and no database. See
    /// `docs/guide/sandboxed-plugins.md`.
    ///
    /// Writing a native plugin instead? `autumn generate plugin`. Auditing one
    /// you wrote? `autumn plugin-check`.
    ///
    /// # Examples
    ///
    ///   autumn plugin list
    ///   autumn plugin list --json --offline
    ///   autumn plugin add autumn-admin-plugin
    ///   autumn plugin add autumn-cache-redis --dry-run
    ///   autumn plugin package --manifest plugin.toml --module hello.wasm \
    ///       --out hello.autumn-plugin
    ///   autumn plugin inspect hello.autumn-plugin
    ///   autumn plugin index check
    #[command(verbatim_doc_comment)]
    Plugin {
        /// The plugin subcommand to run.
        #[command(subcommand)]
        action: PluginSubcommands,
    },

    /// Run conformance checks against a plugin's route contributions.
    ///
    /// Compiles the application (debug profile), introspects its route table,
    /// and verifies that the named plugin satisfies eight checks: installability,
    /// route attribution, route prefix, route collision, sensitive-surface
    /// gating, duplicate registration, and — from the contract the binary dumps
    /// (issue #1601) — that the plugin declares a usable `autumn-web` range and
    /// which experimental surface it depends on.  Exits 0 on pass, 1 on failure.
    ///
    /// This is the AUTHOR-facing gate. To discover and install a plugin as a
    /// consumer, use `autumn plugin list` / `autumn plugin add`.
    ///
    /// A *sandboxed* plugin is checked with `autumn plugin inspect` instead,
    /// which runs these same checks over its manifest with no binary to build.
    /// A sandboxed plugin mounted into an app also passes this command's
    /// route-attribution and route-prefix checks unchanged.
    ///
    /// # Examples
    ///
    ///   autumn plugin-check --plugin-name autumn-admin-plugin --prefix /admin \
    ///       --sensitive-route /admin:"Role: admin required"
    ///   autumn plugin-check --plugin-name autumn-admin-plugin --prefix /admin \
    ///       --intentional-root /webhook
    ///   autumn plugin-check --plugin-name autumn-admin-plugin --deny-experimental
    #[command(verbatim_doc_comment)]
    PluginCheck {
        /// Package to build (for workspaces).
        #[arg(short, long)]
        package: Option<String>,
        /// Binary target to build (for packages with multiple bin targets).
        #[arg(long, value_name = "BIN")]
        bin: Option<String>,
        /// Documented plugin name to check (e.g. `autumn-admin-plugin`).
        #[arg(long, value_name = "NAME")]
        plugin_name: String,
        /// Expected route prefix for all plugin routes (e.g. `/admin`).
        #[arg(long, value_name = "PREFIX")]
        prefix: Option<String>,
        /// Declare a path as an intentional root-level route, exempting it
        /// from the route-prefix check (exact path match, e.g. `/webhook`).
        /// Mirrors the library API's
        /// `ConformanceConfig::intentional_root_route` (issue #2828).
        /// Repeatable.
        #[arg(long, value_name = "PATH")]
        intentional_root: Vec<String>,
        /// Declare a sensitive route with its auth/profile gating mechanism.
        /// Format: `PATH_PREFIX:DESCRIPTION` (e.g. `/admin:Role admin required`).
        /// Repeatable.
        #[arg(long, value_name = "PATH:DESCRIPTION")]
        sensitive_route: Vec<String>,
        /// Output format: `text` (default) or `json`.
        #[arg(long, default_value = "text", value_name = "FORMAT")]
        format: String,
        /// Fail the run when the plugin declares any dependency on
        /// experimental plugin surface (issue #1601).
        ///
        /// Off by default: the `experimental-surface` check reports what a
        /// plugin leans on, and leaning on it is an informed choice. Set this
        /// in a plugin's own CI to forbid it.
        #[arg(long)]
        deny_experimental: bool,
        /// Assert the plugin mounts no routes (a cache, a search index).
        /// Without it, finding no routes fails `route-attribution`.
        #[arg(long, conflicts_with = "prefix")]
        no_routes: bool,
    },

    /// Inspect and mutate live runtime configuration values.
    ///
    /// Runtime config values are typed, schema-validated knobs that change
    /// without a redeploy.  They are stored in `autumn_runtime_config_values`
    /// and every mutation is audited in `autumn_runtime_config_changes`.
    ///
    /// The database URL is resolved from `autumn.toml`, `autumn-<profile>.toml`,
    /// or the `AUTUMN_DATABASE__PRIMARY_URL` / `AUTUMN_DATABASE__URL` /
    /// `DATABASE_URL` environment variables.
    ///
    /// # Examples
    ///
    ///   autumn config list
    ///   autumn config get `max_upload_mb`
    ///   autumn config set `max_upload_mb` 200
    ///   autumn config unset `max_upload_mb`
    ///   autumn config history `max_upload_mb`
    ///   autumn config history `max_upload_mb` --limit 50
    #[command(subcommand, verbatim_doc_comment)]
    Config(ConfigCommands),

    /// Manage encrypted credentials for the current Autumn project.
    ///
    /// Secrets are stored in `config/credentials/<env>.toml.enc` encrypted with
    /// AES-256-GCM.  The master key is read from the `AUTUMN_MASTER_KEY`
    /// environment variable or `config/master.key` (first found wins).
    ///
    /// # Examples
    ///
    ///   autumn credentials edit
    ///   autumn credentials edit --env production
    ///   autumn credentials show
    ///   autumn credentials show --reveal
    #[command(subcommand, verbatim_doc_comment)]
    Credentials(CredentialsCommands),

    /// Enable, disable or plan maintenance mode without restarting the process.
    ///
    /// Writes (or removes) a JSON flag file that the running app polls every
    /// 500 ms. Within one second every replica responds 503 to non-bypassed
    /// HTTP traffic while health-check routes stay green.
    ///
    /// LOCAL only: the flag lands in THIS working directory. For servers
    /// managed by `autumn deploy` (`[deploy] host`/`hosts`), use
    /// `autumn deploy maintenance on|off`, which fans the same flag out to
    /// every host over SSH (issue #1621).
    ///
    /// # Examples
    ///
    ///   autumn maintenance on --message "Migrating database"
    ///   autumn maintenance on --readonly
    ///   autumn maintenance on --allow-ips 10.0.0.0/8
    ///   autumn maintenance off
    ///   autumn maintenance plan --log access.log --for 20m
    #[command(subcommand, verbatim_doc_comment)]
    Maintenance(MaintenanceCommands),

    /// Drive canary rollback / promotion at the framework level.
    ///
    /// Autumn does not own the load-balancer traffic split (platform concern).
    /// These commands drive the framework primitives a canary controller needs:
    /// `rollback` tells a bad canary replica to drain and exit cleanly (no
    /// manual SIGTERM); `promote` clears the rollback signal; `status` reports
    /// whether a rollback is pending.
    ///
    /// # Examples
    ///
    ///   autumn canary rollback --reason "p99 latency exceeded"
    ///   autumn canary promote
    ///   autumn canary status
    #[command(subcommand, verbatim_doc_comment)]
    Canary(CanaryCommands),

    /// Check the load-shedding ceiling against real traffic.
    ///
    /// # Examples
    ///
    ///   autumn load-shed replay --log shop-1.log
    ///   autumn load-shed replay --log shop-1.log --limit 64
    #[command(subcommand, verbatim_doc_comment)]
    LoadShed(LoadShedCommands),

    /// Check the shutdown limits against real traffic.
    ///
    /// # Examples
    ///
    ///   autumn drain replay --log shop-1.log
    ///   autumn drain replay --log shop-1.log --kill-after 30
    #[command(subcommand, verbatim_doc_comment)]
    Drain(DrainCommands),

    /// Check the schedules of the `#[scheduled]` tasks.
    ///
    /// # Examples
    ///
    ///   autumn schedule forecast
    ///   autumn schedule forecast --graph graph.json --days 31
    #[command(subcommand, verbatim_doc_comment)]
    Schedule(ScheduleCommands),

    /// Read application logs.
    ///
    /// # Examples
    ///
    ///   autumn logs triage --log app.log
    ///   autumn logs triage --log canary.log --baseline stable.log
    #[command(subcommand, verbatim_doc_comment)]
    Logs(LogsCommands),

    /// Agent-authority tooling — what an agent-operable handler may do (#1691).
    ///
    /// `autumn agents manifest` compiles the application, reads back the
    /// manifest the framework assembles from every `#[agent_operable]` action
    /// and every declared `authority_grant!`, joins it against the route table,
    /// and writes the diffable record. `--check` is the CI gate: it fails on
    /// drift, on an MCP-exposed *mutating* tool with no envelope, on a binary
    /// that can act irreversibly with no audit sink, and on a route naming an
    /// authority nothing registered — none of which the compiler can catch,
    /// because a tool with no grant has no assertion to fail.
    ///
    /// # Examples
    ///
    ///   autumn agents manifest
    ///   autumn agents manifest --manifest agent-authority.json
    ///   autumn agents manifest --check agent-authority.json --release
    #[command(subcommand, verbatim_doc_comment)]
    Agents(AgentsSubcommands),

    /// Agent readiness (AEO) tooling.
    ///
    /// `autumn aeo dns` prints the DNS for AI Discovery (DNS-AID) records
    /// for the site. An app cannot publish DNS itself. Add these lines to
    /// your zone. Sign the zone with DNSSEC.
    ///
    /// # Examples
    ///
    ///   autumn aeo dns
    ///   autumn aeo dns --base-url https://example.com --mcp-path /mcp
    #[allow(clippy::doc_markdown)]
    #[command(subcommand, verbatim_doc_comment)]
    Aeo(AeoSubcommands),

    /// Schema.org structured data: browse types and audit JSON-LD.
    ///
    /// `autumn schema-org list` prints the types the CLI knows. `show <Type>`
    /// prints a type's properties, what Google asks for, and the columns
    /// `autumn generate scaffold --schema-org <Type>` makes. `audit` reads the
    /// JSON-LD blocks of pages and reports what is wrong or missing.
    ///
    /// # Examples
    ///
    ///   autumn schema-org list
    ///   autumn schema-org show Recipe
    ///   autumn schema-org audit http://localhost:3000/recipes/1
    ///   autumn schema-org audit dist/ --strict
    #[allow(clippy::doc_markdown)]
    #[command(name = "schema-org", subcommand, verbatim_doc_comment)]
    SchemaOrg(SchemaOrgSubcommands),

    /// Cache-coherence tooling — prove no write can leave a cached read stale.
    ///
    /// `autumn cache audit` compiles the application, reads back the
    /// cache-coherence manifest the framework assembles from every `#[cached]`
    /// read and every `#[repository]` write it links, and exits non-zero when a
    /// write can strand a cached value with no invalidation covering the pair.
    ///
    /// # Examples
    ///
    ///   autumn cache audit
    ///   autumn cache audit --manifest target/cache-coherence.json
    ///   autumn cache audit --strict -p blog
    #[command(subcommand, verbatim_doc_comment)]
    Cache(CacheSubcommands),

    /// `OpenAPI` tooling — get the contract out of the app.
    ///
    /// `autumn openapi export` compiles the app, runs it in a dump mode that
    /// binds no port and touches no database, and writes the same `OpenAPI` 3.1
    /// document `/openapi.json` serves. That document is the input the standard
    /// generators want, so a typed client is one pipe away:
    ///
    ///   autumn openapi export --out openapi.json
    ///   npx openapi-typescript openapi.json -o src/api.d.ts
    ///
    /// It also reports every component schema that degraded to an opaque
    /// `{"type":"object"}` — the types a generated client can only see as
    /// `unknown` — and `--strict` turns that report into a gate.
    ///
    /// # Examples
    ///
    ///   autumn openapi export
    ///   autumn openapi export --out openapi.json
    ///   autumn openapi export --check openapi.json --strict
    #[command(subcommand, verbatim_doc_comment)]
    Openapi(OpenApiSubcommands),
    /// Publish and check wire contracts across releases.
    ///
    /// `export` writes the bundle of the current build. `check` compares the
    /// current build with a deployed bundle, in both deploy windows, and names
    /// the safe deploy order when only one exists.
    ///
    /// # Examples
    ///
    ///   autumn contracts export --out target/contracts.json
    ///   autumn contracts check --against deployed.json
    ///   autumn contracts check --against origin/main
    ///   autumn contracts check --against deployed.json --order callee-first
    #[command(subcommand, verbatim_doc_comment)]
    Contracts(ContractsSubcommands),
    /// Emit the classified-data flow manifest (#1654).
    ///
    /// Compiles the app and reads back the manifest the framework assembles from
    /// every `#[classified]` column and every declared declassification
    /// boundary: one row per classified column, listing every sink it is proven
    /// reachable to. An empty reachable set means the column cannot leave the
    /// process through a gated sink. The compiler is the gate; this is the
    /// diffable record, and `--check` fails when it drifts from the committed
    /// copy.
    #[command(name = "data-flow")]
    DataFlow(DataFlowArgs),

    /// Query the application's architecture graph (#1747).
    ///
    /// Compiles the app and reads back the graph the framework derives from its
    /// macros: a node for every `#[route]`/`#[static_get]`, `#[model]`,
    /// `#[repository]` and `#[job]`/`#[scheduled]`/`#[task]`, and an edge for
    /// every repository→model declaration and every model, table or repository
    /// a route or job names. Because the elements are declared through macros
    /// autumn owns, no declared element can be missing.
    ///
    /// # Examples
    ///
    ///   autumn graph show
    ///   autumn graph touches posts
    ///   autumn graph impact Post
    ///   autumn graph show --manifest architecture-graph.json
    ///   autumn graph show --check architecture-graph.json --release
    #[command(subcommand, verbatim_doc_comment)]
    Graph(GraphSubcommands),

    /// Derive and enforce this build's capacity contract (issue #1733).
    ///
    /// Builds the app in release mode, reads its route graph, walks a seeded
    /// concurrency ladder against it, and records the saturation envelope in
    /// `capacity.lock`. With `--check`, compares a rebuild against the
    /// committed contract instead of writing one — the CI gate.
    Calibrate {
        /// Package to calibrate (for workspaces).
        #[arg(short, long)]
        package: Option<String>,
        /// Binary target to calibrate (for packages with multiple bin targets).
        #[arg(long, value_name = "BIN")]
        bin: Option<String>,
        /// Path of the capacity contract to write, or to check against.
        #[arg(long, default_value = autumn_web::capacity::CONTRACT_FILE_NAME, value_name = "PATH")]
        contract: String,
        /// Gate mode: fail with a diff when this build regresses beyond
        /// tolerance versus the committed contract. Writes nothing.
        #[arg(long)]
        check: bool,
        /// Autumn profile to calibrate under — the configuration the contract
        /// will govern.
        /// [default: prod; with --check, the committed contract's own profile]
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Cargo features for the calibrated build (repeatable; comma- or
        /// space-separated inside one). Measure the binary you deploy.
        #[arg(long, value_name = "FEATURES")]
        features: Vec<String>,
        /// Build the calibrated binary with `--all-features`.
        #[arg(long)]
        all_features: bool,
        /// Build the calibrated binary with `--no-default-features`.
        #[arg(long)]
        no_default_features: bool,
        /// Drive load against these paths instead of the discovered ones
        /// (repeatable). Use when a route needs query parameters or headers
        /// the driver cannot invent.
        #[arg(long = "target", value_name = "PATH")]
        targets: Vec<String>,
        /// Seed for the request profile, so a calibration is replayable.
        /// At most 9223372036854775807: the contract is TOML, and that is its
        /// largest integer.
        /// [default: 1733; with --check, the committed contract's own seed]
        #[arg(long, value_name = "SEED", value_parser = clap::value_parser!(u64).range(..=i64::MAX.cast_unsigned()))]
        seed: Option<u64>,
        /// Concurrency ladder to walk (comma-separated).
        /// [default: 1,2,4,8,16,32,64; with --check, the committed ladder]
        #[arg(long, value_delimiter = ',', value_name = "N")]
        concurrency: Vec<usize>,
        /// Milliseconds to hold each rung of the ladder.
        /// [default: 2000; with --check, the committed value]
        #[arg(long, value_name = "MS")]
        rung_ms: Option<u64>,
        /// Milliseconds of discarded warmup before the ladder.
        /// [default: 1000; with --check, the committed value]
        #[arg(long, value_name = "MS")]
        warmup_ms: Option<u64>,
        /// Measurements per rung; the median is recorded. Raise it on a noisy
        /// machine.
        /// [default: 3; with --check, the committed value]
        #[arg(long, value_name = "N")]
        runs: Option<u32>,
        /// Fractional sustained-throughput drop `--check` tolerates.
        #[arg(long, default_value_t = crate::capacity::DEFAULT_RPS_TOLERANCE, value_name = "FRACTION")]
        tolerance_rps: f64,
        /// Fractional P99-latency rise `--check` tolerates.
        #[arg(long, default_value_t = crate::capacity::DEFAULT_P99_TOLERANCE, value_name = "FRACTION")]
        tolerance_p99: f64,
        /// Also emit the measured contract as JSON on stdout.
        #[arg(long)]
        json: bool,
    },
    /// Print every mounted route — method, path, handler, source, middleware.
    ///
    /// Compiles the application (debug profile) and introspects its route
    /// table without starting the HTTP server or connecting to a database.
    ///
    /// Rows are stable-sorted by path, then method, so the output is
    /// diff-friendly. Redirect to a file and `git diff` two snapshots to
    /// audit route changes between commits.
    Routes {
        /// Package to inspect (for workspaces).
        #[arg(short, long)]
        package: Option<String>,
        /// Binary target to inspect (for packages with multiple bin targets).
        #[arg(long, value_name = "BIN")]
        bin: Option<String>,
        /// Output format: `table`, `json`, or `mermaid`.
        #[arg(long, default_value = "table", value_name = "FORMAT")]
        format: String,
        /// Show only routes whose path starts with PREFIX (positional shorthand for --filter).
        #[arg(value_name = "PREFIX")]
        prefix: Option<String>,
        /// Show only routes whose path starts with FILTER.
        #[arg(long, value_name = "FILTER")]
        filter: Option<String>,
        /// Restrict to one or more HTTP methods (comma-separated, e.g. `GET,POST`).
        #[arg(long, value_delimiter = ',', value_name = "METHOD")]
        method: Vec<String>,
        /// Hide framework-internal routes (`/actuator/*`, probes, htmx assets).
        #[arg(long)]
        user_only: bool,
        /// Optional subcommand (e.g. `audit`). When omitted, lists routes.
        #[command(subcommand)]
        command: Option<RoutesSubcommands>,
    },

    /// Measure and gate dev-loop latency for `autumn dev`.
    ///
    /// Runs `autumn dev` on a copy of an example, edits its files, and
    /// reports p50, p95, and maximum end-to-end latency for each change
    /// class (Rust edit, CSS/Tailwind edit, static asset, config edit, etc.).
    /// Compares the results against the accepted budget defined in
    /// `docs/guide/dev-loop-latency.md`. The CSS class needs the Tailwind CLI
    /// (`autumn setup`).
    ///
    /// Use `--dry-run` to print the budget table without starting a server.
    /// Use `--fail-on-regression` in CI to exit 1 when a budget is exceeded
    /// or a class could not be measured.
    ///
    /// # Examples
    ///
    ///   autumn dev-loop-bench --dry-run
    ///   autumn dev-loop-bench --example examples/hello --runs 5 --output report.json
    ///   autumn dev-loop-bench --fail-on-regression
    #[command(name = "dev-loop-bench", verbatim_doc_comment)]
    DevLoopBench {
        /// Example project to benchmark, from the workspace root:
        /// `examples/hello` or `examples/todo-app`.
        #[arg(long, default_value = "examples/hello")]
        example: String,
        /// Number of measurement runs per change class.
        #[arg(long, default_value = "5")]
        runs: u32,
        /// Write the machine-readable JSON report to this file path.
        #[arg(long, value_name = "PATH")]
        output: Option<String>,
        /// Emit machine-readable JSON to stdout instead of the human summary.
        #[arg(long)]
        json: bool,
        /// Exit 1 if any change class exceeds its latency budget or was not
        /// measured.
        #[arg(long)]
        fail_on_regression: bool,
        /// Print the budget table and exit without starting a server.
        #[arg(long)]
        dry_run: bool,
        /// Measure the cold-start onboarding journey (`autumn new` → first 200,
        /// including the first clean compile) instead of the warm dev loop.
        #[arg(long)]
        cold_start: bool,
        /// With `--cold-start`, also measure the database-backed shape as an
        /// informational (non-gating) result.
        #[arg(long)]
        include_db: bool,
        /// Run the macro-scaling sweep: measure warm incremental rebuild at
        /// multiple app sizes (N handlers + model/repository pairs) to gate
        /// that the edit-refresh loop stays near-flat as the app grows.
        #[arg(long)]
        scaling: bool,
        /// Comma-separated list of app sizes to sweep (e.g. `1,25,50,100`).
        /// Only used with `--scaling`.
        #[arg(long, default_value = crate::dev_loop_scaling::DEFAULT_SIZES)]
        sizes: String,
        /// Path to `benchmarks/dev-loop-scaling/baseline.json` for the
        /// `>20%`-slope-regression check. Omit to skip baseline gating.
        /// Only used with `--scaling`.
        #[arg(long, value_name = "PATH")]
        baseline: Option<String>,
        /// Measure the overload / load-shedding Success Metric (issue #1006):
        /// offered load = `--load-multiplier` x `--ceiling` against handlers
        /// that block `--block-ms`, asserting admitted-request p99 stays
        /// within budget, shedding is fast, and RSS stays bounded.
        #[arg(long)]
        overload: bool,
        /// Concurrent in-flight ceiling (`server.max_concurrent_requests`)
        /// configured on the scaffolded app. Only used with `--overload`.
        #[arg(long, default_value = "64")]
        ceiling: usize,
        /// How long (ms) the scaffolded app's benchmark handler blocks.
        /// Only used with `--overload`.
        #[arg(long, default_value = "200")]
        block_ms: u64,
        /// Offered load during the overload phase, as a multiple of
        /// `--ceiling`. Only used with `--overload`.
        #[arg(long, default_value = "2")]
        load_multiplier: u32,
    },
}
