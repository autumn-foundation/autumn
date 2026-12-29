//! Kubernetes log gate: a `kubectl logs` command the docs or the CLI's help
//! hand a reader must read the whole log of every replica.
//!
//! `autumn slo check`, `canary watch`, `routes usage` and the other log
//! commands judge the log on standard input. They cannot see that part of it
//! is missing, and `kubectl logs` leaves parts out while exiting 0:
//!
//! - `kubectl logs deploy/shop` reads **one** pod. The only sign is `Found 3
//!   pods, using pod/…` on standard error.
//! - `kubectl logs -l app=shop` reads every pod, but only the last **ten**
//!   lines of each, with `--since` too, unless `--tail` is set.
//! - `kubectl logs deploy/shop --all-pods` puts `[pod/…]` before each line, so
//!   a JSON record is no longer JSON. `--prefix=false` does not turn it off.
//!
//! With `-f`, a selector that matches more than five pods is refused unless
//! `--max-log-requests` is set. That one is loud, but it stops a canary watch
//! at the moment it is needed.
//!
//! # Corpus
//!
//! The pages [`super::crate_imports::corpus`] reads, and the tracked Rust
//! sources of `autumn-cli`, whose doc comments are its `--help`.
//!
//! A command is read to the end of its shell line (a trailing `\` continues
//! it), or to the closing backtick when it stands in a code span. A mention
//! with no target (`<(kubectl logs …)`) is not a command to copy.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};
use smop::sh;

use crate::docs::re::pattern;

/// How to fix a defect, printed to stderr on failure.
const FIX_HINT: &str = "
FAIL: a `kubectl logs` command above hands the reader part of the log. The
Autumn command that reads it cannot tell, and answers for the whole app.
Select the pods by label and take every line:
  kubectl logs -l app=shop --tail=-1
and to follow them:
  kubectl logs -f -l app=shop --tail=-1 --max-log-requests=20
";

/// The CLI sources whose doc comments become `--help`.
const CLI_SOURCES: &str = "crates/autumn-cli/src";

pattern! {
    /// `kubectl [global flags] logs`, up to the arguments.
    static COMMAND = r"\bkubectl(?:\s+-{1,2}[\w-]+(?:[= ][\w./:-]+)?)*\s+logs\b";
}
pattern! {
    /// `deploy/shop`: a workload, of which `kubectl logs` picks one pod.
    static WORKLOAD = r"^(?:deploy|deployments?|rs|replicasets?|sts|statefulsets?|ds|daemonsets?|rollouts?|svc|services?|jobs?)(?:\.[a-z0-9.]+)?/";
}

/// What a command leaves out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// A workload target: one pod's log.
    OnePod,
    /// A selector with no `--tail`: ten lines a pod.
    TenLines,
    /// `--all-pods`: lines that are not JSON.
    Prefixed,
    /// `-f` on a selector with no `--max-log-requests`: refused past 5 pods.
    FivePods,
}

impl Fault {
    const fn describe(self) -> &'static str {
        match self {
            Self::OnePod => "reads one pod of the workload; select the pods with `-l`",
            Self::TenLines => "reads the last 10 lines of each pod; add `--tail=-1`",
            Self::Prefixed => "puts `[pod/…]` before each line; select the pods with `-l`",
            Self::FivePods => "is refused past 5 pods; add `--max-log-requests`",
        }
    }
}

/// A command that does not read the whole log.
#[derive(Debug, PartialEq, Eq)]
pub struct Defect {
    pub page: String,
    pub line: usize,
    pub command: String,
    pub fault: Fault,
}

/// The result of one run.
#[derive(Debug, Default)]
pub struct Report {
    pub corpus: usize,
    pub checked: usize,
    pub defects: Vec<Defect>,
}

/// The arguments that follow a `kubectl logs` at the start of `rest`, cut at
/// the end of the command. `in_span` when a backtick opened the command.
fn arguments(rest: &str, in_span: bool) -> Vec<String> {
    let end = if in_span {
        rest.find('`')
    } else {
        rest.char_indices()
            .find(|&(i, c)| c == '\n' && !rest[..i].trim_end().ends_with('\\'))
            .map(|(i, _)| i)
    };
    let command = &rest[..end.unwrap_or(rest.len())];
    let command = command
        .find(['|', ')', ';', '&', '<', '>', '`'])
        .map_or(command, |i| &command[..i]);
    command
        .split_whitespace()
        .filter(|w| !matches!(*w, "\\" | "///"))
        .map(|w| w.trim_matches(['\'', '"']).to_owned())
        .collect()
}

/// True when one of `names` is among `args`, bare or as `name=value`.
fn has_flag(args: &[String], names: &[&str]) -> bool {
    args.iter()
        .any(|a| names.contains(&a.split('=').next().unwrap_or(a)))
}

/// True when `args` select pods by label.
fn selects(args: &[String]) -> bool {
    has_flag(args, &["-l", "--selector"])
}

/// True when `args` name a workload.
fn names_workload(args: &[String]) -> bool {
    args.iter().any(|a| WORKLOAD.is_match(a))
}

/// What a command that selects pods or names a workload leaves out.
fn fault(args: &[String]) -> Option<Fault> {
    if names_workload(args) {
        Some(if has_flag(args, &["--all-pods"]) {
            Fault::Prefixed
        } else {
            Fault::OnePod
        })
    } else if !has_flag(args, &["--tail"]) {
        Some(Fault::TenLines)
    } else if has_flag(args, &["-f", "--follow"]) && !has_flag(args, &["--max-log-requests"]) {
        Some(Fault::FivePods)
    } else {
        None
    }
}

/// Check every `kubectl logs` command of `pages`.
#[must_use]
pub fn check_pages(pages: &[(String, String)]) -> Report {
    let mut report = Report {
        corpus: pages.len(),
        ..Report::default()
    };
    for (page, text) in pages {
        for m in COMMAND.find_iter(text) {
            let args = arguments(&text[m.end()..], text[..m.start()].ends_with('`'));
            if !selects(&args) && !names_workload(&args) {
                continue;
            }
            report.checked += 1;
            if let Some(fault) = fault(&args) {
                report.defects.push(Defect {
                    page: page.clone(),
                    line: text[..m.start()].matches('\n').count() + 1,
                    command: format!("kubectl logs {}", args.join(" ")),
                    fault,
                });
            }
        }
    }
    report
}

/// The pages and CLI sources the gate reads, sorted.
///
/// # Errors
///
/// When git cannot list the tree.
pub fn corpus(root: &Path) -> Result<Vec<String>> {
    let sources = sh::cmd("git")
        .args(["ls-files", "-z", "--", CLI_SOURCES])
        .dir(root)
        .output()
        .with_context(|| format!("listing {CLI_SOURCES}"))?;
    let mut pages = super::crate_imports::corpus(root)?;
    let before = pages.len();
    pages.extend(
        sources
            .split('\0')
            .filter(|f| Path::new(f).extension().is_some_and(|e| e == "rs"))
            .map(str::to_owned),
    );
    if pages.len() == before {
        bail!("{CLI_SOURCES} holds no Rust source");
    }
    pages.sort();
    Ok(pages)
}

/// Run the check over the tree at `root`.
///
/// # Errors
///
/// Returns an error when the corpus cannot be read.
pub fn check(root: &Path) -> Result<Report> {
    let pages = corpus(root)?
        .into_iter()
        .map(|p| {
            let text = crate::docs::corpus::read(&root.join(&p))
                .with_context(|| format!("reading {p}"))?;
            Ok((p, text))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(check_pages(&pages))
}

/// Run the gate and print its report.
///
/// # Errors
///
/// Returns an error when the gate cannot run, or on a failed write.
pub fn run(root: &Path, out: &mut impl Write) -> Result<bool> {
    writeln!(
        out,
        "Checking the `kubectl logs` commands in the docs and the CLI's help..."
    )?;
    let report = check(root)?;
    writeln!(
        out,
        "corpus: {} markdown and CLI source files",
        report.corpus
    )?;
    writeln!(
        out,
        "checked: {} `kubectl logs` commands with a target",
        report.checked
    )?;
    for d in &report.defects {
        writeln!(
            out,
            "{}:{}: `{}` {}",
            d.page,
            d.line,
            d.command,
            d.fault.describe()
        )?;
    }
    writeln!(out, "\ndefects: {}", report.defects.len())?;
    if report.defects.is_empty() {
        writeln!(out, "Kubernetes log gate OK.")?;
        Ok(true)
    } else {
        eprintln!("{FIX_HINT}");
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn faults(text: &str) -> Vec<(usize, Fault)> {
        check_pages(&[("a.md".to_owned(), text.to_owned())])
            .defects
            .into_iter()
            .map(|d| (d.line, d.fault))
            .collect()
    }

    fn checked(text: &str) -> usize {
        check_pages(&[("a.md".to_owned(), text.to_owned())]).checked
    }

    #[test]
    fn a_workload_target_reads_one_pod() {
        for target in [
            "deploy/shop",
            "deployment/shop",
            "deployment.apps/shop",
            "sts/shop",
            "-f deploy/shop --tail=-1",
            "deploy/shop --since=24h",
        ] {
            let text = format!("```bash\nkubectl logs {target} | autumn slo check --log -\n```\n");
            assert_eq!(faults(&text), [(2, Fault::OnePod)], "{target}");
        }
    }

    #[test]
    fn a_selector_without_a_tail_reads_ten_lines() {
        assert_eq!(
            faults("kubectl logs -l app=shop --since=1h | autumn slo check --log -\n"),
            [(1, Fault::TenLines)]
        );
        assert_eq!(
            faults("kubectl logs --selector=app=shop\n"),
            [(1, Fault::TenLines)]
        );
    }

    #[test]
    fn all_pods_prefixes_each_line() {
        assert_eq!(
            faults("kubectl logs deploy/shop --all-pods\n"),
            [(1, Fault::Prefixed)]
        );
        assert_eq!(
            faults("kubectl logs deploy/shop --all-pods --prefix=false\n"),
            [(1, Fault::Prefixed)]
        );
    }

    #[test]
    fn following_a_selector_needs_a_stream_limit() {
        assert_eq!(
            faults("kubectl logs -f -l app=shop --tail=-1 | autumn canary watch\n"),
            [(1, Fault::FivePods)]
        );
        assert_eq!(
            faults("kubectl logs -f -l app=shop --tail=-1 --max-log-requests=20\n"),
            []
        );
    }

    #[test]
    fn the_whole_log_passes_and_is_counted() {
        let text = "kubectl logs -l 'app=shop,track=stable' --tail=-1 | autumn slo check --log -\n";
        assert_eq!(faults(text), []);
        assert_eq!(checked(text), 1);
    }

    #[test]
    fn a_mention_with_no_target_is_not_a_command() {
        let text = "`<(kubectl logs …)`, `kubectl logs`, and kubectl logs across pods\n\
                    `kubectl logs shop-7d9f` reads the pod you name\n";
        assert_eq!(checked(text), 0);
    }

    #[test]
    fn a_continued_line_is_one_command() {
        assert_eq!(
            faults("kubectl logs -l app=shop \\\n    --tail=-1 | autumn slo check --log -\n"),
            []
        );
        // The next line is another command, so its `--tail` does not count.
        assert_eq!(
            faults("kubectl logs -l app=shop\necho --tail=-1\n"),
            [(1, Fault::TenLines)]
        );
    }

    #[test]
    fn a_code_span_may_wrap() {
        assert_eq!(
            faults("Run `kubectl logs -l app=shop\n--tail=-1` first.\n"),
            []
        );
        assert_eq!(
            faults("x\nRun `kubectl logs\ndeploy/shop | autumn` first.\n"),
            [(2, Fault::OnePod)]
        );
    }

    #[test]
    fn a_process_substitution_and_a_help_comment_are_read() {
        assert_eq!(
            faults(
                "    ///   kubectl logs -f -l app=shop \\\n    ///       --tail=-1 --max-log-requests=20 | \\\n    ///       autumn canary watch --baseline <(kubectl logs deploy/shop)\n"
            ),
            [(3, Fault::OnePod)]
        );
    }

    #[test]
    fn global_flags_before_the_verb_are_skipped() {
        assert_eq!(
            faults("kubectl -n prod logs deploy/shop\nkubectl --context=prod logs deploy/shop\n"),
            [(1, Fault::OnePod), (2, Fault::OnePod)]
        );
    }

    #[test]
    fn this_tree_passes() {
        assert!(run(crate::repo_root(), &mut Vec::new()).unwrap());
    }

    #[test]
    fn this_tree_has_commands_in_the_guide_and_in_the_help() {
        let report = check(crate::repo_root()).unwrap();
        assert!(report.checked >= 12, "{report:?}");
        let corpus = corpus(crate::repo_root()).unwrap();
        for page in ["docs/guide/slo.md", "crates/autumn-cli/src/cli/ops_args.rs"] {
            assert!(corpus.iter().any(|p| p == page), "{page}");
        }
    }
}
