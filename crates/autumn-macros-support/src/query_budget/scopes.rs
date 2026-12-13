//! Analyzer: scopes, branches and exits.

use syn::Attribute;

use super::analyzer::Analyzer;
use super::cost::Flow;
use super::env::{Env, ExitFrame, Target};

impl Analyzer {
    // ── Scopes, branches and exits ───────────────────────────────────

    /// Run `f` in a new innermost scope.
    pub(super) fn scoped<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        self.env.push();
        let out = f(self);
        self.env.pop();
        out
    }

    /// Run `f` in an exit frame, then join the bindings of every exit that
    /// landed in it.
    pub(super) fn framed<T>(
        &mut self,
        target: Target,
        label: Option<&syn::Label>,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        let (out, frame) = self.in_frame(target, label, f);
        for env in [frame.env, frame.continues].into_iter().flatten() {
            self.env.join(&env);
        }
        out
    }

    /// Run `f` in an exit frame, and give back the frame.
    pub(super) fn in_frame<T>(
        &mut self,
        target: Target,
        label: Option<&syn::Label>,
        f: impl FnOnce(&mut Self) -> T,
    ) -> (T, ExitFrame) {
        let depth = self.env.depth();
        self.exits.push(ExitFrame {
            target,
            label: label.map(|l| l.name.ident.to_string()),
            depth,
            env: None,
            continues: None,
        });
        let out = f(self);
        let frame = self.exits.pop().unwrap_or(ExitFrame {
            target,
            label: None,
            depth,
            env: None,
            continues: None,
        });
        (out, frame)
    }

    /// Record the bindings at a `break` or `continue` in the frame it
    /// targets: the nearest loop, or the frame with its label.
    pub(super) fn exit_loop(&mut self, label: Option<&syn::Lifetime>, continues: bool) {
        let label = label.map(|l| l.ident.to_string());
        for frame in self.exits.iter_mut().rev() {
            if frame.target == Target::Body {
                break;
            }
            let hit = match &label {
                None => frame.target == Target::Loop,
                Some(name) => frame.label.as_ref() == Some(name),
            };
            if hit {
                frame.record(&self.env, continues);
                return;
            }
        }
    }

    /// Record the bindings at a `return`.
    pub(super) fn exit_body(&mut self) {
        if let Some(frame) = self
            .exits
            .iter_mut()
            .rev()
            .find(|f| f.target == Target::Body)
        {
            frame.record(&self.env, false);
        }
    }

    /// Record the bindings at a `?`, in the nearest `try` block or body.
    /// Is that frame a `try` block?
    pub(super) fn exit_question(&mut self) -> bool {
        let Some(frame) = self
            .exits
            .iter_mut()
            .rev()
            .find(|f| matches!(f.target, Target::Body | Target::Try))
        else {
            return false;
        };
        frame.record(&self.env, false);
        frame.target == Target::Try
    }

    /// Join in the bindings at earlier reads. A later part of an expression
    /// may change a binding that an earlier part already read:
    /// `f(source.take(), { source = None; })`.
    pub(super) fn keep_reads(&mut self, reads: Vec<Env>) {
        for read in reads {
            if read != self.env {
                self.env.join(&read);
            }
        }
    }

    /// Run `f` as code that runs zero or one times.
    pub(super) fn optional<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let entry = self.env.clone();
        let out = f(self);
        self.env.join(&entry);
        out
    }

    /// Run `f` as code that runs zero or more times: a loop body or a
    /// closure body. Repeat until the bindings stop changing, so a binding
    /// made late in one pass reaches the next. Each repeat drops the ledger
    /// lines and errors of the pass before it.
    pub(super) fn repeated<T>(&mut self, mut f: impl FnMut(&mut Self) -> T) -> T {
        loop {
            let entry = self.env.clone();
            let (ledger, errors) = (self.ledger.len(), self.errors.len());
            let out = f(self);
            self.env.join(&entry);
            if self.env == entry {
                return out;
            }
            self.ledger.truncate(ledger);
            self.errors.truncate(errors);
        }
    }

    /// Run `f` unless `attrs` carry a statement annotation. An annotation
    /// replaces the cost, not the bindings or the exits: `f` still runs, what
    /// it counts and the errors it raises are dropped, and each of its paths
    /// costs the declared amount.
    pub(super) fn annotated(
        &mut self,
        attrs: &[Attribute],
        f: impl FnOnce(&mut Self) -> Flow,
    ) -> Flow {
        let Some(annotation) = self.annotation(attrs) else {
            return f(self);
        };
        let (ledger, errors) = (self.ledger.len(), self.errors.len());
        let flow = f(self);
        self.ledger.truncate(ledger);
        self.errors.truncate(errors);
        flow.with_cost(&annotation.cost())
    }
}
