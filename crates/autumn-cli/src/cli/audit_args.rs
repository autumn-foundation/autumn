//! Arguments of `check`, `routes`, `posture`, the audits and the boundary check.

use std::path::PathBuf;

use clap::Subcommand;

/// Subcommands for `autumn check`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum CheckSubcommands {
    /// Check for active routes past their sunset date
    Deprecations {
        /// Package to build/check (for workspaces)
        #[arg(short, long)]
        package: Option<String>,
        /// Binary target to check (for packages with multiple bin targets)
        #[arg(long, value_name = "BIN")]
        bin: Option<String>,
    },
    /// Find `Patch<T>` fields that lose their state on the wire.
    ///
    /// Reports a `Patch<T>` field in a `Deserialize` struct with no
    /// `#[serde(default)]`, and one in a `Serialize` struct with no
    /// `skip_serializing_if`. Add `#[autumn_web::patch_input]` to fix both.
    /// Exits 1 when it finds a problem.
    Patch {
        /// Directory to scan. The default is the current directory.
        #[arg(value_name = "PATH", default_value = ".")]
        path: String,
    },
}

/// Subcommands for `autumn routes`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum RoutesSubcommands {
    /// Prove route authentication coverage at build time (issue #1604).
    ///
    /// Compiles the app, classifies every route from its macro-expanded auth
    /// posture, and emits a stable-ordered security manifest. Exits non-zero
    /// when any route is unclassified — i.e. neither framework-owned, guarded
    /// (`#[secured]` / `#[authorize]`), nor explicitly `#[public]` — naming each
    /// offending route so it can be closed. This is the CI gate.
    Audit(RoutesAuditArgs),
    /// Diff, acknowledge, and verify security posture across commits (#1624).
    ///
    /// `routes audit` proves what the security surface *is*; `routes posture`
    /// answers what a change *did to it*, and whether a human agreed.
    ///
    ///   autumn routes posture diff --base base.json --head posture.json
    ///   autumn routes posture digest --manifest security-posture.json
    ///   autumn routes posture verify --manifest security-posture.json \
    ///     --expect-digest <digest> --repo owner/repo
    #[command(subcommand, verbatim_doc_comment)]
    Posture(PostureSubcommands),
    /// Join the route table with an access log: which routes had no request,
    /// and which requested routes does this build not have?
    ///
    /// Compiles the app, lists its routes, and counts the requests of each
    /// one in Autumn's access log (JSON or text). Prints the routes with
    /// requests, the routes with none, and the requested routes that are not
    /// in this build. Give it the log of the running release before you
    /// deploy: the last group is the callers the deploy would break. A
    /// renamed parameter is not a missing route. Exits 0, or 2 when a
    /// requested route is missing, or 1 when the log or the routes cannot be
    /// read.
    ///
    /// # Examples
    ///
    ///   autumn routes usage --log app.log
    ///   kubectl logs -l app=shop --tail=-1 | autumn routes usage --log -
    ///   autumn routes usage --log app.log --routes routes.json --ignore /beta
    #[command(verbatim_doc_comment)]
    Usage(RoutesUsageArgs),
}

/// Arguments for `autumn routes usage`.
///
/// A separate `Args` struct for the same reason as [`CacheAuditArgs`]: it
/// keeps clap's derive frame small.
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
pub struct RoutesUsageArgs {
    /// The access log. `-` reads standard input.
    #[arg(long, value_name = "FILE")]
    pub log: PathBuf,
    /// Read the routes from this file (the output of `autumn routes --format
    /// json`) and do not build the app.
    #[arg(
        long,
        value_name = "FILE",
        conflicts_with_all = ["features", "all_features", "no_default_features", "release", "profile"]
    )]
    pub routes: Option<PathBuf>,
    /// The routes of the release that wrote the log (its `autumn routes
    /// --format json`). A requested path it does not list either is an
    /// endpoint `autumn routes` cannot see, such as MCP or a raw router, and
    /// is not reported as missing.
    #[arg(long, value_name = "FILE")]
    pub old_routes: Option<PathBuf>,
    /// Do not report missing routes under this path prefix (repeatable), for
    /// a route removed on purpose.
    #[arg(long, value_name = "PREFIX")]
    pub ignore: Vec<String>,
    /// Package to inspect (for workspaces).
    #[arg(short, long)]
    pub package: Option<String>,
    /// Binary target to inspect (for packages with multiple bin targets).
    #[arg(long, value_name = "BIN")]
    pub bin: Option<String>,
    /// Cargo features to build the app with. Repeat the flag or give a
    /// comma-separated list. A route behind a feature that is not enabled
    /// counts as missing.
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Build the app with all Cargo features enabled.
    #[arg(long)]
    pub all_features: bool,
    /// Build the app without default Cargo features.
    #[arg(long)]
    pub no_default_features: bool,
    /// List the routes of the release build.
    #[arg(long, conflicts_with = "profile")]
    pub release: bool,
    /// List the routes of the build with this Cargo profile.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,
}

/// Subcommands for `autumn routes posture` (issue #1624).
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum PostureSubcommands {
    /// Diff two security posture manifests and gate on surface widening.
    ///
    /// Exits 0 when nothing widened (or the widening is acknowledged), 1 when a
    /// widening is unacknowledged, and 2 on a usage or I/O problem — so CI can
    /// tell "this PR widens the surface" from "the tool could not run".
    ///
    /// A widening blocks until someone comments the marker the report prints:
    ///
    ///   /ack-posture <digest>  optional reason
    ///
    /// The digest binds the acknowledgment to that exact set of widenings, so
    /// pushing unrelated commits keeps it valid while a *new* widening
    /// re-blocks.
    #[command(verbatim_doc_comment)]
    Diff {
        /// The previously accepted manifest (e.g. the base branch's copy).
        #[arg(long, value_name = "PATH")]
        base: String,
        /// The manifest for this commit, as built by `autumn routes audit`.
        #[arg(long, value_name = "PATH")]
        head: String,
        /// Output format: `markdown` (default), `text`, or `json`.
        #[arg(long, default_value = "markdown", value_name = "FORMAT")]
        format: String,
        /// Also write the rendered report to this path.
        #[arg(long, value_name = "PATH")]
        output: Option<String>,
        /// An acknowledgment digest, without the comment ceremony (repeatable).
        #[arg(long, value_name = "DIGEST")]
        ack: Vec<String>,
        /// File of pull-request comments, divided by
        /// `<!-- autumn:ack-source -->` lines. Prefer `--ack-dir`.
        ///
        /// This command does no authorization. The workflow must give it only
        /// comments from people with write permission.
        #[arg(long, value_name = "PATH")]
        ack_file: Option<String>,
        /// Directory of pull-request comments, one file per comment, to scan
        /// for `/ack-posture` markers. Each file is parsed alone, so comment
        /// text cannot fake a comment boundary. This command does no
        /// authorization.
        #[arg(long, value_name = "DIR")]
        ack_dir: Option<String>,
        /// Treat a missing base manifest as "no baseline yet" (exit 0) instead
        /// of an error. What a repository enabling the gate wants on its first
        /// run.
        #[arg(long)]
        allow_missing_base: bool,
    },
    /// Print a manifest's posture digest — the number a release records.
    ///
    /// Computed over the manifest's security-relevant content only, so a
    /// handler rename or a moved line does not change it.
    Digest {
        /// Manifest to digest.
        #[arg(long, value_name = "PATH")]
        manifest: String,
        /// Output format: `text` (default) or `json`.
        #[arg(long, default_value = "text", value_name = "FORMAT")]
        format: String,
    },
    /// Verify a shipped manifest is the acknowledged one, and genuinely signed.
    ///
    /// Two checks: the posture digest matches what CI acknowledged, and
    /// `gh attestation verify` accepts the file (the same keyless Sigstore
    /// pipeline the rest of the supply chain uses — see
    /// docs/guide/supply-chain.md).
    Verify {
        /// Manifest to verify.
        #[arg(long, value_name = "PATH")]
        manifest: String,
        /// The digest recorded when the posture was acknowledged.
        #[arg(long, value_name = "DIGEST")]
        expect_digest: Option<String>,
        /// `owner/repo` whose CI minted the attestation.
        #[arg(long, value_name = "OWNER/REPO")]
        repo: Option<String>,
        /// Skip the signature check. Air-gapped hosts only — it is reported as
        /// waived, never as passed.
        #[arg(long)]
        skip_signature: bool,
    },
}

/// Arguments for [`CacheSubcommands::Audit`].
///
/// A separate `Args` struct rather than inline variant fields, for the same
/// reason as `UpgradeArgs`: clap's derive builds every inline field of every
/// variant inside one `Commands::augment_subcommands` frame, and that frame is
/// already within a kilobyte of libtest's 2 MiB thread stack. Five more inline
/// fields is exactly the kind of increment that decides whether the
/// argument-parsing tests overflow, so this command keeps its share out of the
/// shared frame: an `Args` struct gets its own `CacheAuditArgs::augment_args`
/// frame, which pops before the next variant is built.
///
/// [`CacheSubcommands::Audit`]: super::site_args::CacheSubcommands::Audit
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent CLI flags, not a state machine
pub struct CacheAuditArgs {
    /// Package to inspect (for workspaces).
    #[arg(short, long)]
    pub package: Option<String>,
    /// Binary target to inspect (for packages with multiple bin targets).
    #[arg(long, value_name = "BIN")]
    pub bin: Option<String>,
    /// Write the JSON cache-coherence manifest to this file path.
    #[arg(long, value_name = "PATH")]
    pub manifest: Option<String>,
    /// Emit the JSON manifest to stdout instead of the human report.
    #[arg(long)]
    pub json: bool,
    /// Also fail when a cached read's dependency set could not be established
    /// (the default only warns, so the gate never cries wolf).
    #[arg(long)]
    pub strict: bool,
    /// Cargo features to build the audited binary with (repeatable; a
    /// comma-separated list also works). A `#[cached]` read or `#[repository]`
    /// write behind a feature the build does not enable is not compiled in, so
    /// it cannot appear in the manifest — audit the feature set you deploy.
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Build the audited binary with all Cargo features enabled.
    #[arg(long)]
    pub all_features: bool,
    /// Build the audited binary without default Cargo features.
    #[arg(long)]
    pub no_default_features: bool,
    /// Audit the release binary rather than the debug one (issue #2363).
    ///
    /// The manifest describes the binary that produced it: a `#[cached]` read
    /// behind `#[cfg(not(debug_assertions))]` exists only in a release build.
    /// Audit the profile you deploy.
    #[arg(long, conflicts_with = "profile")]
    pub release: bool,
    /// Audit the binary built under this Cargo profile (a custom
    /// `[profile.<NAME>]` builds into `target/<NAME>`; `dev` into
    /// `target/debug`).
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,
}

/// Arguments for `autumn routes audit`.
///
/// A separate `Args` struct for the same reason as [`CacheAuditArgs`]: it
/// keeps clap's derive frame small.
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent CLI flags, not a state machine
pub struct RoutesAuditArgs {
    /// Package to inspect (for workspaces).
    #[arg(short, long)]
    pub package: Option<String>,
    /// Binary target to inspect (for packages with multiple bin targets).
    #[arg(long, value_name = "BIN")]
    pub bin: Option<String>,
    /// Write the JSON security manifest to this file path.
    #[arg(long, value_name = "PATH")]
    pub manifest: Option<String>,
    /// Emit the JSON manifest to stdout instead of the human summary.
    #[arg(long)]
    pub json: bool,
    /// Reserved for tightening the gate; fail-on-unclassified is already the
    /// default behavior.
    #[arg(long)]
    pub strict: bool,
    /// Cargo features to build the audited binary with. Repeat the flag or
    /// give a comma-separated list. A route behind a feature that the build
    /// does not enable is not in the manifest.
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Build the audited binary with all Cargo features enabled.
    #[arg(long)]
    pub all_features: bool,
    /// Build the audited binary without default Cargo features.
    #[arg(long)]
    pub no_default_features: bool,
    /// Audit the release build. A route behind
    /// `#[cfg(not(debug_assertions))]` is only in a release build.
    #[arg(long, conflicts_with = "profile")]
    pub release: bool,
    /// Audit the binary built with this Cargo profile. You cannot use it
    /// with `--release`.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,
}

/// Arguments for `autumn data-flow`.
///
/// A separate `Args` struct for the same reason as [`CacheAuditArgs`]: clap's
/// derive builds every inline variant field inside one
/// `Commands::augment_subcommands` frame, which is already close to libtest's
/// thread-stack limit.
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent CLI flags, not a state machine
pub struct DataFlowArgs {
    /// Package to inspect (for workspaces).
    #[arg(short, long)]
    pub package: Option<String>,
    /// Binary target to inspect (for packages with multiple bin targets).
    #[arg(long, value_name = "BIN")]
    pub bin: Option<String>,
    /// Write the JSON data-flow manifest to this file path.
    #[arg(long, value_name = "PATH")]
    pub manifest: Option<String>,
    /// Emit the JSON manifest to stdout instead of the human report.
    #[arg(long)]
    pub json: bool,
    /// Compare against a committed manifest and exit non-zero on drift, so a
    /// new release edge has to be reviewed rather than merged silently.
    #[arg(long, value_name = "PATH")]
    pub check: Option<String>,
    /// Cargo features to build the inspected binary with (repeatable; a
    /// comma-separated list also works). A `#[classified]` column or a
    /// declassification boundary behind a feature the build does not enable is
    /// not compiled in, so it cannot appear in the manifest.
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Build the inspected binary with all Cargo features enabled.
    #[arg(long)]
    pub all_features: bool,
    /// Build the inspected binary without default Cargo features.
    #[arg(long)]
    pub no_default_features: bool,
    /// Audit the release binary rather than the debug one.
    ///
    /// The manifest describes the binary that produced it, and a debug binary
    /// is not the one that ships: a classified column or a declassification
    /// boundary behind `#[cfg(not(debug_assertions))]` exists only in the
    /// release build. Run `--check` in CI under the profile you deploy.
    #[arg(long)]
    pub release: bool,
}

/// Arguments for `autumn agents manifest`.
///
/// A separate `Args` struct for the same reason as [`DataFlowArgs`]: clap's
/// derive builds every inline variant field inside one
/// `Commands::augment_subcommands` frame, which is already close to libtest's
/// thread-stack limit.
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent CLI flags, not a state machine
pub struct AgentsManifestArgs {
    /// Package to inspect (for workspaces).
    #[arg(short, long)]
    pub package: Option<String>,
    /// Binary target to inspect (for packages with multiple bin targets).
    #[arg(long, value_name = "BIN")]
    pub bin: Option<String>,
    /// Write the JSON agent-authority manifest to this file path.
    #[arg(long, value_name = "PATH")]
    pub manifest: Option<String>,
    /// Emit the JSON manifest to stdout instead of the human report.
    #[arg(long)]
    pub json: bool,
    /// Compare against a committed manifest and exit non-zero on drift, so a
    /// widened authority envelope has to be reviewed rather than merged
    /// silently.
    ///
    /// This is the CI gate. Every check this command performs beyond the
    /// compiler's own — drift, mutating tools with no envelope, actions nothing
    /// can undo and nothing records, and routes naming an authority nothing
    /// registered — runs only under `--check`. Without it the command reports
    /// and warns but never fails, so a run that does not pass `--check` proves
    /// nothing. Wire `autumn agents manifest --check <path>` into CI next to
    /// `autumn data-flow --check`, and commit the manifest it writes with
    /// `--manifest <path>`.
    #[arg(long, value_name = "PATH")]
    pub check: Option<String>,
    /// Let `--check` pass with MCP-exposed mutating tools that carry no
    /// authority envelope.
    ///
    /// Adoption is incremental and `#[repository(api, mcp)]` generates CRUD
    /// tools with no annotation site, so the hatch exists — but it is a flag,
    /// never a default: a mutating tool an agent can call with nothing declared
    /// about it is what this command exists to surface. Allowed tools are still
    /// listed.
    ///
    /// `requires = "check"`: the gate it relaxes only runs under `--check`, so
    /// passing it alone means nothing. Saying so is better than accepting it
    /// silently and leaving the author believing a gate was waived.
    #[arg(long, requires = "check")]
    pub allow_ungoverned: bool,
    /// Let `--check` pass when no agent audit sink is configured even though
    /// the binary can take an action nothing can undo.
    ///
    /// The one combination the runtime cannot catch: with no sink installed the
    /// audit write trivially succeeds, so the fail-closed refusal never fires
    /// and the invocation leaves no trace at all. A development binary
    /// legitimately has no sink, so the hatch exists — but the default is to
    /// fail, because "irreversible and unrecorded" is not a state to discover
    /// afterwards.
    ///
    /// `requires = "check"`, for the same reason as `--allow-ungoverned`.
    #[arg(long, requires = "check")]
    pub allow_unaudited: bool,
    /// Cargo features to build the inspected binary with (repeatable; a
    /// comma-separated list also works). An `#[agent_operable]` action or a
    /// grant behind a feature the build does not enable is not compiled in, so
    /// it cannot appear in the manifest.
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Build the inspected binary with all Cargo features enabled.
    #[arg(long)]
    pub all_features: bool,
    /// Build the inspected binary without default Cargo features.
    #[arg(long)]
    pub no_default_features: bool,
    /// Audit the release binary rather than the debug one.
    ///
    /// The manifest describes the binary that produced it, and a debug binary
    /// is not the one that ships: an action or a grant behind
    /// `#[cfg(not(debug_assertions))]` exists only in the release build. Run
    /// `--check` in CI under the profile you deploy.
    #[arg(long)]
    pub release: bool,
}

/// Arguments for `autumn graph` (issue #1747).
///
/// A separate `Args` struct for the same reason as [`AgentsManifestArgs`]:
/// clap's derive builds every inline variant field inside one
/// `Commands::augment_subcommands` frame, which is already close to libtest's
/// thread-stack limit.
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent CLI flags, not a state machine
pub struct GraphArgs {
    /// Package to inspect (for workspaces).
    #[arg(short, long)]
    pub package: Option<String>,
    /// Binary target to inspect (for packages with multiple bin targets).
    #[arg(long, value_name = "BIN")]
    pub bin: Option<String>,
    /// Write the JSON architecture graph to this file path.
    #[arg(long, value_name = "PATH")]
    pub manifest: Option<String>,
    /// Emit the JSON graph to stdout instead of the human report.
    ///
    /// Only meaningful for `show`: `touches` and `impact` are answers, not
    /// documents.
    #[arg(long)]
    pub json: bool,
    /// Compare against a committed graph and exit non-zero on drift, so a
    /// route that quietly lost its access to a table — or a declared element
    /// that vanished from the graph — has to be reviewed rather than merged
    /// silently. This is the CI gate.
    #[arg(long, value_name = "PATH")]
    pub check: Option<String>,
    /// Cargo features to build the inspected binary with (repeatable; a
    /// comma-separated list also works). A model, route or job behind a
    /// feature the build does not enable is not compiled in, so it cannot
    /// appear in the graph.
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Build the inspected binary with all Cargo features enabled.
    #[arg(long)]
    pub all_features: bool,
    /// Build the inspected binary without default Cargo features.
    #[arg(long)]
    pub no_default_features: bool,
    /// Inspect the release binary rather than the debug one.
    ///
    /// The graph describes the binary that produced it, and a debug binary is
    /// not the one that ships: an element behind `#[cfg(not(debug_assertions))]`
    /// exists only in the release build. Run `--check` in CI under the profile
    /// you deploy.
    #[arg(long)]
    pub release: bool,
}

/// Arguments for `autumn graph check-boundaries` (issue #3549).
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent CLI flags, not a state machine
pub struct CheckBoundariesArgs {
    /// The file that declares the boundaries.
    #[arg(long, value_name = "PATH", default_value = "boundaries.toml")]
    pub config: String,
    /// Check this committed graph instead of building the app.
    #[arg(long, value_name = "PATH")]
    pub graph: Option<String>,
    /// The baseline of known violations. Overrides `baseline` in the config.
    #[arg(long, value_name = "PATH")]
    pub baseline: Option<String>,
    /// Write the current violations to the baseline and exit 0.
    #[arg(long, conflicts_with = "json")]
    pub update_baseline: bool,
    /// Print the result as JSON.
    #[arg(long)]
    pub json: bool,
    /// Package to inspect (for workspaces).
    #[arg(short, long)]
    pub package: Option<String>,
    /// Binary target to inspect (for packages with multiple bin targets).
    #[arg(long, value_name = "BIN")]
    pub bin: Option<String>,
    /// Cargo features to build the inspected binary with (repeatable).
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Build the inspected binary with all Cargo features enabled.
    #[arg(long)]
    pub all_features: bool,
    /// Build the inspected binary without default Cargo features.
    #[arg(long)]
    pub no_default_features: bool,
    /// Inspect the release binary rather than the debug one.
    #[arg(long)]
    pub release: bool,
}
