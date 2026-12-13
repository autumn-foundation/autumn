mod aws_app_runner;
mod aws_ecs;
mod aws_workflow;
mod azure;
mod azure_cutover;
mod azure_cutover_credentials;
mod azure_cutover_ingress;
mod azure_cutover_revisions;
mod azure_cutover_script;
mod azure_workflow;
mod dockerfile;
mod fly_compose;
mod gcp_cloud_run;
mod gcp_workflow;
mod kubernetes;
mod project_files;
mod topology;

use super::Workers::{InWeb, Split};
use super::*;
use tempfile::TempDir;

// Helpers that more than one test module calls.
#[cfg(unix)]
use self::azure_cutover::{run_azure_cutover, run_azure_cutover_with_args};
#[cfg(unix)]
use self::azure_cutover_ingress::credentials_body;

fn make_project(tmp: &TempDir, name: &str) -> std::path::PathBuf {
    let dir = tmp.path().to_path_buf();
    fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n"),
    )
    .unwrap();
    dir
}
