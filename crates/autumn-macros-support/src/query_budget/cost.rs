//! The cost lattice and control flow exits.

use proc_macro2::Span;

// ── Cost lattice ─────────────────────────────────────────────────────

/// An upper bound on the queries a construct can issue.
#[derive(Clone)]
pub(super) enum Cost {
    /// Provably at most this many queries.
    Exact(u32),
    /// Not provable: the count depends on runtime data, or on code the
    /// analysis cannot read.
    Unbounded(Box<Unprovable>),
}

/// Why a construct could not be bounded, where, and what resolves it.
#[derive(Clone)]
pub(super) struct Unprovable {
    pub(super) span: Span,
    /// What the analysis found, phrased to complete "cannot be proven: …".
    pub(super) message: String,
    /// The fix, phrased as its own sentence.
    pub(super) hint: String,
}

impl Cost {
    pub(super) const ZERO: Self = Self::Exact(0);

    pub(super) fn unbounded(
        span: Span,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self::Unbounded(Box::new(Unprovable {
            span,
            message: message.into(),
            hint: hint.into(),
        }))
    }

    pub(super) const fn is_zero(&self) -> bool {
        matches!(self, Self::Exact(0))
    }

    /// Sequential composition: two statements in a row issue both.
    pub(super) fn then(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unbounded(u), _) | (Self::Exact(_), Self::Unbounded(u)) => Self::Unbounded(u),
            (Self::Exact(a), Self::Exact(b)) => Self::Exact(a.saturating_add(b)),
        }
    }

    /// Branch composition: only one arm runs, so the bound is the worst arm.
    pub(super) fn or_worst(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unbounded(u), _) | (Self::Exact(_), Self::Unbounded(u)) => Self::Unbounded(u),
            (Self::Exact(a), Self::Exact(b)) => Self::Exact(a.max(b)),
        }
    }

    /// Repetition by a compile-time-known factor.
    pub(super) fn repeated(self, times: u32) -> Self {
        match self {
            Self::Unbounded(u) => Self::Unbounded(u),
            Self::Exact(n) => Self::Exact(n.saturating_mul(times)),
        }
    }
}

/// The worse of two optional costs. `None` is "no path".
pub(super) fn worst(a: Option<Cost>, b: Option<Cost>) -> Option<Cost> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.or_worst(b)),
        (a, None) => a,
        (None, b) => b,
    }
}

/// The cost of a construct, split by where each path goes next (#2316).
///
/// `None` means that no path goes there. A block folds its statements with
/// [`Flow::then`]: an exit costs the statements before it plus its own cost,
/// and only the paths that fall through pay for the next statement. So
/// `if cached { return repo.a().await; } repo.b().await` costs 1, not 2.
///
/// A `?` that leaves the function needs no rule. Its exit costs no more than
/// the path that falls through, so the fall-through path always covers it. A
/// `?` in a `try` block lands after the block, so it is an exit.
pub(super) struct Flow {
    /// Paths that reach the next statement.
    pub(super) fall: Option<Cost>,
    /// Paths that leave by `break` or `continue`, by target.
    pub(super) exits: Vec<(Exit, Cost)>,
    /// Paths that leave by `return`.
    pub(super) ret: Option<Cost>,
}

/// The exit label of a failed `?` in a `try` block. No real label can
/// have it: `try` is a keyword.
pub(super) const TRY_EXIT: &str = "try";

/// Where a `break` or `continue` goes.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Exit {
    /// The target label. `None`: the nearest loop.
    pub(super) label: Option<String>,
    /// `break` ends the target. `continue` starts its next pass.
    pub(super) breaks: bool,
}

impl Flow {
    pub(super) const ZERO: Self = Self::cost(Cost::ZERO);
    pub(super) const NEVER: Self = Self {
        fall: None,
        exits: Vec::new(),
        ret: None,
    };
    pub(super) const RETURN: Self = Self {
        fall: None,
        exits: Vec::new(),
        ret: Some(Cost::ZERO),
    };

    pub(super) const fn cost(cost: Cost) -> Self {
        Self {
            fall: Some(cost),
            exits: Vec::new(),
            ret: None,
        }
    }

    /// A `break` or `continue` to the nearest loop or to `label`.
    pub(super) fn exit_to(label: Option<&syn::Lifetime>, breaks: bool) -> Self {
        let exit = Exit {
            label: label.map(|l| l.ident.to_string()),
            breaks,
        };
        Self {
            exits: vec![(exit, Cost::ZERO)],
            ..Self::NEVER
        }
    }

    /// A failed `?` to the nearest `try` block.
    pub(super) fn exit_to_try() -> Self {
        let exit = Exit {
            label: Some(TRY_EXIT.to_string()),
            breaks: true,
        };
        Self {
            exits: vec![(exit, Cost::ZERO)],
            ..Self::NEVER
        }
    }

    const fn has_path(&self) -> bool {
        self.fall.is_some() || self.ret.is_some() || !self.exits.is_empty()
    }

    /// `self`, then `next` on the paths that fall through.
    pub(super) fn then(self, next: Self) -> Self {
        let Some(fall) = self.fall else {
            return self;
        };
        // A `next` with no path at all (`match never {}`) ends the run here.
        // The cost so far was still paid.
        if !next.has_path() {
            return Self {
                fall: None,
                ret: worst(self.ret, Some(fall)),
                ..self
            };
        }
        let after = |cost: Option<Cost>| cost.map(|c| fall.clone().then(c));
        let exits = next
            .exits
            .into_iter()
            .map(|(exit, cost)| (exit, fall.clone().then(cost)))
            .collect();
        Self {
            exits: merge_exits(self.exits, exits),
            ret: worst(self.ret, after(next.ret)),
            fall: after(next.fall),
        }
    }

    /// Only one of `self` and `other` runs.
    pub(super) fn or_worst(self, other: Self) -> Self {
        Self {
            fall: worst(self.fall, other.fall),
            exits: merge_exits(self.exits, other.exits),
            ret: worst(self.ret, other.ret),
        }
    }

    /// The same paths, each costing `cost`.
    pub(super) fn with_cost(self, cost: &Cost) -> Self {
        let set = |path: Option<Cost>| path.map(|_| cost.clone());
        Self {
            fall: set(self.fall),
            exits: self
                .exits
                .into_iter()
                .map(|(exit, _)| (exit, cost.clone()))
                .collect(),
            ret: set(self.ret),
        }
    }

    /// Remove and return the exits that land on a `try` block.
    pub(super) fn take_try_exits(&mut self) -> Vec<(Exit, Cost)> {
        let (taken, kept) = std::mem::take(&mut self.exits)
            .into_iter()
            .partition(|(exit, _)| exit.label.as_deref() == Some(TRY_EXIT));
        self.exits = kept;
        taken
    }

    /// Remove and return the exits that land on a target: a loop takes its
    /// unlabeled exits and its own label; a labeled block takes its label.
    pub(super) fn take_exits(
        &mut self,
        label: Option<&syn::Label>,
        unlabeled: bool,
    ) -> Vec<(Exit, Cost)> {
        let own = label.map(|l| l.name.ident.to_string());
        let (taken, kept) = std::mem::take(&mut self.exits)
            .into_iter()
            .partition(|(exit, _)| {
                exit.label
                    .as_ref()
                    .map_or(unlabeled, |name| own.as_ref() == Some(name))
            });
        self.exits = kept;
        taken
    }

    /// `cost` on every path that leaves early. The path that falls through
    /// does not change.
    pub(super) fn charge_exits(self, cost: &Cost) -> Self {
        Self {
            ret: self.ret.map(|c| c.then(cost.clone())),
            exits: self
                .exits
                .into_iter()
                .map(|(exit, c)| (exit, c.then(cost.clone())))
                .collect(),
            ..self
        }
    }

    /// The same exits, with `cost` on the path that falls through, if any.
    pub(super) fn with_fall(self, cost: Cost) -> Self {
        Self {
            fall: self.fall.map(|_| cost),
            ..self
        }
    }

    /// The worst path, wherever it goes.
    pub(super) fn total(self) -> Cost {
        let exits = worst_of(self.exits);
        worst(worst(self.fall, self.ret), exits).unwrap_or(Cost::ZERO)
    }
}

/// The worst cost of a list of exits.
pub(super) fn worst_of(exits: Vec<(Exit, Cost)>) -> Option<Cost> {
    exits
        .into_iter()
        .fold(None, |acc, (_, cost)| worst(acc, Some(cost)))
}

/// Join two lists of exits, taking the worse cost per target.
pub(super) fn merge_exits(
    mut into: Vec<(Exit, Cost)>,
    from: Vec<(Exit, Cost)>,
) -> Vec<(Exit, Cost)> {
    for (exit, cost) in from {
        match into.iter_mut().find(|(e, _)| *e == exit) {
            Some(slot) => slot.1 = slot.1.clone().or_worst(cost),
            None => into.push((exit, cost)),
        }
    }
    into
}
