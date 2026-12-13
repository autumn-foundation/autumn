//! Arguments of `aeo`, `schema-org`, `agents`, `cache`, `i18n`, `a11y`, `lifecycle` and `search`.

use clap::Subcommand;

use crate::schema_org;

use super::audit_args::{AgentsManifestArgs, CacheAuditArgs};

/// Subcommands for `autumn aeo`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum AeoSubcommands {
    /// Print the DNS-AID records to publish for this site.
    ///
    /// Reads `[seo] base_url` from `autumn.toml` when `--base-url` is not
    /// given. Sign the zone with DNSSEC.
    Dns {
        /// Site base URL, e.g. `https://example.com`.
        #[arg(long)]
        base_url: Option<String>,
        /// MCP mount path, when the app serves MCP (e.g. `/mcp`).
        #[arg(long)]
        mcp_path: Option<String>,
        /// Record TTL in seconds.
        #[arg(long, default_value_t = 3600)]
        ttl: u32,
        /// Profile whose `autumn.toml` overlay to read (default: the active
        /// profile).
        #[arg(long)]
        profile: Option<String>,
    },
}

/// Subcommands for `autumn schema-org`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum SchemaOrgSubcommands {
    /// List the schema.org types the CLI knows. `*` marks a Google rich
    /// result.
    List {
        /// Output format.
        #[arg(long, value_enum, default_value_t = schema_org::Format::Text)]
        format: schema_org::Format,
    },
    /// Show a type's properties, what Google requires and recommends, and
    /// the scaffold columns it seeds.
    Show {
        /// The type, e.g. `Recipe` (case-insensitive).
        #[arg(value_name = "TYPE")]
        name: String,
        /// Also list every inherited property.
        #[arg(long)]
        all: bool,
        /// Output format.
        #[arg(long, value_enum, default_value_t = schema_org::Format::Text)]
        format: schema_org::Format,
    },
    /// Audit the JSON-LD of pages: http(s) URLs, HTML files, or directories
    /// of HTML files (such as the `dist/` of `autumn build`). Exits 1 on an
    /// error, or on a warning with `--strict`.
    Audit {
        /// URLs, HTML files or directories.
        #[arg(value_name = "URL|FILE|DIR", required = true)]
        targets: Vec<String>,
        /// Fail on warnings too: unknown properties, wrong values, and
        /// properties Google recommends.
        #[arg(long)]
        strict: bool,
        /// Output format.
        #[arg(long, value_enum, default_value_t = schema_org::Format::Text)]
        format: schema_org::Format,
    },
}

/// Subcommands for `autumn agents`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum AgentsSubcommands {
    /// Emit the agent-authority manifest (#1691) and check it for drift.
    Manifest(AgentsManifestArgs),
}

/// Subcommands for `autumn cache`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum CacheSubcommands {
    /// Prove cached reads are never left stale by a repository write (#1716).
    ///
    /// Compiles the app, reads back the cache-coherence manifest the framework
    /// assembles from every `#[cached]` read and every `#[repository]` write it
    /// links, and exits non-zero when a mutation's model appears in a cached
    /// read's dependency set with no invalidation covering the pair — naming
    /// the read, the mutation and the shared model. This is the CI gate.
    Audit(CacheAuditArgs),
}

/// Subcommands for `autumn i18n`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum I18nSubcommands {
    /// Compare translation keys referenced in code against each `i18n/*.ftl`
    /// locale, reporting missing, untranslated, and unused keys. Exits
    /// non-zero when any locale is missing a referenced key (CI-friendly).
    Check {
        /// Output format: `text` (default) or `json`.
        #[arg(long, default_value = "text", value_name = "FORMAT")]
        format: String,
        /// Treat untranslated/unused warnings as failures (exit non-zero).
        #[arg(long)]
        strict: bool,
    },
}

/// Subcommands for `autumn a11y`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum A11ySubcommands {
    /// Statically audit raw `html!` markup for accessibility violations that
    /// bypass the typed `autumn_web::a11y` primitives. Scans project `.rs`
    /// files, reports WCAG-keyed findings, and exits non-zero when any are
    /// found (CI-friendly). Code using the typed primitives is proven at
    /// compile time and is intentionally not re-scanned.
    Verify {
        /// Project root to scan (defaults to the current directory).
        #[arg(value_name = "PATH", default_value = ".")]
        path: String,
        /// Output format: `text` (default) or `json`.
        #[arg(long, default_value = "text", value_name = "FORMAT")]
        format: String,
        /// Lower the failure threshold so any finding (Moderate and above)
        /// fails, consistent with `autumn i18n check --strict`.
        #[arg(long)]
        strict: bool,
        /// Cargo features to turn on, in addition to the default features. A
        /// name is on in each crate that declares it. `pkg/feat` names one
        /// crate. Repeat the flag or give a comma-separated list. An item or a
        /// call under a `#[cfg(feature = "…")]` that is off does not attribute
        /// a route. Features change only the route attribution, not the
        /// findings or the exit code.
        #[arg(long, value_name = "FEATURES")]
        features: Vec<String>,
        /// Turn on every feature that the manifest declares, and the implicit
        /// feature of each optional dependency that no `dep:` entry names.
        #[arg(long)]
        all_features: bool,
        /// Do not turn on the `[features] default` set.
        #[arg(long)]
        no_default_features: bool,
    },
}

/// Subcommands for `autumn lifecycle`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum LifecycleSubcommands {
    /// Statically verify the soundness of every `#[lifecycle]` state machine in
    /// the project: existence of every referenced state, reachability of every
    /// state from the initial state, and that every reachable non-terminal state
    /// can reach some terminal state. Exits non-zero when any lifecycle is
    /// unsound (CI-friendly).
    ///
    /// The `#[lifecycle]` macro proves the same properties at compile time. This
    /// pass adds a whole-workspace report without a build, and the
    /// machine-readable artifact behind `--format json`.
    ///
    /// Note: this is a best-effort source scanner — it resolves bare, qualified,
    /// and same-module-aliased `#[lifecycle]` attributes, but not cross-file or
    /// glob-reexport aliases (tracked in #1925). A lifecycle it skips is still
    /// proven by the compiler.
    Check {
        /// Project root to scan (defaults to the current directory).
        #[arg(value_name = "PATH", default_value = ".")]
        path: String,
        /// Output format: `text` (default) or `json`.
        #[arg(long, default_value = "text", value_name = "FORMAT")]
        format: String,
    },
    /// Emit a lifecycle diagram for every `#[lifecycle]` state machine, in
    /// Graphviz DOT or Mermaid `stateDiagram-v2` form (highlighting the initial
    /// and terminal states).
    Diagram {
        /// Project root to scan (defaults to the current directory).
        #[arg(value_name = "PATH", default_value = ".")]
        path: String,
        /// Diagram format: `mermaid` (default) or `dot`.
        #[arg(long, default_value = "mermaid", value_name = "FORMAT")]
        format: String,
        /// Write the diagram(s) to this file instead of stdout.
        #[arg(long, value_name = "FILE")]
        out: Option<String>,
    },
}

/// Subcommands for `autumn search`.
#[derive(Subcommand)]
pub enum SearchSubcommands {
    /// Rebuild search indexes from the system of record.
    ///
    /// Runs the application binary with `AUTUMN_SEARCH_BACKFILL` set, which
    /// makes `autumn-search`'s startup hook run a full backfill and exit
    /// instead of serving traffic. Only the app knows which models are
    /// searchable and which backend/embedder are installed, so the reindex has
    /// to run inside it — the same technique `autumn jobs manifest` uses.
    ///
    /// # Examples
    ///
    ///   autumn search reindex
    ///   autumn search reindex --index articles
    ///   autumn search reindex --purge
    ///   autumn search reindex --profile prod
    #[command(verbatim_doc_comment)]
    Reindex {
        /// Index to rebuild. Omit to rebuild every registered index.
        #[arg(long)]
        index: Option<String>,

        /// Profile whose `[search]` configuration to rebuild against
        /// (`dev`, `prod`, or a custom name).
        ///
        /// The reindex runs the application binary, and that binary resolves
        /// its own `[search]` section — including `[profile.<name>.search]`.
        /// The CLI builds a DEBUG binary, which core reads as `dev` when no
        /// selector is set, so rebuilding a production index requires saying
        /// so. Forwarded as `AUTUMN_ENV`.
        #[arg(long)]
        profile: Option<String>,

        /// Clear each index before rebuilding it.
        ///
        /// Use after a schema change, when documents the source no longer
        /// produces would otherwise survive. Searches return nothing until the
        /// rebuild finishes.
        #[arg(long)]
        purge: bool,

        /// Package to run (for workspaces).
        #[arg(long)]
        package: Option<String>,

        /// Binary target to run (for packages with multiple bin targets).
        #[arg(long)]
        bin: Option<String>,
    },
}
