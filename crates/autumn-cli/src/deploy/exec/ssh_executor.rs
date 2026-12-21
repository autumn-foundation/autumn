//! The real ssh/scp executor.

use std::path::Path;
use std::process::Command;

use super::error::DeployExecError;
use super::ops::{CommandOutput, RemoteCommand};
use super::ssh::{DeployExecutor, SshTarget, scp_argv, shell_quote, ssh_argv};

/// Real executor: shells out to the system `ssh`/`scp` binaries. No ssh crate is
/// used — the argv is built by the pure [`ssh_argv`]/[`scp_argv`] functions.
#[derive(Debug, Clone)]
pub struct SshExecutor {
    target: SshTarget,
}

/// Maximum length of a remote upload path.
pub(super) const REMOTE_PATH_MAX_LEN: usize = 4096;

/// Refuse an upload path that a remote shell can read as code.
///
/// Old `scp` (OpenSSH before 9.0, or `scp -O`) gives the remote path to the
/// remote shell without quotes. Parts of the path come from the project, for
/// example a manifest name or a media path.
///
/// # Errors
///
/// Returns [`DeployExecError::UploadFailed`] when the path is not absolute or
/// has a character outside ASCII letters, digits, `/`, `_`, `.`, `-`, `+`, `@`
/// or `:`.
pub fn check_remote_path(remote_path: &str) -> Result<(), DeployExecError> {
    if super::super::is_safe_word(
        remote_path,
        REMOTE_PATH_MAX_LEN,
        |c| c == '/',
        super::super::is_dir_char,
    ) {
        return Ok(());
    }
    Err(DeployExecError::UploadFailed {
        remote_path: remote_path.to_owned(),
        message: "the path is not safe for scp: use an absolute path of ASCII letters, \
                  digits, `/`, `_`, `.`, `-`, `+`, `@` or `:`"
            .to_owned(),
    })
}

impl SshExecutor {
    /// Build an executor for the given SSH target.
    #[must_use]
    pub const fn new(target: SshTarget) -> Self {
        Self { target }
    }
}

impl DeployExecutor for SshExecutor {
    fn run(&self, cmd: &RemoteCommand) -> Result<CommandOutput, DeployExecError> {
        let argv = ssh_argv(&self.target, &cmd.shell);
        let output =
            Command::new("ssh")
                .args(&argv)
                .output()
                .map_err(|source| DeployExecError::Spawn {
                    program: "ssh".to_owned(),
                    source,
                })?;
        if output.status.success() {
            Ok(CommandOutput {
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        } else {
            // Never echo the command's shell line (it may name secret paths) or
            // stdout (may echo file contents); surface only the exit status and
            // the transport's own stderr.
            Err(DeployExecError::CommandFailed {
                label: cmd.label,
                message: format!(
                    "exit status {}: {}",
                    output
                        .status
                        .code()
                        .map_or_else(|| "signal".to_owned(), |c| c.to_string()),
                    String::from_utf8_lossy(&output.stderr).trim()
                ),
            })
        }
    }

    fn upload(
        &self,
        local: &Path,
        remote_path: &str,
        mode: Option<u32>,
    ) -> Result<(), DeployExecError> {
        check_remote_path(remote_path)?;
        let argv = scp_argv(&self.target, local, remote_path);
        let output =
            Command::new("scp")
                .args(&argv)
                .output()
                .map_err(|source| DeployExecError::Spawn {
                    program: "scp".to_owned(),
                    source,
                })?;
        if !output.status.success() {
            return Err(DeployExecError::UploadFailed {
                remote_path: remote_path.to_owned(),
                message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            });
        }
        // scp preserves no mode guarantees across platforms, so apply the
        // requested bits with an explicit remote chmod.
        if let Some(mode) = mode {
            let chmod = RemoteCommand::new(
                "chmod",
                format!("chmod {mode:o} {}", shell_quote(remote_path)),
            );
            self.run(&chmod)?;
        }
        Ok(())
    }
}
