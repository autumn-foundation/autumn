//! `autumn task` -- list and run one-off operational tasks.

use std::fmt::Write as _;
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::exit::Exit;
use crate::routes::AppBinaryError;

/// Options controlling `autumn task`.
pub struct TaskOptions<'a> {
    pub package: Option<&'a str>,
    pub bin: Option<&'a str>,
    pub profile: &'a str,
    pub list: bool,
    pub name: Option<&'a str>,
    pub args: &'a [String],
}

#[derive(Debug, Clone, Deserialize)]
pub struct TaskListing {
    pub name: String,
    pub description: String,
}

/// Why `autumn task` failed.
#[derive(Debug, thiserror::Error)]
pub enum TaskError {
    /// The app could not be built or found.
    #[error(transparent)]
    App(#[from] AppBinaryError),
    /// The app binary could not start.
    #[error("Failed to run {}: {source}", binary.display())]
    Spawn {
        /// The binary.
        binary: std::path::PathBuf,
        /// Why it did not start.
        #[source]
        source: std::io::Error,
    },
    /// The app exited non-zero while it listed its tasks.
    #[error("Binary exited with status {0} while listing tasks")]
    ListFailed(std::process::ExitStatus),
    /// The app printed a task listing that is not JSON.
    #[error("Failed to parse task listing JSON: {source}\nRaw output: {raw}")]
    Listing {
        /// The parse error.
        #[source]
        source: serde_json::Error,
        /// What the app printed.
        raw: String,
    },
    /// No task name and no `--list`.
    #[error("autumn task: missing task name\nTry `autumn task --list` to see registered tasks.")]
    MissingName,
    /// The task arguments could not be encoded as JSON.
    #[error("Failed to encode task args: {0}")]
    EncodeArgs(#[source] serde_json::Error),
    /// The task ran and exited non-zero. The task has printed why.
    #[error("task exited with status {0}")]
    TaskFailed(std::process::ExitStatus),
}

impl From<TaskError> for Exit {
    fn from(error: TaskError) -> Self {
        match error {
            TaskError::App(app) => app.into(),
            TaskError::TaskFailed(status) => Self::child(status),
            TaskError::ListFailed(status) => Self::child(status).with_message(error.to_string()),
            other => Self::failure(other.to_string()),
        }
    }
}

/// Run `autumn task`.
///
/// # Errors
///
/// A [`TaskError`] when the app cannot be built or run, or the task fails.
pub fn run(opts: &TaskOptions<'_>) -> Result<(), TaskError> {
    eprintln!("autumn task\n");
    crate::routes::compile_binary(opts.package, opts.bin)?;
    let binary = crate::routes::find_binary(opts.package, opts.bin)?;

    if opts.list {
        list_tasks(&binary, opts)
    } else {
        run_task(&binary, opts)
    }
}

/// Point a one-off task run at the serve daemon's managed-Postgres cluster:
/// share its data dir and, when the cluster is live, attach to it instead of
/// starting a second postmaster on the daemon's locked data dir. A no-op for
/// apps that don't use managed Postgres (the env vars are simply unread).
///
/// `pub` (the enclosing `task` module is private, so this is crate-visible
/// only) so other DB-touching one-shot CLI commands (e.g. `autumn retention
/// --dry-run`) can share it instead of re-deriving the same attach-vs-spawn
/// logic.
pub fn apply_managed_pg_env(cmd: &mut Command, package: Option<&str>) {
    // The attach URL is CLI-to-child plumbing. Clear any inherited value first: the provider
    // checks it before the data dir, so a stale one would win, even when
    // `AUTUMN_MANAGED_PG_DATA_DIR` makes `managed_pg_env` return `None`.
    cmd.env_remove(crate::serve::MANAGED_PG_ATTACH_URL_ENV);
    let Some(env) = crate::serve::managed_pg_env(package) else {
        return;
    };
    cmd.env(crate::serve::MANAGED_PG_DATA_DIR_ENV, &env.data_dir);
    if let Some(url) = env.attach_url {
        cmd.env(crate::serve::MANAGED_PG_ATTACH_URL_ENV, url);
    }
}

/// Selects the task-list one-shot mode in the app.
const LIST_TASKS_ENV: &str = "AUTUMN_LIST_TASKS";
/// Selects the run-task one-shot mode in the app. The value is the task name.
const RUN_TASK_ENV: &str = "AUTUMN_RUN_TASK";

/// Makes the command for `autumn task --list`.
fn list_tasks_command(binary: &std::path::Path, profile: &str) -> Command {
    let mut command = Command::new(binary);
    command
        .env(LIST_TASKS_ENV, "1")
        .env("AUTUMN_ENV", profile)
        .env("AUTUMN_PROFILE", profile)
        .stdout(Stdio::piped())
        // `output()` captures stderr by default. Show the app errors to the user.
        .stderr(Stdio::inherit());
    crate::routes::clear_other_dump_modes(&mut command, LIST_TASKS_ENV);
    command
}

fn spawn_error(binary: &std::path::Path) -> impl FnOnce(std::io::Error) -> TaskError + '_ {
    |source| TaskError::Spawn {
        binary: binary.to_path_buf(),
        source,
    }
}

fn list_tasks(binary: &std::path::Path, opts: &TaskOptions<'_>) -> Result<(), TaskError> {
    let mut command = list_tasks_command(binary, opts.profile);
    apply_managed_pg_env(&mut command, opts.package);
    let output = command.output().map_err(spawn_error(binary))?;

    if !output.status.success() {
        return Err(TaskError::ListFailed(output.status));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let tasks: Vec<TaskListing> =
        serde_json::from_str(&stdout).map_err(|source| TaskError::Listing {
            source,
            raw: stdout.clone().into_owned(),
        })?;

    print_task_table(&tasks);
    Ok(())
}

/// Makes the command for `autumn task <name>`.
///
/// `AppBuilder::run` reads the dump modes and `AUTUMN_LIST_TASKS` before
/// `AUTUMN_RUN_TASK`. This function removes them from the child environment.
/// Thus a value from the parent shell cannot stop the task (#3733).
fn run_task_command(
    binary: &std::path::Path,
    profile: &str,
    name: &str,
    args_json: &str,
) -> Command {
    let mut command = Command::new(binary);
    command
        .env(RUN_TASK_ENV, name)
        .env("AUTUMN_TASK_ARGS_JSON", args_json)
        .env("AUTUMN_ENV", profile)
        .env("AUTUMN_PROFILE", profile)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    crate::routes::clear_other_dump_modes(&mut command, RUN_TASK_ENV);
    command.env_remove(LIST_TASKS_ENV);
    command
}

fn run_task(binary: &std::path::Path, opts: &TaskOptions<'_>) -> Result<(), TaskError> {
    let name = opts.name.ok_or(TaskError::MissingName)?;
    let args_json = serde_json::to_string(opts.args).map_err(TaskError::EncodeArgs)?;

    let mut command = run_task_command(binary, opts.profile, name, &args_json);
    apply_managed_pg_env(&mut command, opts.package);
    let status = command.status().map_err(spawn_error(binary))?;

    if !status.success() {
        return Err(TaskError::TaskFailed(status));
    }
    Ok(())
}

pub fn format_task_table(tasks: &[TaskListing]) -> String {
    if tasks.is_empty() {
        return "No tasks registered.\n".to_string();
    }

    let name_width = tasks
        .iter()
        .map(|task| task.name.len())
        .max()
        .unwrap_or("Name".len())
        .max("Name".len());
    let mut out = String::new();
    let _ = writeln!(out, "{:<name_width$}  Description", "Name");
    let _ = writeln!(out, "{:-<name_width$}  -----------", "");
    for task in tasks {
        let _ = writeln!(out, "{:<name_width$}  {}", task.name, task.description);
    }
    out
}

fn print_task_table(tasks: &[TaskListing]) {
    print!("{}", format_task_table(tasks));
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::Path;

    /// The state of one variable in the child environment.
    #[derive(Debug, PartialEq, Eq)]
    enum Env {
        /// Not touched: the child inherits it.
        Inherited,
        /// Explicitly removed.
        Removed,
        /// Set to a value.
        Set(String),
    }

    fn env_of(command: &Command, var: &str) -> Env {
        match command
            .get_envs()
            .find(|(key, _)| *key == std::ffi::OsStr::new(var))
        {
            None => Env::Inherited,
            Some((_, None)) => Env::Removed,
            Some((_, Some(value))) => Env::Set(value.to_string_lossy().into_owned()),
        }
    }

    fn set(value: &str) -> Env {
        Env::Set(value.to_owned())
    }

    #[test]
    fn run_task_command_clears_inherited_list_tasks() {
        // Tests the fix for #3733. `AppBuilder::run` reads `AUTUMN_LIST_TASKS`
        // first. An inherited value lists the tasks and does not run the task.
        let command = run_task_command(Path::new("app"), "dev", "cleanup", "[]");

        assert_eq!(env_of(&command, "AUTUMN_LIST_TASKS"), Env::Removed);
    }

    #[test]
    fn run_task_command_clears_every_dump_mode() {
        // `AppBuilder::run` reads each dump mode before the task modes (#2370).
        let command = run_task_command(Path::new("app"), "dev", "cleanup", "[]");

        for &var in crate::routes::ALL_DUMP_MODE_ENVS {
            assert_eq!(env_of(&command, var), Env::Removed, "{var} must be removed");
        }
    }

    #[test]
    fn run_task_command_sets_task_name_args_and_profile() {
        let command = run_task_command(Path::new("app"), "prod", "backfill", r#"["--dry-run"]"#);

        assert_eq!(env_of(&command, "AUTUMN_RUN_TASK"), set("backfill"));
        assert_eq!(
            env_of(&command, "AUTUMN_TASK_ARGS_JSON"),
            set(r#"["--dry-run"]"#)
        );
        assert_eq!(env_of(&command, "AUTUMN_ENV"), set("prod"));
        assert_eq!(env_of(&command, "AUTUMN_PROFILE"), set("prod"));
    }

    #[test]
    fn list_tasks_command_clears_every_dump_mode_and_keeps_its_own() {
        let command = list_tasks_command(Path::new("app"), "staging");

        for &var in crate::routes::ALL_DUMP_MODE_ENVS {
            assert_eq!(env_of(&command, var), Env::Removed, "{var} must be removed");
        }
        assert_eq!(env_of(&command, "AUTUMN_LIST_TASKS"), set("1"));
        assert_eq!(env_of(&command, "AUTUMN_ENV"), set("staging"));
        assert_eq!(env_of(&command, "AUTUMN_PROFILE"), set("staging"));
    }

    #[test]
    fn format_task_table_includes_names_and_descriptions() {
        let table = format_task_table(&[
            TaskListing {
                name: "cleanup".to_string(),
                description: "Clean stale rows".to_string(),
            },
            TaskListing {
                name: "backfill".to_string(),
                description: "Backfill values".to_string(),
            },
        ]);

        assert!(table.contains("cleanup"));
        assert!(table.contains("Clean stale rows"));
        assert!(table.contains("backfill"));
        assert!(table.contains("Backfill values"));
    }

    #[test]
    fn missing_name_exits_1_with_a_hint() {
        let exit = Exit::from(TaskError::MissingName);
        assert_eq!(exit.code(), 1);
        assert_eq!(
            exit.message(),
            Some(
                "autumn task: missing task name\n\
                 Try `autumn task --list` to see registered tasks."
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_task_exits_with_its_code_and_no_message() {
        use std::os::unix::process::ExitStatusExt as _;
        let exit = Exit::from(TaskError::TaskFailed(std::process::ExitStatus::from_raw(
            7 << 8,
        )));
        assert_eq!(exit.code(), 7);
        assert_eq!(exit.message(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_listing_exits_with_its_code_and_names_it() {
        use std::os::unix::process::ExitStatusExt as _;
        let exit = Exit::from(TaskError::ListFailed(std::process::ExitStatus::from_raw(
            3 << 8,
        )));
        assert_eq!(exit.code(), 3);
        assert_eq!(
            exit.message(),
            Some("Binary exited with status exit status: 3 while listing tasks")
        );
    }

    fn opts<'a>(name: Option<&'a str>, args: &'a [String]) -> TaskOptions<'a> {
        TaskOptions {
            package: None,
            bin: None,
            profile: "dev",
            list: name.is_none(),
            name,
            args,
        }
    }

    #[cfg(unix)]
    #[test]
    fn list_tasks_reports_a_failed_listing_with_its_status() {
        let error = list_tasks(Path::new("false"), &opts(None, &[])).expect_err("exit 1");
        assert!(
            matches!(&error, TaskError::ListFailed(s) if s.code() == Some(1)),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn list_tasks_reports_output_that_is_not_json() {
        let error = list_tasks(Path::new("true"), &opts(None, &[])).expect_err("no JSON");
        assert!(
            matches!(&error, TaskError::Listing { raw, .. } if raw.is_empty()),
            "{error}"
        );
        assert!(
            error
                .to_string()
                .starts_with("Failed to parse task listing JSON: ")
        );
    }

    #[test]
    fn a_binary_that_does_not_start_is_named() {
        let missing = Path::new("/nonexistent/autumn-task-app");
        for error in [
            list_tasks(missing, &opts(None, &[])).expect_err("no binary"),
            run_task(missing, &opts(Some("cleanup"), &[])).expect_err("no binary"),
        ] {
            assert!(matches!(error, TaskError::Spawn { .. }), "{error}");
            let exit = Exit::from(error);
            assert_eq!(exit.code(), 1);
            assert!(
                exit.message()
                    .is_some_and(|m| m.starts_with("Failed to run /nonexistent/autumn-task-app: ")),
                "{exit}"
            );
        }
    }

    #[test]
    fn run_task_needs_a_name() {
        let error = run_task(Path::new("true"), &opts(None, &[])).expect_err("no name");
        assert!(matches!(error, TaskError::MissingName), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn run_task_passes_the_task_status_through() {
        let args = ["--dry-run".to_owned()];
        run_task(Path::new("true"), &opts(Some("cleanup"), &args)).expect("exit 0");
        let error =
            run_task(Path::new("false"), &opts(Some("cleanup"), &args)).expect_err("exit 1");
        assert!(
            matches!(&error, TaskError::TaskFailed(s) if s.code() == Some(1)),
            "{error}"
        );
    }

    #[test]
    fn other_errors_exit_1_with_their_message() {
        let error = serde_json::from_str::<u8>("x").expect_err("bad JSON");
        let exit = Exit::from(TaskError::EncodeArgs(error));
        assert_eq!(exit.code(), 1);
        assert!(
            exit.message()
                .is_some_and(|m| m.starts_with("Failed to encode task args: "))
        );
        let exit = Exit::from(TaskError::App(AppBinaryError::BuildFailed));
        assert_eq!(exit.message(), Some("\u{2717} Compilation failed"));
    }
}
