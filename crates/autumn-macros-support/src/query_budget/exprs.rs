//! Analyzer: expressions.

use quote::ToTokens as _;
use syn::spanned::Spanned;
use syn::{Expr, Pat};

use super::analyzer::Analyzer;
use super::attrs::DECLARE_HINT;
use super::cost::{Cost, Exit, Flow, worst, worst_of};
use super::env::{Env, Kind, LoopShape, Target};
use super::helpers::{
    block_tail, const_bound, guard_prefix, immediately_invoked_closure, is_compound_assign,
    opaque_operator, overloads_output, pattern_always_matches, patterns_disjoint, peel_parens,
};
use super::std_paths::{bound_names, branch_tails};
use super::types::tokens_mention_any;

impl Analyzer {
    // ── Expressions ──────────────────────────────────────────────────

    pub(super) fn expr(&mut self, expr: &Expr) -> Flow {
        self.expr_in(expr, false)
    }

    /// The cost of every path through `expr`. Used for operands, where an
    /// exit is rare: taking it as a fall-through can only over-count.
    pub(super) fn cost_of(&mut self, expr: &Expr) -> Cost {
        self.expr(expr).total()
    }

    /// `awaited` says whether this expression is the base of an enclosing
    /// `.await` — the marker that a chain actually runs.
    #[allow(clippy::too_many_lines)]
    fn expr_in(&mut self, expr: &Expr, awaited: bool) -> Flow {
        match expr {
            Expr::Await(e) => {
                let flow = self.expr_in(&e.base, true);
                // `pending.await` on `let pending = repo.scoped();`: the
                // terminal call runs here.
                // A chain awaited in place already counted its query.
                if !matches!(peel_parens(&e.base), Expr::MethodCall(_))
                    && self.is_pending_query(&e.base)
                {
                    let query = self.count("deferred builder awaited");
                    return flow.then(Flow::cost(query));
                }
                // No std container method gives a future. `repos.push(repo)
                // .await` is an application method of that name, which may
                // query through the handles.
                if !matches!(flow.fall, Some(Cost::Unbounded(_)))
                    && self.is_container_result(&e.base)
                {
                    return flow.then(Flow::cost(Cost::unbounded(
                        e.span(),
                        "this awaits a method with a standard container name on handles, so it \
                         is an application method, and what it runs is another function's \
                         business",
                        DECLARE_HINT,
                    )));
                }
                // `.await` on a value that holds a handle and is not a known
                // future: `PgPostRepository::new(&mut db)` stored, then
                // awaited. A base that is already reported keeps its reason.
                if matches!(flow.fall, Some(Cost::Unbounded(_)))
                    || self.is_known_future(&e.base)
                    || self.value_of(&e.base) == Kind::Plain
                {
                    return flow;
                }
                flow.then(Flow::cost(Cost::unbounded(
                    e.span(),
                    "this awaits a value that holds the database handle, such as an `async` \
                     constructor, and what it runs is another function's business",
                    DECLARE_HINT,
                )))
            }
            Expr::Try(e) => {
                let flow = self.expr_in(&e.expr, awaited);
                if self.exit_question() {
                    // A failed `?` lands after its `try` block.
                    return flow.then(Flow {
                        fall: Some(Cost::ZERO),
                        ..Flow::exit_to_try()
                    });
                }
                flow
            }
            Expr::Paren(e) => self.expr_in(&e.expr, awaited),
            Expr::Group(e) => self.expr_in(&e.expr, awaited),

            Expr::MethodCall(mc) => self.method_chain(mc, awaited),
            // `(|| async move { … })()` — the shape `#[cached]` wraps a handler
            // body in. It runs exactly once, so it is seen through rather than
            // reported as a closure the user never wrote.
            Expr::Call(call) if immediately_invoked_closure(&call.func).is_some() => {
                let closure = immediately_invoked_closure(&call.func)
                    .expect("guarded by the match arm above");
                // Each parameter takes its argument as it was when it ran:
                // a later argument may change what an earlier one read.
                // `(|slot| slot.push(repo))(&mut list)`: each parameter
                // borrows what its argument borrows.
                // A `return` or `?` in an argument leaves before the body.
                let mut flow = Flow::ZERO;
                let mut params = Vec::new();
                let mut borrows = Vec::new();
                let mut reads = Vec::new();
                for (i, arg) in call.args.iter().enumerate() {
                    if i > 0 {
                        reads.push(self.env.clone());
                    }
                    flow = flow.then(self.expr(arg));
                    params.push(self.value_of(arg));
                    borrows.push(self.referents_of(arg));
                }
                // The call's value is read again later: keep each read.
                self.keep_reads(reads);
                self.param_referents_each = borrows;
                flow.then(Flow::cost(self.closure_body(closure, &params, Kind::Plain)))
            }
            Expr::Call(call) => self.call(call, awaited),
            Expr::Macro(m) => self.mac_flow(&m.mac),
            Expr::Closure(_) => Flow::cost(self.closure_arg(expr, Kind::Plain, false)),

            Expr::ForLoop(f) => {
                // The iterable runs first: what its value holds is known after.
                let iter = self.expr(&f.expr);
                let element = self.value_of(&f.expr).element();
                let shape = LoopShape {
                    // An iterable that never falls through leaves before the body.
                    bound: if iter.fall.is_none() {
                        Some(0)
                    } else {
                        const_bound(&f.expr)
                    },
                    span: f.span(),
                    label: f.label.as_ref(),
                    ends: true,
                };
                // `for target in slots.iter_mut()`, `for target in &mut slots`:
                // each element borrows into the container.
                let targets = self.referents_of(&f.expr);
                let body = self.loop_flow(&shape, |s| {
                    s.bind_pat(&f.pat, element);
                    for name in bound_names(&f.pat) {
                        s.add_referents(name, &targets);
                    }
                    s.block(&f.body)
                });
                iter.then(body)
            }
            // The condition runs on every pass, so a query in it
            // (`while let Some(job) = repo.next_pending().await?`) is
            // loop-resident.
            // A `while` ends when its condition is false: that path leaves
            // like a `break`, and pays for the condition.
            Expr::While(w) => {
                let shape = LoopShape {
                    bound: None,
                    span: w.span(),
                    label: w.label.as_ref(),
                    ends: false,
                };
                self.loop_flow(&shape, |s| {
                    // A condition that never falls through (`while { return
                    // …; }`) leaves before the body.
                    let cond = s.expr(&w.cond);
                    if cond.fall.is_none() {
                        s.unreachable(|s| s.block(&w.body));
                        return cond;
                    }
                    s.exit_loop(None, false);
                    let stop = Flow {
                        fall: None,
                        exits: vec![(
                            Exit {
                                label: None,
                                breaks: true,
                            },
                            Cost::ZERO,
                        )],
                        ret: None,
                    };
                    cond.then(stop.or_worst(s.block(&w.body)))
                })
            }
            // A `loop` ends only by an exit.
            Expr::Loop(l) => {
                let shape = LoopShape {
                    bound: None,
                    span: l.span(),
                    label: l.label.as_ref(),
                    ends: false,
                };
                self.loop_flow(&shape, |s| s.block(&l.body))
            }

            Expr::If(i) => {
                // `if let` binds in a scope that covers the condition and the
                // then-branch only.
                self.env.push();
                let cond = self.expr(&i.cond);
                let mut else_env = self.env.clone();
                else_env.pop();
                let then = self.block(&i.then_branch);
                self.env.pop();
                let then_env = std::mem::replace(&mut self.env, else_env);
                let els = i
                    .else_branch
                    .as_ref()
                    .map_or(Flow::ZERO, |(_, e)| self.expr(e));
                // Only a branch that falls through brings its bindings to
                // the next statement. Its exits recorded their own.
                match (then.fall.is_some(), els.fall.is_some()) {
                    (true, true) => self.env.join(&then_env),
                    (true, false) => self.env = then_env,
                    (false, _) => {}
                }
                let (then, els) = if self.picks_mixed_deferred(expr) {
                    let els_value = i.else_branch.as_ref().map(|(_, e)| &**e);
                    (
                        self.charge_deferred(then, block_tail(&i.then_branch)),
                        self.charge_deferred(els, els_value),
                    )
                } else {
                    (then, els)
                };
                cond.then(then.or_worst(els))
            }
            Expr::Match(m) => self.match_expr(m, expr),

            Expr::Block(b) if b.label.is_some() => {
                // `break 'label` lands after the block.
                let mut flow = self.framed(Target::Block, b.label.as_ref(), |s| s.block(&b.block));
                let own = worst_of(flow.take_exits(b.label.as_ref(), false));
                Flow {
                    fall: worst(flow.fall, own),
                    ..flow
                }
            }
            Expr::TryBlock(t) => {
                let mut flow = self.framed(Target::Try, None, |s| s.block(&t.block));
                let own = worst_of(flow.take_try_exits());
                Flow {
                    fall: worst(flow.fall, own),
                    ..flow
                }
            }
            Expr::Block(syn::ExprBlock { block, .. })
            | Expr::Unsafe(syn::ExprUnsafe { block, .. }) => self.block(block),
            // An async block may never be polled. A `return` or `?` in it
            // leaves the block only.
            Expr::Async(a) => Flow::cost(
                self.optional(|s| s.framed(Target::Body, None, |s| s.block(&a.block).total())),
            ),
            Expr::Const(c) => Flow::cost(self.block(&c.block).total()),

            Expr::Array(a) => self.each(a.elems.iter()),
            Expr::Tuple(t) => self.each(t.elems.iter()),
            // The value runs before the place.
            Expr::Assign(a) => {
                let value = self.expr(&a.right);
                let read = self.env.clone();
                let flow = value.then(self.expr(&a.left));
                self.keep_reads(vec![read]);
                self.assign(&a.left, &a.right);
                flow
            }
            // The right side of `&&` / `||` may not run. Its bindings go on
            // only when it falls through.
            Expr::Binary(b) if matches!(b.op, syn::BinOp::And(_) | syn::BinOp::Or(_)) => {
                let left = self.expr(&b.left);
                let entry = self.env.clone();
                let right = self.expr(&b.right);
                if right.fall.is_some() {
                    self.env.join(&entry);
                } else {
                    self.env = entry;
                }
                left.then(Flow::ZERO.or_worst(right))
            }
            // `ctx += repo`: an overloaded compound assignment may store the
            // right side in the left.
            Expr::Binary(b) if is_compound_assign(&b.op) => {
                // A std number type runs the value first. An overloaded
                // operator runs the place first. Take both orders.
                let entry = self.env.clone();
                let (ledger, errors) = (self.ledger.len(), self.errors.len());
                let value = self.expr(&b.right);
                let read = self.env.clone();
                let value_first = value.then(self.expr(&b.left));
                self.keep_reads(vec![read]);
                let after = std::mem::replace(&mut self.env, entry);
                self.ledger.truncate(ledger);
                self.errors.truncate(errors);
                let place_first = self.expr(&b.left).then(self.expr(&b.right));
                self.env.join(&after);
                self.store_into(&b.left, "", &[&b.right]);
                value_first.or_worst(place_first)
            }
            // The left side runs first; the right may change what it read.
            Expr::Binary(b) => {
                let opaque = overloads_output(&b.op)
                    && (self.expr_carries_handle(&b.left) || self.expr_carries_handle(&b.right));
                let flow = self.each([&*b.left, &*b.right].into_iter());
                if opaque {
                    return flow.then(Flow::cost(opaque_operator(b.span(), &b.op)));
                }
                flow
            }
            Expr::Return(r) => {
                let value = r.expr.as_deref().map_or(Flow::ZERO, |e| self.expr(e));
                if let Some(e) = r.expr.as_deref() {
                    self.returned = self.returned.max(self.result_value(e));
                }
                self.exit_body();
                value.then(Flow::RETURN)
            }
            Expr::Break(b) => {
                let value = b.expr.as_deref().map_or(Flow::ZERO, |e| self.expr(e));
                self.exit_loop(b.label.as_ref(), false);
                value.then(Flow::exit_to(b.label.as_ref(), true))
            }
            Expr::Continue(c) => {
                self.exit_loop(c.label.as_ref(), true);
                Flow::exit_to(c.label.as_ref(), false)
            }
            Expr::Cast(c) => self.expr(&c.expr),
            Expr::Field(f) => self.expr(&f.base),
            // The base runs first; the index may change what it read.
            Expr::Index(i) => self.each([&*i.expr, &*i.index].into_iter()),
            Expr::Let(l) => {
                let flow = self.expr(&l.expr);
                self.bind_init(&l.pat, &l.expr);
                flow
            }
            Expr::Range(r) => self.each(r.start.iter().chain(r.end.iter()).map(|e| &**e)),
            Expr::RawAddr(r) => self.expr(&r.expr),
            Expr::Reference(r) => self.expr(&r.expr),
            Expr::Repeat(r) => self.expr(&r.expr).then(self.expr(&r.len)),
            Expr::Struct(s) => self.each(s.fields.iter().map(|f| &f.expr).chain(s.rest.as_deref())),
            // `-repo`, `!repo`: an overloaded `Neg` or `Not` may return anything.
            Expr::Unary(u) => {
                let opaque =
                    !matches!(u.op, syn::UnOp::Deref(_)) && self.expr_carries_handle(&u.expr);
                let flow = self.expr(&u.expr);
                if opaque {
                    return flow.then(Flow::cost(opaque_operator(u.span(), &u.op)));
                }
                flow
            }
            Expr::Yield(y) => y.expr.as_deref().map_or(Flow::ZERO, |e| self.expr(e)),

            // Forms that hold no reachable call at all.
            Expr::Lit(_) | Expr::Path(_) | Expr::Infer(_) => Flow::ZERO,

            // `Expr::Verbatim` — syntax this `syn` could not parse — and any
            // variant a future `syn` adds. Assuming those are query-free would
            // make the no-false-negative claim depend on the toolchain, so an
            // unreadable form that names the handle is reported instead.
            other => {
                if tokens_mention_any(&other.to_token_stream(), &|name| self.env.is_tracked(name)) {
                    Flow::cost(Cost::unbounded(
                        other.span(),
                        "an expression form the analysis does not recognise names the database \
                         handle",
                        DECLARE_HINT,
                    ))
                } else {
                    Flow::ZERO
                }
            }
        }
    }

    /// A `match`. Each arm starts from the bindings after the scrutinee, and
    /// the bindings of the arms that fall through join afterwards. Exactly one body runs, so bodies
    /// take the worst arm. A failing guard falls through to the next arm, so
    /// every guard on the path can run: guards sum.
    fn match_expr(&mut self, m: &syn::ExprMatch, whole: &Expr) -> Flow {
        let scrutinee = self.expr(&m.expr);
        let entry = self.env.clone();
        // The guards tried so far, with their patterns and the bindings
        // after them: an arm runs after every guard before it whose pattern
        // can match its value.
        let mut tried: Vec<(&Pat, Cost, Env)> = Vec::new();
        let mut bodies = Vec::new();
        let mut joined: Option<Env> = None;
        for arm in &m.arms {
            let (pat, guard) = crate::parse::arm_pat_and_guard(arm);
            self.env = entry.clone();
            for (earlier, _, after) in &tried {
                if !patterns_disjoint(earlier, pat, self.shadowed_at(pat)) {
                    self.env.join(after);
                }
            }
            let depth = self.env.depth();
            let (guard, after_guard, body) = self.scoped(|s| {
                s.bind_init(pat, &m.expr);
                let guard = guard.map_or(Flow::ZERO, |g| s.expr(g));
                let after_guard = s.env.clone();
                // A guard that never falls through never runs the body.
                let body = if guard.fall.is_some() {
                    s.annotated(&arm.attrs, |s| s.expr(&arm.body))
                } else {
                    s.unreachable(|s| s.annotated(&arm.attrs, |s| s.expr(&arm.body)))
                };
                (guard, after_guard, body)
            });
            let guard_falls = guard.fall.clone();
            let prefix = guard_prefix(
                tried
                    .iter()
                    .filter(|(earlier, _, _)| {
                        !patterns_disjoint(earlier, pat, self.shadowed_at(pat))
                    })
                    .map(|(earlier, cost, _)| (*earlier, cost)),
                self.shadowed_at(pat),
            );
            let body = Flow::cost(prefix).then(guard).then(body);
            // A later arm runs after this guard falls through, or after
            // this pattern fails (and the guard does not run).
            if let Some(cost) = guard_falls.clone() {
                // A failing guard falls through to the next arm with its
                // bindings.
                let mut after_guard = after_guard;
                after_guard.scopes.truncate(depth);
                tried.push((pat, cost, after_guard));
            }
            // `_ if { return …; } => …`: no later arm can run.
            let ends = guard_falls.is_none() && pattern_always_matches(pat);
            let falls = body.fall.is_some();
            bodies.push((body, &*arm.body));
            if falls {
                let arm_env = std::mem::replace(&mut self.env, Env::new());
                match &mut joined {
                    Some(env) => env.join(&arm_env),
                    None => joined = Some(arm_env),
                }
            }
            // Otherwise the arm always leaves; its exits recorded their
            // bindings.
            if ends {
                break;
            }
        }
        self.env = joined.unwrap_or_else(|| {
            let mut all = entry;
            for (_, _, after) in &tried {
                all.join(after);
            }
            all
        });
        let mixed = self.picks_mixed_deferred(whole);
        let mut flow = Flow::NEVER;
        for (body, value) in bodies {
            let body = if mixed {
                self.charge_deferred(body, Some(value))
            } else {
                body
            };
            flow = flow.or_worst(body);
        }
        scrutinee.then(flow)
    }

    /// Does the `if` or `match` `e` pick between known futures, some of
    /// them builder chains and some not? An `.await` cannot tell which
    /// one it runs, so each builder chain pays its query where it is built.
    fn picks_mixed_deferred(&self, e: &Expr) -> bool {
        branch_tails(e).is_some_and(|tails| {
            let pending = tails.iter().filter(|t| self.is_pending_query(t)).count();
            pending > 0 && pending < tails.len() && tails.iter().all(|t| self.is_known_future(t))
        })
    }

    /// `flow`, plus the query of a builder chain that `value` gives.
    fn charge_deferred(&mut self, flow: Flow, value: Option<&Expr>) -> Flow {
        if value.is_some_and(|v| self.is_pending_query(v)) {
            let query = self.count("deferred builder awaited");
            flow.then(Flow::cost(query))
        } else {
            flow
        }
    }

    pub(super) fn each<'a>(&mut self, exprs: impl Iterator<Item = &'a Expr>) -> Flow {
        // A later part may change what an earlier part read:
        // `(source.take(), { source = None; })`.
        let mut flow = Flow::ZERO;
        let mut reads = Vec::new();
        for (i, expr) in exprs.enumerate() {
            if i > 0 {
                reads.push(self.env.clone());
            }
            let next = self.expr(expr);
            flow = flow.then(next);
        }
        self.keep_reads(reads);
        flow
    }
}
