//! Docs gates, ported from the `scripts/check-docs-*.sh` family onto one
//! shared model of the markdown corpus.
//!
//! - [`corpus`]: which files a gate reads, and how they are decoded.
//! - [`markdown`]: live prose, heading anchors and link destinations.
//! - [`links`]: the markdown link gate.
//! - [`aliases`]: every capability page carries the word readers search by.
//! - [`guide_index`]: every guide page listed in the index that owns it.
//! - [`routes`]: every documented `/actuator/…` path is one the framework mounts.
//! - [`paths`]: every path into this checkout the docs name is one git tracks.
//! - [`crate_imports`]: no Rust fence imports a re-exported crate the reader's
//!   app does not depend on.
//! - [`dep_pins`]: every third-party crate the docs pin is on the release line
//!   the framework builds against.
//! - [`default_features`]: where the docs state `autumn-web`'s default
//!   feature set, it is the set `Cargo.toml` turns on.
//! - [`kubectl_logs`]: every `kubectl logs` command in the docs and the CLI's
//!   help reads the whole log of every replica.
//!
//! A ported gate replaces its script only once it gives the same result on
//! the tree, with the script's self-test carried over as `#[test]`s. See
//! `docs/adr/0033-xtask-for-repo-tooling.md`.

pub mod aliases;
pub mod corpus;
pub mod crate_imports;
pub mod default_features;
pub mod dep_pins;
pub mod guide_index;
pub mod kubectl_logs;
pub mod links;
pub mod markdown;
pub mod paths;
mod re;
pub mod routes;

use std::io::Write;
use std::path::Path;

use anyhow::Result;

/// A docs gate implemented here rather than as a script.
#[derive(Debug, Clone, Copy)]
pub struct Gate {
    /// The name `cargo xtask check <name>` and `cargo xtask docs <name>` use,
    /// and the script it replaced was `scripts/check-<name>.sh`.
    pub name: &'static str,
    /// One line on what it checks.
    pub about: &'static str,
    run: fn(&Path, &mut dyn Write) -> Result<bool>,
    /// The pages it reads, for `cargo xtask docs <name> --corpus`.
    corpus: Option<Listing>,
    /// The truth set it checks against, for `cargo xtask docs <name> --list`.
    list: Option<Listing>,
}

/// A gate's answer to `--corpus` or `--list`: one entry per line.
type Listing = fn(&Path) -> Result<Vec<String>>;

impl Gate {
    /// Run the gate over `root`, printing its report. Returns whether it
    /// passed.
    ///
    /// # Errors
    ///
    /// Returns an error when the gate cannot run at all.
    pub fn run(&self, root: &Path, out: &mut dyn Write) -> Result<bool> {
        (self.run)(root, out)
    }

    /// The pages the gate reads, if it can say.
    ///
    /// # Errors
    ///
    /// Returns an error when the gate cannot list its corpus.
    pub fn corpus(&self, root: &Path) -> Option<Result<Vec<String>>> {
        self.corpus.map(|f| f(root))
    }

    /// The truth set the gate checks against, if it has one to show.
    ///
    /// # Errors
    ///
    /// Returns an error when the gate cannot read its truth set.
    pub fn list(&self, root: &Path) -> Option<Result<Vec<String>>> {
        self.list.map(|f| f(root))
    }
}

/// Every ported docs gate.
pub const GATES: &[Gate] = &[
    Gate {
        name: "docs-links",
        about: "Markdown link gate: every relative link and heading anchor in the tracked markdown corpus must resolve.",
        run: |root, mut out| links::run(root, &mut out),
        corpus: None,
        list: None,
    },
    Gate {
        name: "docs-guide-index",
        about: "Guide-index gate: every page in docs/guide/ is listed once in the index that owns it, and README.md links the index.",
        run: |root, mut out| guide_index::run(root, &mut out),
        corpus: None,
        list: None,
    },
    Gate {
        name: "docs-aliases",
        about: "Reader-vocabulary gate: the page that documents a capability carries the word a reader searches for it by.",
        run: |root, mut out| aliases::run(root, &mut out),
        corpus: None,
        list: None,
    },
    Gate {
        name: "docs-routes",
        about: "Actuator-path gate: every `/actuator/…` path the reader-facing docs show is one the framework mounts.",
        run: |root, mut out| routes::run(root, &mut out),
        corpus: Some(routes::sorted_corpus),
        list: Some(routes::surface),
    },
    Gate {
        name: "docs-paths",
        about: "Repository-path gate: every `crates/…`, `examples/…` or `scripts/…` path the reader-facing docs name is tracked.",
        run: |root, mut out| paths::run(root, &mut out),
        corpus: Some(routes::sorted_corpus),
        list: None,
    },
    Gate {
        name: "docs-crate-imports",
        about: "Crate-import gate: no Rust fence in the reader-facing docs imports a crate `autumn_web` re-exports that the reader's app does not depend on.",
        run: |root, mut out| crate_imports::run(root, &mut out),
        corpus: Some(crate_imports::sorted_corpus),
        list: Some(crate_imports::surface),
    },
    Gate {
        name: "docs-dep-pins",
        about: "Dependency-pin gate: every third-party crate the reader-facing docs pin is on the release line `[workspace.dependencies]` uses.",
        run: |root, mut out| dep_pins::run(root, &mut out),
        corpus: Some(crate_imports::sorted_corpus),
        list: Some(dep_pins::surface),
    },
    Gate {
        name: "docs-default-features",
        about: "Default-feature gate: where the reader-facing docs state `autumn-web`'s default feature set, it is the set its Cargo.toml turns on.",
        run: |root, mut out| default_features::run(root, &mut out),
        corpus: Some(crate_imports::sorted_corpus),
        list: Some(default_features::surface),
    },
    Gate {
        name: "docs-kubectl-logs",
        about: "Kubernetes log gate: every `kubectl logs` command in the reader-facing docs and the CLI's help reads the whole log of every replica.",
        run: |root, mut out| kubectl_logs::run(root, &mut out),
        corpus: Some(kubectl_logs::corpus),
        list: None,
    },
];

/// The gate called `name`, accepting it with or without `check-`.
#[must_use]
pub fn gate(name: &str) -> Option<&'static Gate> {
    let name = name.trim_start_matches("check-");
    GATES.iter().find(|g| g.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gates_are_found_by_either_spelling() {
        assert_eq!(gate("docs-links").map(|g| g.name), Some("docs-links"));
        assert_eq!(gate("check-docs-links").map(|g| g.name), Some("docs-links"));
        assert!(gate("docs-nope").is_none());
    }

    /// A ported gate replaces its script; both existing would leave two
    /// definitions of one check to drift apart.
    #[test]
    fn a_ported_gate_has_no_script_left_behind() {
        for g in GATES {
            let script = crate::repo_root().join(format!("scripts/check-{}.sh", g.name));
            assert!(
                !script.exists(),
                "{} is ported to xtask; delete {}",
                g.name,
                script.display()
            );
        }
    }
}
