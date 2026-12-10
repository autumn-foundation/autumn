//! Arguments of `plugin` and the plugin index.

use clap::Subcommand;

use crate::plugin;

/// Subcommands for `autumn plugin` — both plugin lanes.
///
/// `list`/`add` are consumer-facing discovery and install for a native plugin
/// crate (issue #1606); `package`/`inspect` build and review a
/// `.autumn-plugin` artifact for the capability-sandboxed lane (issue #1609).
/// The author-facing conformance gate for a native plugin stays at
/// `autumn plugin-check`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum PluginSubcommands {
    /// List installable plugins with the version compatible with this app.
    ///
    /// Reads the curated plugin index first (trust, tier, conformance), then
    /// crates.io `autumn-plugin-<name>` crates, marked unlisted. Set
    /// `AUTUMN_PLUGIN_INDEX=<path>` to read another index file.
    List {
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
        /// Do not query crates.io; list the plugin index only.
        #[arg(long)]
        offline: bool,
    },
    /// Add a plugin: trust review, dependency, builder-chain mount, and
    /// post-install steps.
    Add {
        /// Plugin crate name, e.g. `autumn-admin-plugin`.
        name: String,
        /// Print what would change without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Do not query crates.io. Listed plugins install. The command
        /// refuses an unlisted crate, because it cannot find its version.
        #[arg(long)]
        offline: bool,
    },
    /// Remove a plugin: dependency and builder-chain mount. Never the database.
    ///
    /// The exact reverse of `add`, and safe in the same ways: it refuses to
    /// edit a builder chain it cannot read (printing the lines to delete
    /// instead), keeps a dependency the app still names elsewhere, and never
    /// touches the database — it lists what the plugin owns there and leaves
    /// it in place unless `--drop-data` is given.
    ///
    /// Examples:
    ///   autumn plugin remove autumn-admin-plugin
    ///   autumn plugin remove autumn-media-plugin --dry-run
    ///   autumn plugin remove autumn-media-plugin --drop-data --yes
    Remove {
        /// Plugin crate name, e.g. `autumn-admin-plugin`.
        name: String,
        /// Print every file edit and every data consequence without writing
        /// anything. Exits 3 when there is something to change, 0 when there
        /// is not.
        #[arg(long)]
        dry_run: bool,
        /// Also revert the plugin's declared migrations and drop the tables it
        /// owns. Destructive and irreversible; asks for confirmation first.
        #[arg(long)]
        drop_data: bool,
        /// Answer the `--drop-data` confirmation with "yes". Required to drop
        /// data non-interactively.
        #[arg(long)]
        yes: bool,
    },

    /// Bind a manifest to a `wasm32-wasip1` module and write a
    /// `.autumn-plugin` artifact.
    ///
    /// The module's SHA-256 is computed here and stamped into the manifest, so
    /// an author never types the digest and can never ship one that describes
    /// different bytes. The module is loaded into the same sandbox the runtime
    /// uses before anything is written: an artifact that could not run is
    /// refused at the author's desk rather than at the operator's boot.
    ///
    /// # Examples
    ///
    ///   autumn plugin package --manifest plugin.toml \
    ///       --module target/wasm32-wasip1/release/plugin.wasm \
    ///       --out hello.autumn-plugin
    #[command(verbatim_doc_comment)]
    Package {
        /// The authored manifest, as TOML.
        #[arg(long, value_name = "FILE")]
        manifest: String,
        /// The `wasm32-wasip1` module the manifest describes.
        #[arg(long, value_name = "FILE")]
        module: String,
        /// Where to write the artifact.
        #[arg(long, value_name = "FILE")]
        out: String,
    },

    /// Review a `.autumn-plugin` artifact before installing it.
    ///
    /// Prints the capability grant, the routes it may serve, the module digest
    /// that was reviewed, every host function it imports, and the classes of
    /// authority the sandbox denies unconditionally. Then it loads the module
    /// into this build's sandbox and runs the same route-conformance checks
    /// `autumn plugin-check` runs against a native plugin — with no binary to
    /// build and no process to start. Exits 1 if the artifact is not fit to
    /// install.
    ///
    /// # Examples
    ///
    ///   autumn plugin inspect hello.autumn-plugin
    ///   autumn plugin inspect hello.autumn-plugin --format json
    #[command(verbatim_doc_comment)]
    Inspect {
        /// The artifact to review.
        #[arg(value_name = "ARTIFACT")]
        artifact: String,
        /// Output format: `text` (default) or `json`.
        #[arg(long, default_value = "text", value_name = "FORMAT")]
        format: String,
        /// The artifact currently installed, to review this one as an *upgrade*
        /// (issue #1632).
        ///
        /// An upgrade is the moment a plugin's authority can grow without
        /// anybody looking. With this, `inspect` prints exactly what the new
        /// manifest asks for that the approved one did not — new capabilities,
        /// new hosts, tables, job types, render slots, raised quotas — and
        /// exits non-zero when there is anything, so an unattended install
        /// stops rather than consenting on the operator's behalf.
        #[arg(long, value_name = "ARTIFACT")]
        against: Option<String>,
    },

    /// Maintain the curated plugin index (issue #1625).
    ///
    /// `check` is the gate a listing must pass. `record` writes an
    /// `autumn plugin-check --format json` report into a listing. See
    /// crates/autumn-cli/plugin-index/README.md.
    Index {
        /// The index subcommand to run.
        #[command(subcommand)]
        action: IndexSubcommands,
    },
}

/// Subcommands for `autumn plugin index`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum IndexSubcommands {
    /// Check the index: admission rules, and re-verification against a
    /// release. Exits 1 on any finding.
    ///
    /// Examples:
    ///   autumn plugin index check --index crates/autumn-cli/plugin-index/index.toml
    ///   autumn plugin index check --against 0.8.0 --format json
    #[command(verbatim_doc_comment)]
    Check {
        /// The index file. Default: `AUTUMN_PLUGIN_INDEX`, else the copy in
        /// this CLI.
        #[arg(long, value_name = "FILE")]
        index: Option<String>,
        /// The `autumn-web` release to check against. Default: this CLI's.
        #[arg(long, value_name = "VERSION")]
        against: Option<String>,
        /// Output format: `text` (default) or `json`.
        #[arg(long, default_value = "text", value_name = "FORMAT")]
        format: String,
    },
    /// Write conformance results into the index file.
    ///
    /// A pass lists the plugin. A fail flags it incompatible. A second fail
    /// on a later release delists it. Writes nothing if any step fails.
    ///
    /// Examples:
    ///   autumn plugin index record --index crates/autumn-cli/plugin-index/index.toml \
    ///       --report admin.json --report search.json --exempt autumn-storage-s3
    #[command(verbatim_doc_comment)]
    Record {
        /// The index file to update.
        #[arg(long, value_name = "FILE")]
        index: String,
        /// `autumn plugin-check --format json` reports. Takes one or more
        /// files, so `--report reports/*.json` works.
        #[arg(long = "report", value_name = "FILE", num_args = 1..)]
        reports: Vec<String>,
        /// `autumn plugin inspect --format json` reports, for sandboxed
        /// listings. Takes one or more files.
        #[arg(long = "inspect", value_name = "FILE", num_args = 1..)]
        inspects: Vec<String>,
        /// An exempt listing whose install gate passed (repeatable).
        #[arg(long, value_name = "NAME")]
        exempt: Vec<String>,
        /// An exempt listing whose install gate failed (repeatable). It is
        /// flagged, or delisted on a second release; a later pass recovers it.
        #[arg(long = "exempt-failed", value_name = "NAME")]
        exempt_failed: Vec<String>,
        /// The `autumn-web` release the runs used. Default: this CLI's.
        #[arg(long, value_name = "VERSION")]
        against: Option<String>,
        /// The run date, `YYYY-MM-DD`. Default: today.
        #[arg(long, value_name = "DATE")]
        date: Option<String>,
    },
}

/// Run `autumn plugin index <action>`. Returns the exit code.
pub fn run_plugin_index(action: IndexSubcommands) -> i32 {
    let release = env!("CARGO_PKG_VERSION");
    match action {
        IndexSubcommands::Check {
            index,
            against,
            format,
        } => {
            let json = match format.as_str() {
                "text" => false,
                "json" => true,
                other => {
                    eprintln!(
                        "autumn plugin index check: unknown format '{other}'; expected 'text' or 'json'"
                    );
                    return 1;
                }
            };
            plugin::curate::run_check(&plugin::curate::CheckOptions {
                index: index.as_deref().map(std::path::Path::new),
                against: against.as_deref().unwrap_or(release),
                json,
            })
        }
        IndexSubcommands::Record {
            index,
            reports,
            inspects,
            exempt,
            exempt_failed,
            against,
            date,
        } => {
            let reports: Vec<std::path::PathBuf> =
                reports.iter().map(std::path::PathBuf::from).collect();
            let inspects: Vec<std::path::PathBuf> =
                inspects.iter().map(std::path::PathBuf::from).collect();
            let today = jiff::ZonedDateTime::now().date().to_string();
            plugin::curate::run_record(&plugin::curate::RecordOptions {
                index: std::path::Path::new(&index),
                reports: &reports,
                inspects: &inspects,
                exempt: &exempt,
                exempt_failed: &exempt_failed,
                against: against.as_deref().unwrap_or(release),
                date: date.as_deref().unwrap_or(&today),
            })
        }
    }
}
