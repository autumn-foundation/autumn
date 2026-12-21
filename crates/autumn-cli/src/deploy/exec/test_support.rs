use std::path::Path;

use super::{CommandOutput, DeployExecError, DeployExecutor, RemoteCommand};
use std::cell::RefCell;
use std::rc::Rc;

/// The fleet-wide `(host, call)` tape shared by every host's executor in one
/// rollout — the structure cross-host ordering assertions read.
pub(crate) type FleetTape = Rc<RefCell<Vec<(String, RecordedCall)>>>;

/// Command labels whose **stdout is parsed** by the caller: the read-only
/// probes, and `drain-old-retry`, which also mutates. Do not use this list as
/// a read-only allowlist.
///
/// An unscripted probe is the single most dangerous silent hole in this
/// fake: `run` returns `Ok` with EMPTY stdout for anything unscripted, and
/// [`super::probe_deploy_state`] reads an empty section as
/// [`super::DeployMode::First`] / `Absent`. A fleet test that forgets to script
/// host N's probe would therefore exercise the first-deploy branch and still
/// pass. [`RecordingExecutor::strict`] turns that into a loud panic.
pub(crate) const PROBE_LABELS: [&str; 9] = [
    "proxy-compat-probe",
    "detect-current",
    "probe-release-dir",
    "probe-rollback-target",
    "resolve-previous",
    "probe-host-status",
    // The maintenance write path parses this to find which file the running unit polls.
    // Unscripted, it reads as an unreadable unit and the fan-out fails closed for the wrong
    // reason.
    "detect-maintenance-flag",
    // #2279: the fleet parses this one to decide if the old slot stopped.
    "drain-old-retry",
    // #3069: the post-cutover bake parses each metrics sample.
    "bake-sample",
];

/// One recorded executor call. Uploads carry no local path: op building is
/// pure, so the local path is an input the assertions never need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RecordedCall {
    /// A `run` call.
    Run {
        /// The op's stable `&'static str` label.
        label: &'static str,
        /// The rendered remote shell line.
        shell: String,
    },
    /// An `upload` call (a `UploadFile` or a staged `WriteFile`).
    Upload {
        /// Remote destination path.
        remote_path: String,
        /// Requested mode, when the op set one.
        mode: Option<u32>,
    },
}

impl RecordedCall {
    /// The label of a `Run` call, or `None` for an upload.
    pub(crate) const fn run_label(&self) -> Option<&'static str> {
        match self {
            Self::Run { label, .. } => Some(*label),
            Self::Upload { .. } => None,
        }
    }
}

/// A recording fake executor: it records every `run`/`upload` call in order
/// and returns scripted outputs, so tests assert the exact remote-command
/// sequence (and env-file mode) without a live host.
#[derive(Default)]
pub(crate) struct RecordingExecutor {
    calls: RefCell<Vec<RecordedCall>>,
    /// Labels whose `run` should return a scripted failure (e.g. to simulate
    /// a readiness-gate timeout).
    fail_labels: Vec<&'static str>,
    /// #1621: labels whose `run` should fail as a TRANSPORT error — ssh itself
    /// could not be launched — rather than as a remote non-zero exit. The
    /// distinction matters to the fleet: [`super::DeployExecError::Spawn`]
    /// carries no op label, so it classifies as a FUNCTIONAL post-boundary
    /// failure (fail closed) where a `CommandFailed` on the same step might be
    /// mere housekeeping.
    transport_fail_labels: Vec<&'static str>,
    /// Labels whose `run` should fail on one SPECIFIC 1-indexed occurrence only
    /// — for a label that runs more than once in a sequence (Option C's phase-4
    /// rebind reuses the SAME labels for its forward attempt and its rollback),
    /// which `fail_labels` (every occurrence) cannot express.
    fail_on_occurrence: Vec<(&'static str, usize)>,
    /// Scripted stdout returned for a given command label.
    stdout_by_label: Vec<(&'static str, String)>,
    /// #3069: scripted stdout for one 1-indexed occurrence of a label. It
    /// wins over `stdout_by_label`, so a poll can see a changing value.
    stdout_on_occurrence: Vec<(&'static str, usize, String)>,
    /// #1621: remote-path fragments whose `upload` should fail. Uploads carry
    /// no label, so failure is keyed on the destination path — the only
    /// identity an upload has. This is what lets a test fail a `WriteFile` op
    /// (the maintenance fan-out's flag write) the way a dying scp would.
    upload_fail_paths: Vec<String>,
    /// #1621: the host this executor targets, recorded onto the shared fleet
    /// tape. Empty for the single-host fakes, which never set a tape.
    host: String,
    /// #1621: a tape shared by every host's executor in one fleet run, so
    /// CROSS-host interleaving ("host B's first mutating op came after host A's
    /// `proxy-flip`") is assertable — something a per-host call list cannot
    /// express.
    tape: Option<FleetTape>,
    /// #1621: panic on an unscripted [`PROBE_LABELS`] entry instead of
    /// silently returning empty stdout.
    strict: bool,
}

impl RecordingExecutor {
    /// A fake that scripts nothing and fails nothing.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// A fake whose `run` fails for `label`.
    pub(crate) fn failing_on(label: &'static str) -> Self {
        Self {
            fail_labels: vec![label],
            ..Self::default()
        }
    }

    /// Chainable sibling of [`Self::failing_on`], so one fake can fail on more
    /// than one label (a fleet script needs per-host failure injection).
    pub(crate) fn failing(mut self, label: &'static str) -> Self {
        self.fail_labels.push(label);
        self
    }

    /// Chainable: fail `label`'s `occurrence`-th call only (1-indexed), leaving
    /// every other call to that label — earlier or later — scripted to succeed.
    pub(crate) fn failing_on_occurrence(mut self, label: &'static str, occurrence: usize) -> Self {
        self.fail_on_occurrence.push((label, occurrence));
        self
    }

    /// Make one host's `label` fail as a TRANSPORT error (the ssh process could
    /// not be launched) instead of a remote non-zero exit (#1621).
    ///
    /// This is the only realistic way to produce a FUNCTIONAL post-boundary
    /// failure against today's op set: every op after `proxy-flip` is either
    /// housekeeping or `commit-markers`, so the "the host is live on the new
    /// release and something that matters broke" case arrives as a dropped
    /// transport rather than a labelled remote failure.
    pub(crate) fn transport_failing(mut self, label: &'static str) -> Self {
        self.transport_fail_labels.push(label);
        self
    }

    /// Script the stdout returned for a given command label (used to drive
    /// [`super::probe_deploy_state`]'s first-vs-redeploy probe).
    pub(crate) fn with_stdout(mut self, label: &'static str, stdout: impl Into<String>) -> Self {
        self.stdout_by_label.push((label, stdout.into()));
        self
    }

    /// Script the stdout of one 1-indexed occurrence of `label` (#3069).
    pub(crate) fn with_stdout_on_occurrence(
        mut self,
        label: &'static str,
        occurrence: usize,
        stdout: impl Into<String>,
    ) -> Self {
        self.stdout_on_occurrence
            .push((label, occurrence, stdout.into()));
        self
    }

    /// Make `upload` fail for any remote path containing `fragment` (#1621).
    ///
    /// The upload is still RECORDED first, mirroring `run`'s scripted
    /// failures, so a test can assert the attempt happened.
    pub(crate) fn failing_upload(mut self, fragment: impl Into<String>) -> Self {
        self.upload_fail_paths.push(fragment.into());
        self
    }

    /// Fail LOUDLY (panic) on an unscripted read-only probe label instead of
    /// returning empty stdout, which every probe parser degrades to
    /// "absent / first deploy" (issue #1621, plan §9.2).
    pub(crate) fn strict(mut self) -> Self {
        self.strict = true;
        self
    }

    /// Record this executor's calls onto a fleet-wide `tape` under `host`, in
    /// addition to its own per-host list.
    pub(crate) fn recording_as(mut self, host: impl Into<String>, tape: FleetTape) -> Self {
        self.host = host.into();
        self.tape = Some(tape);
        self
    }

    /// Every recorded call, in order.
    pub(crate) fn calls(&self) -> Vec<RecordedCall> {
        self.calls.borrow().clone()
    }

    /// Labels of the recorded `Run` calls, in order (upload calls excluded).
    pub(crate) fn run_labels(&self) -> Vec<&'static str> {
        self.calls
            .borrow()
            .iter()
            .filter_map(RecordedCall::run_label)
            .collect()
    }

    /// The shell recorded for the first `Run` with `label`, if any.
    pub(crate) fn shell_for(&self, label: &str) -> Option<String> {
        self.calls.borrow().iter().find_map(|c| match c {
            RecordedCall::Run { label: l, shell } if *l == label => Some(shell.clone()),
            _ => None,
        })
    }

    /// Push one call onto the per-host list and, when set, the fleet tape.
    fn record(&self, call: RecordedCall) {
        if let Some(tape) = &self.tape {
            tape.borrow_mut().push((self.host.clone(), call.clone()));
        }
        self.calls.borrow_mut().push(call);
    }
}

impl DeployExecutor for RecordingExecutor {
    fn run(&self, cmd: &RemoteCommand) -> Result<CommandOutput, DeployExecError> {
        // 1-indexed: how many times `cmd.label` has already run, BEFORE this call
        // is recorded below — so `failing_on_occurrence(label, 1)` means "the
        // first call to this label", not "the second".
        let occurrence = self
            .calls
            .borrow()
            .iter()
            .filter(|c| c.run_label() == Some(cmd.label))
            .count()
            + 1;
        self.record(RecordedCall::Run {
            label: cmd.label,
            shell: cmd.shell.clone(),
        });
        if self.transport_fail_labels.contains(&cmd.label) {
            return Err(DeployExecError::Spawn {
                program: "ssh".to_owned(),
                source: std::io::Error::other("scripted transport failure"),
            });
        }
        if self.fail_labels.contains(&cmd.label)
            || self.fail_on_occurrence.contains(&(cmd.label, occurrence))
        {
            return Err(DeployExecError::CommandFailed {
                label: cmd.label,
                message: "scripted failure".to_owned(),
            });
        }
        let scripted = self
            .stdout_on_occurrence
            .iter()
            .find(|(l, n, _)| *l == cmd.label && *n == occurrence)
            .map(|(_, _, out)| out.clone())
            .or_else(|| {
                self.stdout_by_label
                    .iter()
                    .find(|(l, _)| *l == cmd.label)
                    .map(|(_, out)| out.clone())
            });
        assert!(
            !(self.strict && scripted.is_none() && PROBE_LABELS.contains(&cmd.label)),
            "unscripted probe `{}`{}: this fake would return EMPTY stdout, which every \
                 probe parser degrades to \"absent / first deploy\" — script it with \
                 `.with_stdout(\"{}\", …)` (issue #1621)",
            cmd.label,
            if self.host.is_empty() {
                String::new()
            } else {
                format!(" on host {}", self.host)
            },
            cmd.label,
        );
        Ok(CommandOutput {
            stdout: scripted.unwrap_or_default(),
            stderr: String::new(),
        })
    }

    fn upload(
        &self,
        _local: &Path,
        remote_path: &str,
        mode: Option<u32>,
    ) -> Result<(), DeployExecError> {
        self.record(RecordedCall::Upload {
            remote_path: remote_path.to_owned(),
            mode,
        });
        if self
            .upload_fail_paths
            .iter()
            .any(|fragment| remote_path.contains(fragment.as_str()))
        {
            return Err(DeployExecError::CommandFailed {
                label: "upload",
                message: "scripted upload failure".to_owned(),
            });
        }
        Ok(())
    }
}
