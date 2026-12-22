//! The executor trait, the ssh target and the ssh/scp argv builders.

use super::super::ResolvedDeployConfig;
use super::super::ssh_ident::{SshHost, SshIdentError, SshUser};
use std::path::Path;

use super::error::DeployExecError;
use super::ops::{CommandOutput, RemoteCommand};

/// Executes remote operations for a deploy. Injectable so tests can substitute a
/// recording fake and assert the exact ordered command sequence without a host.
pub trait DeployExecutor {
    /// Run a remote command, returning its captured output on success.
    ///
    /// # Errors
    ///
    /// Returns [`DeployExecError::Spawn`] if the transport cannot be launched and
    /// [`DeployExecError::CommandFailed`] on a non-zero remote exit status.
    fn run(&self, cmd: &RemoteCommand) -> Result<CommandOutput, DeployExecError>;

    /// Upload a local file to `remote_path` and `chmod` it to `mode` (when set).
    ///
    /// # Errors
    ///
    /// Returns [`DeployExecError::UploadFailed`] on transport failure and
    /// [`DeployExecError::CommandFailed`] if the follow-up `chmod` fails.
    fn upload(
        &self,
        local: &Path,
        remote_path: &str,
        mode: Option<u32>,
    ) -> Result<(), DeployExecError>;
}

/// The SSH target derived from a resolved `[deploy]` config.
///
/// The user and host are validated types, so `ssh` and `scp` cannot read them
/// as options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    /// SSH host.
    pub host: SshHost,
    /// SSH user.
    pub user: SshUser,
    /// SSH port.
    pub port: u16,
}

impl SshTarget {
    /// Build an SSH target from raw config values.
    ///
    /// # Errors
    ///
    /// Returns [`SshIdentError`] when the user or host is not valid.
    pub fn new(host: &str, user: &str, port: u16) -> Result<Self, SshIdentError> {
        Ok(Self {
            host: SshHost::parse(host)?,
            user: SshUser::parse(user)?,
            port,
        })
    }

    /// Build an SSH target from a resolved config. Returns `Ok(None)` when no
    /// host is configured (preflight rejects that case before we get here).
    ///
    /// # Errors
    ///
    /// Returns [`SshIdentError`] when the user or host is not valid.
    pub fn from_resolved(cfg: &ResolvedDeployConfig) -> Result<Option<Self>, SshIdentError> {
        cfg.host
            .as_deref()
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(|host| Self::new(host, &cfg.user, cfg.ssh_port))
            .transpose()
    }
}

/// Non-interactive `ssh`/`scp` options shared by both argv builders. `BatchMode`
/// prevents any password prompt from hanging a deploy, and
/// `StrictHostKeyChecking=accept-new` pins a first-seen host key without
/// blocking on an interactive yes/no.
///
/// **The three liveness options are load-bearing for fleets (issue #1621, R2).**
/// [`SshExecutor::run`] shells out with `Command::output()`, which has no timeout,
/// and the deploy preflight is a bare TCP connect — it proves a host accepts a
/// connection, not that its SSH daemon will ever answer. A host that accepts TCP
/// and then hangs (a wedged sshd, a black-holing firewall, a box mid-freeze) would
/// therefore block the deploy **forever**. For one server that is a stuck deploy
/// someone Ctrl-Cs. For a fleet it is a rollout frozen mid-flight with *k* hosts
/// already on the new release and the rest on the old one — the mixed fleet the
/// whole rollout design exists to prevent, entered by way of a hang rather than a
/// failure, and with no error for the driver to compensate. `ConnectTimeout` bounds
/// the handshake; `ServerAliveInterval`/`ServerAliveCountMax` bound a session that
/// goes silent AFTER connecting (60s of silence ends it), which is the shape a long
/// `migrate` or binary upload actually fails in. Turning an infinite hang into a
/// finite error is what lets the fleet driver halt and compensate.
///
/// `scp` forwards `-o` to its own ssh transport, so uploads — the longest single
/// operation in a deploy — get the same bounds.
///
/// [`SshExecutor::run`]: super::ssh_executor::SshExecutor::run
pub(super) const SSH_BATCH_OPTS: [&str; 10] = [
    "-o",
    "BatchMode=yes",
    "-o",
    "StrictHostKeyChecking=accept-new",
    "-o",
    "ConnectTimeout=10",
    "-o",
    "ServerAliveInterval=15",
    "-o",
    "ServerAliveCountMax=4",
];

/// Build the argv passed to the system `ssh` binary to run `remote_shell` on the
/// target. Pure — exposed so tests assert the exact vector without executing.
///
/// `--` ends the options. Then `ssh` cannot read the destination or the remote
/// command as an option. This is a second barrier after the [`SshUser`] and
/// [`SshHost`] checks.
#[must_use]
pub fn ssh_argv(target: &SshTarget, remote_shell: &str) -> Vec<String> {
    let mut argv = vec!["-p".to_owned(), target.port.to_string()];
    argv.extend(SSH_BATCH_OPTS.iter().map(|s| (*s).to_owned()));
    argv.push("--".to_owned());
    argv.push(format!("{}@{}", target.user, target.host));
    argv.push(remote_shell.to_owned());
    argv
}

/// Build the argv passed to the system `scp` binary to copy `local` to
/// `remote_path` on the target. Pure — exposed so tests assert the exact vector.
/// Note `scp` spells the port `-P` (uppercase), unlike `ssh`'s `-p`.
///
/// `--` ends the options, as in [`ssh_argv`]. An IPv6 host goes in brackets.
#[must_use]
pub fn scp_argv(target: &SshTarget, local: &Path, remote_path: &str) -> Vec<String> {
    let mut argv = vec!["-P".to_owned(), target.port.to_string()];
    argv.extend(SSH_BATCH_OPTS.iter().map(|s| (*s).to_owned()));
    argv.push("--".to_owned());
    argv.push(local.display().to_string());
    argv.push(format!(
        "{}@{}:{}",
        target.user,
        target.host.scp_form(),
        remote_path
    ));
    argv
}

/// Single-quote a path for safe interpolation into a remote shell line.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
