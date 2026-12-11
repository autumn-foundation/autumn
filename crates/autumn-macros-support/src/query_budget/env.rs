//! The binding environment and loop frames.

use proc_macro2::Span;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use super::cost::{Cost, worst};
use super::shape::Shape;

// ── Binding environment ──────────────────────────────────────────────

/// What a name holds. The order is the join: after a branch, a name holds the
/// greatest kind it holds on any path. `LazyDb` is above `Handle` because all
/// paths share one type, so one `LazyDb` path makes the name a `LazyDb`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    /// No database handle.
    Plain,
    /// A standard container that holds handles: `[repo]`, `Some(repo)`,
    /// `Vec<PgPostRepository>`. A known container method on it is not a
    /// query. Its parts are handles (see `Analyzer::expr_is_carrier`).
    Carrier,
    /// A user value that holds a handle: `Ctx { repo }`. Every method on it
    /// is reported. A part is what its literal recorded, or else `Nested`.
    Holder,
    /// A database handle.
    Handle,
    /// A `LazyDb`: a handle whose `checkout` is not a query.
    LazyDb,
    /// A value that holds handles at an unknown depth: a container of
    /// containers (`Vec<Vec<Repo>>`) or of user values (`[ctx]`). Every
    /// method on it is reported, and its parts are `Nested` too. It is the
    /// top of the order, so a join with anything stays this careful.
    Nested,
}

impl Kind {
    /// What one part of a value of this kind holds.
    pub(super) const fn element(self) -> Self {
        match self {
            Self::Plain => Self::Plain,
            Self::Carrier | Self::Handle => Self::Handle,
            Self::LazyDb => Self::LazyDb,
            // A part of a user value may itself be a container.
            Self::Holder | Self::Nested => Self::Nested,
        }
    }

    pub(super) const fn is_handle(self) -> bool {
        matches!(self, Self::Handle | Self::LazyDb)
    }
}

/// What a name holds, and, for a struct or tuple literal, what each part
/// holds.
// Each flag is a separate fact about the value, and each joins its own way.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Binding {
    pub(super) kind: Kind,
    /// Each part's name and kind, when the value was a struct or tuple
    /// literal. `None`: every part of a carrier is a handle.
    pub(super) parts: Option<Vec<(String, Kind)>>,
    /// The container shape, for a carrier, when it is known.
    pub(super) shape: Option<Shape>,
    /// The names a `&mut` binding may point to, sorted: `slot` in `let slot
    /// = &mut repos;` points to `repos`. After a branch it may point to more
    /// than one.
    pub(super) referents: Vec<String>,
    /// The plain result of a known container method on handles. No std
    /// method of this kind gives a future, so `.await` on it is reported.
    pub(super) container_result: bool,
    /// Each referent is borrowed whole (`&mut slot`, not `&mut slot.0`),
    /// so a write through the binding replaces it.
    pub(super) whole: bool,
    /// A known future: `.await` on it runs what it names. A name bound to
    /// anything else that holds a handle (`PgPostRepository::new(&mut db)`,
    /// an `async fn new`) is reported when it is awaited.
    pub(super) future: bool,
    /// What `.await` on an `async` block gives: `let pending = async {
    /// &repo };`.
    pub(super) output: Option<Kind>,
    /// A builder chain on a handle, not awaited yet: `let pending =
    /// repo.scoped();`. A finder may share the builder's name, so
    /// `pending.await` counts one query.
    pub(super) pending_query: bool,
    /// The shape of a part, when known: a part of an `Option<Db>` is a `Db`.
    pub(super) inner: Option<Shape>,
    /// What the declared type gives: `let mut repo: PgPostRepository = …;`.
    /// An assignment to the name keeps it.
    pub(super) declared: Option<Box<Self>>,
}

impl Binding {
    pub(super) const fn of(kind: Kind) -> Self {
        Self {
            kind,
            parts: None,
            shape: None,
            referents: Vec::new(),
            container_result: false,
            whole: false,
            future: false,
            output: None,
            pending_query: false,
            inner: None,
            declared: None,
        }
    }

    /// The binding that holds what `self` or `other` holds.
    fn join(&self, other: &Self) -> Self {
        let parts = match (&self.parts, &other.parts) {
            (Some(mine), Some(theirs))
                if mine.len() == theirs.len()
                    && mine.iter().zip(theirs).all(|(m, t)| m.0 == t.0) =>
            {
                Some(
                    mine.iter()
                        .zip(theirs)
                        .map(|(m, t)| (m.0.clone(), m.1.max(t.1)))
                        .collect(),
                )
            }
            (None, Some(theirs)) if self.kind == Kind::Plain => Some(theirs.clone()),
            (Some(mine), None) if other.kind == Kind::Plain => Some(mine.clone()),
            _ => None,
        };
        let shape = match (self.shape, other.shape) {
            (a, b) if a == b => a,
            // The shape with fewer known methods: both sides have it.
            (Some(Shape::Opt | Shape::OptRef), Some(Shape::Opt | Shape::OptRef)) => {
                Some(Shape::Opt)
            }
            (Some(Shape::Iter | Shape::IterRef), Some(Shape::Iter | Shape::IterRef)) => {
                Some(Shape::Iter)
            }
            (None, b) if self.kind == Kind::Plain => b,
            (a, None) if other.kind == Kind::Plain => a,
            _ => None,
        };
        Self {
            kind: self.kind.max(other.kind),
            parts,
            shape,
            referents: {
                let mut all = self.referents.clone();
                all.extend(other.referents.iter().cloned());
                all.sort();
                all.dedup();
                all
            },
            container_result: self.container_result || other.container_result,
            whole: self.whole && other.whole,
            future: self.future && other.future,
            output: self.output.max(other.output),
            pending_query: self.pending_query || other.pending_query,
            inner: if self.inner == other.inner {
                self.inner
            } else {
                None
            },
            declared: self.declared.clone().or_else(|| other.declared.clone()),
        }
    }
}

/// Lexical scopes, innermost last. Each scope maps a name to its [`Binding`].
#[derive(Clone)]
pub(super) struct Env {
    pub(super) scopes: Vec<HashMap<String, Binding>>,
    /// The bindings of the scopes that closed during each statement being
    /// read, outermost first. A value is often read after its scope closes:
    /// `let alias = { let moved = repo; moved };` reads `moved` after the
    /// block. A lookup joins these bindings in. A shadowed name may then
    /// hold more than it does, never less. Every copy shares them, so a
    /// branch that restores a copy keeps them.
    pub(super) closed: Rc<RefCell<Vec<HashMap<String, Binding>>>>,
}

impl PartialEq for Env {
    fn eq(&self, other: &Self) -> bool {
        self.scopes == other.scopes
    }
}

impl Eq for Env {}

impl Env {
    pub(super) fn new() -> Self {
        Self {
            scopes: vec![HashMap::new()],
            closed: Rc::default(),
        }
    }

    pub(super) fn push(&mut self) {
        self.scopes.push(HashMap::new());
    }

    /// Close the innermost scope, and keep its bindings for the statement.
    pub(super) fn pop(&mut self) {
        let Some(scope) = self.scopes.pop() else {
            return;
        };
        if let Some(record) = self.closed.borrow_mut().last_mut() {
            for (name, binding) in scope {
                let joined = record
                    .get(&name)
                    .map_or_else(|| binding.clone(), |b| b.join(&binding));
                record.insert(name, joined);
            }
        }
    }

    /// Start or end a statement's record of closed scopes.
    pub(super) fn open_statement(&self) {
        self.closed.borrow_mut().push(HashMap::new());
    }

    pub(super) fn close_statement(&self) {
        self.closed.borrow_mut().pop();
    }

    pub(super) const fn depth(&self) -> usize {
        self.scopes.len()
    }

    /// The binding of `name`, looking from scope `top` outwards, joined
    /// with its bindings in the closed scopes.
    fn binding_from(&self, top: usize, name: &str) -> Binding {
        self.closed
            .borrow()
            .iter()
            .filter_map(|record| record.get(name))
            .fold(self.open_binding_from(top, name), |b, c| b.join(c))
    }

    /// [`Self::binding_from`] in the open scopes only.
    fn open_binding_from(&self, top: usize, name: &str) -> Binding {
        self.scopes[..=top]
            .iter()
            .rev()
            .find_map(|scope| scope.get(name).cloned())
            .unwrap_or(Binding::of(Kind::Plain))
    }

    /// The binding of `name` here.
    pub(super) fn binding(&self, name: &str) -> Binding {
        self.binding_from(self.scopes.len() - 1, name)
    }

    /// What `name` holds here.
    pub(super) fn get(&self, name: &str) -> Kind {
        self.binding(name).kind
    }

    /// What part `member` of `name` holds, when the parts are known.
    pub(super) fn part(&self, name: &str, member: &str) -> Option<Kind> {
        let binding = self.binding(name);
        if binding.kind.is_handle() {
            return None;
        }
        binding
            .parts?
            .into_iter()
            .find(|(m, _)| m == member)
            .map(|(_, k)| k)
    }

    /// Bind `name` in the innermost scope. This shadows an outer binding.
    pub(super) fn declare(&mut self, name: String, binding: Binding) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, binding);
        }
    }

    /// The index of the scope that declared `name`. An undeclared name
    /// belongs to the root scope, so a write outlives every inner scope.
    fn home(&self, name: &str) -> usize {
        self.scopes
            .iter()
            .rposition(|scope| scope.contains_key(name))
            .unwrap_or(0)
    }

    /// Record the container shape of `name`, as a type annotation gives it.
    pub(super) fn set_shape(&mut self, name: &str, shape: Option<Shape>) {
        let at = self.home(name);
        if let Some(binding) = self.scopes[at].get_mut(name) {
            binding.shape = shape;
        }
    }

    /// Store into the scope that declared `name`.
    pub(super) fn assign(&mut self, name: String, binding: Binding) {
        let at = self.home(&name);
        self.scopes[at].insert(name, binding);
    }

    /// Store `kind` into part `member` of `name`. An unknown part makes every
    /// part of the value a handle.
    pub(super) fn assign_part(&mut self, name: &str, member: &str, kind: Kind) {
        let mut binding = self.binding(name);
        let known = binding
            .parts
            .as_mut()
            .and_then(|parts| parts.iter_mut().find(|(m, _)| m == member));
        match known {
            Some(part) => part.1 = kind,
            None if kind != Kind::Plain => binding.parts = None,
            None => {}
        }
        // With every part known, the value holds what its parts hold.
        if let Some(parts) = &binding.parts
            && matches!(binding.kind, Kind::Plain | Kind::Carrier | Kind::Holder)
            && parts.iter().all(|(_, k)| *k == Kind::Plain)
        {
            binding.kind = Kind::Plain;
            self.assign(name.to_string(), binding);
            return;
        }
        if kind != Kind::Plain {
            // A tuple stays a standard container; anything else may be a
            // user value.
            let held = if binding.kind == Kind::Carrier {
                Kind::Carrier
            } else {
                Kind::Holder
            };
            binding.kind = binding.kind.max(held);
        }
        self.assign(name.to_string(), binding);
    }

    /// Join `other` into `self`: each name holds what it holds in either.
    /// Scopes deeper than the shallower of the two are ignored.
    pub(super) fn join(&mut self, other: &Self) {
        for depth in 0..self.scopes.len().min(other.scopes.len()) {
            let names: Vec<String> = self.scopes[depth]
                .keys()
                .chain(other.scopes[depth].keys())
                .cloned()
                .collect();
            for name in names {
                let joined = self
                    .open_binding_from(depth, &name)
                    .join(&other.open_binding_from(depth, &name));
                self.scopes[depth].insert(name, joined);
            }
        }
    }

    /// Does `name` hold a handle or a carrier here?
    pub(super) fn is_tracked(&self, name: &str) -> bool {
        self.get(name) != Kind::Plain
    }
}

/// What kind of exit lands in an [`ExitFrame`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    /// A function, closure or async body. `return` and `?` land here, and
    /// `break` does not cross it.
    Body,
    /// A loop. An unlabeled `break` or `continue`, or one with its label,
    /// lands here.
    Loop,
    /// A labeled block. A `break` with its label lands here.
    Block,
    /// A `try` block. A `?` lands here, and `return` crosses it.
    Try,
}

/// The cost of one loop pass, split by where it goes next. `None`: no path.
pub(super) struct Pass {
    /// Paths that start the next pass.
    pub(super) again: Option<Cost>,
    /// Paths that leave the loop.
    pub(super) leave: Option<Cost>,
}

/// The cost of the paths that end a loop and reach the next statement: every
/// pass goes on until the loop ends, or a pass `break`s out of it. A
/// `return` or an exit to an outer label does not reach the next statement.
pub(super) fn loop_fall(
    again: Option<Cost>,
    brk: Option<Cost>,
    exhausts: bool,
    bound: Option<u32>,
    total: &Cost,
) -> Cost {
    if matches!(total, Cost::Unbounded(_)) {
        return total.clone();
    }
    let again = again.unwrap_or(Cost::ZERO);
    // With no bound, `again` is zero here: else `total` is unbounded.
    let times = bound.unwrap_or(1);
    let ended = exhausts.then(|| again.clone().repeated(times));
    let broke = brk.map(|b| again.clone().repeated(times.saturating_sub(1)).then(b));
    worst(ended, broke).unwrap_or(Cost::ZERO)
}

/// What a loop is, for [`Analyzer::loop_flow`].
///
/// [`Analyzer::loop_flow`]: super::analyzer::Analyzer::loop_flow
pub(super) struct LoopShape<'a> {
    /// The compile-time number of passes, when there is one.
    pub(super) bound: Option<u32>,
    pub(super) span: Span,
    pub(super) label: Option<&'a syn::Label>,
    /// A `for` or `while` can end without an exit; a `loop` cannot.
    pub(super) ends: bool,
}

/// Where an exit lands, and the bindings at the exits that land there.
pub(super) struct ExitFrame {
    pub(super) target: Target,
    /// The frame's label, without the `'`.
    pub(super) label: Option<String>,
    /// The scope depth when the frame opened.
    pub(super) depth: usize,
    /// The join of the bindings at every exit that landed here.
    pub(super) env: Option<Env>,
    /// The same for a `continue`: it starts the next pass, not the code
    /// after the loop.
    pub(super) continues: Option<Env>,
}

impl ExitFrame {
    pub(super) fn record(&mut self, env: &Env, continues: bool) {
        let env = Env {
            scopes: env.scopes[..self.depth].to_vec(),
            closed: Rc::clone(&env.closed),
        };
        let slot = if continues {
            &mut self.continues
        } else {
            &mut self.env
        };
        match slot {
            Some(joined) => joined.join(&env),
            None => *slot = Some(env),
        }
    }
}
