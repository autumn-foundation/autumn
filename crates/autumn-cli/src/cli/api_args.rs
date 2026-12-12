//! Arguments of `graph`, `openapi` and `contracts`.

use std::path::PathBuf;

use clap::Subcommand;

use crate::{contracts, routes};

use super::audit_args::{CheckBoundariesArgs, GraphArgs};

/// Subcommands for `autumn graph`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum GraphSubcommands {
    /// Print the whole architecture graph.
    Show(GraphArgs),
    /// Which routes and jobs touch a model, table or repository.
    Touches {
        /// Model name, table name, repository trait, or generated `Pg*` type.
        name: String,
        #[command(flatten)]
        args: GraphArgs,
    },
    /// What a change to a model, table or repository would affect.
    Impact {
        /// Model name, table name, repository trait, or generated `Pg*` type.
        name: String,
        #[command(flatten)]
        args: GraphArgs,
    },
    /// Fail when code in one boundary reaches a table another boundary owns.
    CheckBoundaries(CheckBoundariesArgs),
}

/// Arguments for `autumn openapi export`.
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent CLI flags, not a state machine
pub struct OpenApiExportArgs {
    /// Package to inspect (for workspaces).
    #[arg(short, long)]
    pub package: Option<String>,
    /// Binary target to inspect (for packages with multiple bin targets).
    #[arg(long, value_name = "BIN")]
    pub bin: Option<String>,
    /// Write the document to this path instead of stdout.
    #[arg(long, value_name = "PATH")]
    pub out: Option<PathBuf>,
    /// Compare a fresh export against this committed document and exit
    /// non-zero on drift, so an unreviewed contract change fails CI.
    ///
    /// Comparison is on parsed JSON, not bytes, so reindenting the committed
    /// file is not a failure. Takes precedence over `--out`.
    #[arg(long, value_name = "PATH")]
    pub check: Option<PathBuf>,
    /// Fail when any component schema exports as an opaque `{"type":"object"}`.
    ///
    /// Those are the types with no `#[derive(OpenApiSchema)]` and no registered
    /// schema: they reach a generated client as `unknown`/`serde_json::Value`,
    /// so a spec meant to drive codegen should not contain them. Reported
    /// either way; this makes it a gate.
    #[arg(long)]
    pub strict: bool,
    /// Cargo features to build the app with (repeatable).
    #[arg(long = "features", value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Build with `--all-features`.
    #[arg(long)]
    pub all_features: bool,
    /// Build with `--no-default-features`.
    #[arg(long)]
    pub no_default_features: bool,
    /// Export from the release build rather than the debug one.
    ///
    /// A route or schema gated behind `#[cfg(not(debug_assertions))]` exists
    /// only in the release binary, so a debug export can describe a contract
    /// the deployed build does not serve. Use this wherever `--check` is
    /// gating the shipped artifact.
    #[arg(long)]
    pub release: bool,
}

/// Subcommands for `autumn openapi`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum OpenApiSubcommands {
    /// Emit the app's `OpenAPI` 3.1 document without booting it.
    Export(OpenApiExportArgs),
}

/// The crates and features the wire-contract pass checks.
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
pub struct ContractsPassArgs {
    /// Check only this package (repeatable). The default is the workspace.
    #[arg(long = "package", short = 'p', value_name = "PACKAGE")]
    pub package: Vec<String>,
    /// Extra Cargo features (comma- or space-separated; repeatable).
    #[arg(long, value_name = "FEATURES")]
    pub features: Vec<String>,
    /// Build with `--all-features`.
    #[arg(long)]
    pub all_features: bool,
    /// Build with `--no-default-features`.
    #[arg(long)]
    pub no_default_features: bool,
}

impl ContractsPassArgs {
    pub fn into_pass(self) -> contracts::PassOptions {
        contracts::PassOptions {
            packages: self.package,
            features: routes::CargoFeatures {
                features: self.features,
                all: self.all_features,
                no_default: self.no_default_features,
            },
        }
    }
}

/// The schema options of `autumn contracts export`: `--proto` or `--avro`.
// Each bool is one CLI flag.
#[allow(clippy::struct_excessive_bools)]
#[derive(clap::Args, Clone, Debug, PartialEq, Eq)]
#[command(group(clap::ArgGroup::new("schema").args(["proto", "avro"])))]
pub struct ContractsSchemaArgs {
    /// Write protobuf schemas to `--out <DIR>` instead of the bundle.
    #[arg(long, requires = "out")]
    pub proto: bool,
    /// The lock file of protobuf field numbers. Commit it. The default is
    /// `proto.lock` beside the `--out` directory.
    #[arg(long, value_name = "PATH", requires = "proto")]
    pub lock: Option<PathBuf>,
    /// Write nothing. Exit 1 when the lock or a schema file would change.
    #[arg(long, requires = "schema")]
    pub check: bool,
    /// Add `google.api.http` options to each rpc.
    #[arg(long, requires = "proto")]
    pub http_annotations: bool,
    /// Map a `date-time` string to `google.protobuf.Timestamp`.
    #[arg(long, requires = "proto")]
    pub well_known_types: bool,
    /// Write Avro schemas (`.avsc`) to `--out <DIR>`: one per event topic.
    #[arg(
        long,
        requires = "out",
        conflicts_with_all = ["proto", "lock", "http_annotations", "well_known_types"]
    )]
    pub avro: bool,
    /// With `--avro`, also write the request and response body of each
    /// endpoint.
    #[arg(long, requires = "avro")]
    pub endpoints: bool,
}

impl ContractsSchemaArgs {
    pub fn into_proto(self) -> Option<contracts::ProtoArgs> {
        self.proto.then_some(contracts::ProtoArgs {
            lock: self.lock,
            check: self.check,
            options: contracts::proto::ProtoOptions {
                http_annotations: self.http_annotations,
                well_known_types: self.well_known_types,
            },
        })
    }

    pub const fn to_avro(&self) -> Option<contracts::AvroArgs> {
        if !self.avro {
            return None;
        }
        Some(contracts::AvroArgs {
            check: self.check,
            options: contracts::avro::AvroOptions {
                endpoints: self.endpoints,
            },
        })
    }
}

/// Subcommands for `autumn contracts`.
#[derive(Subcommand, Clone, Debug, PartialEq, Eq)]
pub enum ContractsSubcommands {
    /// Write the wire-contract bundle of the current build.
    ///
    /// Runs a dedicated `cargo check` pass, so a cached build cannot leave a
    /// descriptor out. The bundle is sorted JSON. Two exports of the same
    /// source give the same bytes. Store it with each release.
    ///
    /// With `--proto`, write protobuf schemas for consumers outside the
    /// workspace instead: one file per service, one per crate for events,
    /// and a `buf.yaml`. The lock file keeps each field number.
    ///
    /// With `--avro`, write one Avro schema per event topic instead.
    /// `--endpoints` adds the request and response bodies.
    Export {
        /// Write the bundle to this file. The default is stdout. With
        /// `--proto` or `--avro`, write the schema files to this directory.
        #[arg(long, value_name = "PATH")]
        out: Option<PathBuf>,
        /// Use this bundle file, or join the descriptors in this directory.
        /// No build runs, and there is no dependency graph.
        #[arg(long, value_name = "BUNDLE|DIR")]
        from: Option<PathBuf>,
        #[command(flatten)]
        proto: ContractsSchemaArgs,
        #[command(flatten)]
        pass: ContractsPassArgs,
    },
    /// Compare the current build with a deployed release.
    ///
    /// Checks both deploy windows: new callees with deployed callers, and new
    /// callers with deployed callees. Exit 0: safe in the declared order.
    /// Exit 1: not safe. Exit 3: safe only in the order the report names.
    /// Exit 4: the check could not run.
    Check {
        /// The deployed release: a bundle file, an http(s) URL, or a git ref.
        #[arg(long, value_name = "BUNDLE|URL|GIT-REF")]
        against: String,
        /// Use this bundle for the current build. The default runs the pass.
        #[arg(long, value_name = "PATH")]
        current: Option<PathBuf>,
        /// The deploy order you plan. `any` needs both windows to be safe.
        #[arg(long, value_enum, default_value_t = contracts::compat::Order::Any)]
        order: contracts::compat::Order,
        /// Accept a plain `http://` URL for `--against`.
        #[arg(long)]
        allow_http: bool,
        #[command(flatten)]
        pass: ContractsPassArgs,
    },
}
