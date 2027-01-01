// A command returns its error to `main`, which is the one place that ends
// the process. A module that still calls `process::exit` allows this lint at
// its top, and a function that still does allows it on itself.
#![deny(clippy::exit)]
// Production code in this crate has no `unwrap()`. Keep it at zero.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

use clap::Parser;

/// The workspace MSRV: `rust-version` in the root `Cargo.toml`. Generated
/// projects pin this toolchain.
pub(crate) const MSRV: &str = env!("CARGO_PKG_RUST_VERSION");

mod a11y;
mod aeo;
mod agents;
mod alert;
mod assets;
mod boundaries;
mod build;
mod built_artifact;
mod cache_audit;
mod canary;
mod canary_verdict;
mod capacity;
mod capacity_driver;
mod capsule;
mod check;
mod cli;
mod cold_start_driver;
mod config;
mod console;
mod contracts;
mod credentials;
mod data;
mod data_capsule;
mod data_flow;
mod db;
mod db_pull;
mod deploy;
mod deps;
mod dev;
mod dev_loop_bench;
mod dev_loop_fixture;
mod dev_loop_scaling;
mod doctor;
mod drain;
mod edge;
mod edge_bundle;
mod edge_scan;
mod exit;
mod experiments;
mod export;
mod flags;
mod fleet;
mod generate;
mod git_root;
mod graph;
mod http;
mod i18n;
mod iroh;
mod jobs;
mod latency_driver;
mod lifecycle;
mod load_shed;
mod log_line;
mod logs_triage;
mod maintenance;
mod migrate;
mod monitor;
mod new;
mod openapi;
mod overload_driver;
mod patch_check;
mod paths;
mod pg;
mod platform;
mod plugin;
mod plugin_check;
mod plugin_sandbox;
mod posture;
mod process;
mod release;
mod release_roles;
mod replay;
mod retention;
mod routes;
mod routes_audit;
mod rust_source;
mod sbom;
mod scaling_driver;
mod schedule;
mod schema;
mod schema_org;
mod search;
mod seed;
mod serve;
mod service;
mod setup;
mod shard;
mod slo;
mod srm;
mod starters;
mod task;
mod test_cmd;
mod text_width;
mod token;
mod upgrade;
mod webhook;

use cli::{Cli, run_command};

fn main() {
    let cli = Cli::parse();
    if let Err(exit) = run_command(cli.command) {
        exit.terminate();
    }
}

#[cfg(all(test, unix))]
mod test_script;
#[cfg(test)]
mod tests;
