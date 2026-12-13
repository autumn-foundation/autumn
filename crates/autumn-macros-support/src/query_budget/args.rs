//! Analyzer: closures, arguments and loops.

use proc_macro2::Span;
use std::fmt::Write as _;
use syn::spanned::Spanned;
use syn::{Expr, Pat};

use super::analyzer::Analyzer;
use super::attrs::{BATCH_HINT, DECLARE_HINT, LOOP_HINT};
use super::cost::{Cost, Flow, worst, worst_of};
use super::env::{Env, Kind, LoopShape, Pass, Target, loop_fall};
use super::expand::ClosureRuns;
use super::shape::Shape;
use super::std_paths::bound_names;

impl Analyzer {
    /// A closure's body, with parameter `i` bound to `params[i]`, or to
    /// `rest` past the end. A `return` inside leaves the closure only.
    pub(super) fn closure_body(
        &mut self,
        closure: &syn::ExprClosure,
        params: &[Kind],
        rest: Kind,
    ) -> Cost {
        let connection = std::mem::take(&mut self.connection_params);
        let borrows = std::mem::take(&mut self.param_referents);
        let each = std::mem::take(&mut self.param_referents_each);
        self.framed(Target::Body, None, |s| {
            s.scoped(|s| {
                for (i, input) in closure.inputs.iter().enumerate() {
                    s.bind_pat(input, params.get(i).copied().unwrap_or(rest));
                    for name in bound_names(input) {
                        s.add_referents(name.clone(), &borrows);
                        if let Some(own) = each.get(i) {
                            s.add_referents(name, own);
                        }
                    }
                    // A transaction hands its callback a connection.
                    if connection && let Pat::Ident(id) = input {
                        s.env.set_shape(&id.ident.to_string(), Some(Shape::Db));
                    }
                }
                s.cost_of(&closure.body)
            })
        })
    }

    /// An argument that may be a closure run any number of times. A query in
    /// it is unbounded.
    pub(super) fn closure_arg(&mut self, arg: &Expr, param: Kind, takes_callback: bool) -> Cost {
        let Expr::Closure(closure) = arg else {
            return self.non_closure_arg(arg, takes_callback);
        };
        let params = std::mem::take(&mut self.closure_params);
        let body = self.repeated(|s| s.closure_body(closure, &params, param));
        if body.is_zero() || matches!(body, Cost::Unbounded(_)) {
            // An unbounded body already explains itself (a nested loop, an
            // opaque helper). Do not overwrite a better diagnostic.
            return body;
        }
        Cost::unbounded(
            closure.span(),
            format!(
                "a database query ({}) runs inside a closure, which the analysis cannot prove \
                 runs only once",
                self.last_counted()
            ),
            BATCH_HINT,
        )
    }

    /// An argument that is not a closure literal. In callback position, a
    /// plain path (`PgPostRepository::find_all`, `do_work`) is a function
    /// whose body the analysis cannot read.
    fn non_closure_arg(&mut self, arg: &Expr, takes_callback: bool) -> Cost {
        self.non_closure_flow(arg, takes_callback).total()
    }

    /// The same, as a flow: a `return` or `?` in the argument keeps its path.
    fn non_closure_flow(&mut self, arg: &Expr, takes_callback: bool) -> Flow {
        let flow = self.expr(arg);
        if takes_callback && matches!(arg, Expr::Path(_)) && self.value_of(arg) == Kind::Plain {
            return Flow::cost(Cost::unbounded(
                arg.span(),
                "a function is passed by name where a closure runs, and its body is another \
                 function's business",
                DECLARE_HINT,
            ));
        }
        flow
    }

    /// The flow of one argument. A closure is a fixed cost: it runs zero or
    /// more times, or at most once under [`ClosureRuns::AtMostOnce`]. Any
    /// other argument keeps its exits.
    pub(super) fn arg_flow(
        &mut self,
        arg: &Expr,
        param: Kind,
        takes_callback: bool,
        runs: ClosureRuns,
    ) -> Flow {
        let runs_once = runs == ClosureRuns::AtMostOnce;
        match arg {
            Expr::Closure(_) if runs_once => {
                Flow::cost(self.callback_arg(arg, param, takes_callback))
            }
            Expr::Closure(_) => Flow::cost(self.closure_arg(arg, param, takes_callback)),
            _ => {
                let flow = self.non_closure_flow(arg, takes_callback);
                if runs_once {
                    self.connection_params = false;
                }
                flow
            }
        }
    }

    /// An argument that runs at most once, such as a transaction callback.
    /// The closure body is a fixed cost.
    fn callback_arg(&mut self, arg: &Expr, param: Kind, takes_callback: bool) -> Cost {
        let cost = match arg {
            Expr::Closure(closure) => {
                let params = std::mem::take(&mut self.closure_params);
                self.optional(|s| s.closure_body(closure, &params, param))
            }
            _ => self.non_closure_arg(arg, takes_callback),
        };
        // Only this argument's closure gets a connection: a named callback
        // never consumes the flag, so it must not reach a later closure.
        self.connection_params = false;
        cost
    }

    /// A loop's flow. `body` runs in its own scope and break frame, zero or
    /// more times. Every path out of the loop costs at most every pass: a
    /// `break` or `continue` to this loop ends here, and an exit to an outer
    /// label or a `return` leaves with that cost.
    pub(super) fn loop_flow(
        &mut self,
        shape: &LoopShape<'_>,
        mut body: impl FnMut(&mut Self) -> Flow,
    ) -> Flow {
        if shape.bound == Some(0) {
            // The body never runs.
            self.unreachable(|s| s.framed(Target::Loop, shape.label, |s| s.scoped(&mut body)));
            return Flow::ZERO;
        }
        let before = self.ledger.len();
        // A pass that never falls through brings no bindings to the next
        // pass or past the loop. A `continue` brings its bindings to the next
        // pass. A `break` brings them past the loop only.
        let mut breaks: Option<Env> = None;
        let mut flow = self.repeated(|s| {
            let (flow, frame) = s.in_frame(Target::Loop, shape.label, |s| {
                let start = s.env.clone();
                let flow = s.scoped(&mut body);
                if flow.fall.is_none() {
                    s.env = start;
                }
                flow
            });
            if let Some(env) = frame.continues {
                s.env.join(&env);
            }
            if let Some(env) = frame.env {
                match &mut breaks {
                    Some(joined) => joined.join(&env),
                    None => breaks = Some(env),
                }
            }
            flow
        });
        if let Some(env) = breaks {
            self.env.join(&env);
        }
        let (breaks, continues): (Vec<_>, Vec<_>) = flow
            .take_exits(shape.label, true)
            .into_iter()
            .partition(|(exit, _)| exit.breaks);
        let brk = worst_of(breaks);
        let outer = std::mem::take(&mut flow.exits);
        let pass = Pass {
            again: worst(flow.fall, worst_of(continues)),
            leave: worst(worst(flow.ret, brk.clone()), worst_of(outer.clone())),
        };
        // Only a `break` to this loop ends a `loop`; a `continue` does not.
        // A loop known to run, whose every pass leaves, never ends by itself.
        let exhausts = shape.ends && !(shape.bound.is_some_and(|n| n > 0) && pass.again.is_none());
        let again = pass.again.clone();
        let total = self.bound_loop(pass, shape.bound, shape.span, before);
        let fall = (exhausts || brk.is_some())
            .then(|| loop_fall(again, brk, exhausts, shape.bound, &total));
        Flow {
            fall,
            exits: outer
                .into_iter()
                .map(|(exit, _)| (exit, total.clone()))
                .collect(),
            // A `?` or a panic may also leave the loop.
            ret: Some(total),
        }
    }

    /// Turn a loop pass's cost into the loop's cost. Each pass but the last
    /// goes `again`; the last pass may also `leave`. A path that leaves is
    /// paid once, not once per pass.
    fn bound_loop(
        &mut self,
        pass: Pass,
        bound: Option<u32>,
        span: Span,
        ledger_before: usize,
    ) -> Cost {
        let again = pass.again.unwrap_or(Cost::ZERO);
        let last = again.clone().or_worst(pass.leave.unwrap_or(Cost::ZERO));
        if again.is_zero() || matches!(last, Cost::Unbounded(_)) {
            return last;
        }
        if let Some(times) = bound {
            if times > 1 {
                for entry in &mut self.ledger[ledger_before..] {
                    write!(entry, " ×{times}").expect("writing to a String cannot fail");
                }
            }
            return again.repeated(times.saturating_sub(1)).then(last);
        }
        let culprit = self.ledger.get(ledger_before).map_or_else(
            || "a declared query cost".to_string(),
            |entry| format!("a database query ({entry})"),
        );
        Cost::unbounded(
            span,
            format!(
                "{culprit} runs inside a loop, so this handler's query count grows with the size \
                 of the collection — the classic N+1"
            ),
            LOOP_HINT,
        )
    }
}
