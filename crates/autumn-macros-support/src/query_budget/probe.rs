//! Analyzer: probes, outputs and captures.

use std::rc::Rc;
use syn::visit::Visit;
use syn::{Block, Expr, ExprCall, ExprMethodCall, Stmt};

use super::analyzer::Analyzer;
use super::env::Kind;
use super::helpers::{
    FreeNames, immediately_invoked_closure, member_is_handle_accessor, path_ident, pattern_names,
    peel_parens, place_root,
};
use super::shape::Shape;
use super::std_paths::{bound_names, value_tails};
use super::surface::HANDLE_ACCESSORS;

impl Analyzer {
    pub(super) fn probe(&self) -> Self {
        let mut env = self.env.clone();
        env.closed = Rc::default();
        Self {
            env,
            exits: Vec::new(),
            ledger: Vec::new(),
            errors: Vec::new(),
            returned: Kind::Plain,
            connection_params: false,
            param_referents: Vec::new(),
            param_referents_each: Vec::new(),
            closure_params: Vec::new(),
            shadowed: Rc::clone(&self.shadowed),
            scopes: Rc::clone(&self.scopes),
        }
    }

    /// What an expression that runs a body at once gives: `(|x| x)(repo)`,
    /// `async { &repo }.await`, `(|| async { … })().await`. `None` for any
    /// other expression.
    pub(super) fn produced(&self, e: &Expr) -> Option<Kind> {
        match e {
            Expr::Paren(p) => self.produced(&p.expr),
            Expr::Group(g) => self.produced(&g.expr),
            // `result?` on a `Result` with known sides: the `Ok` side.
            Expr::Try(t) if self.sides_of(&t.expr).is_some() => {
                self.sides_of(&t.expr).map(|(ok, _)| ok)
            }
            Expr::Call(call) => self.invoked(call, false),
            // `result.unwrap_err()` on a `Result` with known sides: that side.
            // `result.unwrap_or(0)`: the `Ok` side or what the fallback gives.
            Expr::MethodCall(mc)
                if matches!(
                    mc.method.to_string().as_str(),
                    "unwrap"
                        | "expect"
                        | "unwrap_err"
                        | "expect_err"
                        | "unwrap_or"
                        | "unwrap_or_default"
                        | "unwrap_or_else"
                ) && self.shape_of(&mc.receiver) == Some(Shape::Res) =>
            {
                let method = mc.method.to_string();
                if method.ends_with("_err") {
                    return self.side_kind(&mc.receiver, "Err");
                }
                let ok = self.side_kind(&mc.receiver, "Ok")?;
                let error = self.side_kind(&mc.receiver, "Err").unwrap_or(Kind::Nested);
                let fallback = mc
                    .args
                    .iter()
                    .filter(|_| method.starts_with("unwrap_or"))
                    .map(|a| match a {
                        Expr::Closure(_) => self.closure_output(a, error),
                        _ => self.value_of(a),
                    })
                    .max()
                    .unwrap_or(Kind::Plain);
                Some(ok.max(fallback))
            }
            // `result.err()` on a `Result` with known sides: an `Option` of
            // that side.
            Expr::MethodCall(mc)
                if matches!(mc.method.to_string().as_str(), "ok" | "err")
                    && self.shape_of(&mc.receiver) == Some(Shape::Res) =>
            {
                let side = if mc.method == "ok" { "Ok" } else { "Err" };
                let kind = self.side_kind(&mc.receiver, side)?;
                Some(match kind {
                    Kind::Plain => Kind::Plain,
                    Kind::Handle | Kind::LazyDb => Kind::Carrier,
                    Kind::Carrier | Kind::Holder | Kind::Nested => Kind::Nested,
                })
            }
            Expr::Await(a) => {
                let base = peel_parens(&a.base);
                let output = self.output_of(base);
                // `.await` on a value that holds a handle and is not a known
                // future (`PgPostRepository::new(&mut db).await`) gives what
                // that value holds.
                output.or_else(|| {
                    Some(self.value_of(base))
                        .filter(|kind| *kind != Kind::Plain && !self.is_known_future(base))
                })
            }
            _ => None,
        }
    }

    /// What `.await` on `e` gives, when `e` is an `async` block, an invoked
    /// closure, a name bound to one, or an `if`, `match` or block whose
    /// tails are: `{ async move { repo } }` gives the handle.
    pub(super) fn output_of(&self, e: &Expr) -> Option<Kind> {
        match peel_parens(e) {
            Expr::Async(a) => Some(self.async_output(&a.block)),
            // `(|| async { &repo })()`: what its `async` block gives. A stored
            // callee (`let make = move || async move { repo }; make()`) gives
            // at most what it holds.
            Expr::Call(call) => self.invoked(call, true).or_else(|| {
                path_ident(&call.func)
                    .map(|name| self.env.binding(&name).kind)
                    .filter(|kind| *kind != Kind::Plain)
            }),
            Expr::Path(_) => path_ident(e).and_then(|name| self.env.binding(&name).output),
            other @ (Expr::If(_)
            | Expr::Match(_)
            | Expr::Block(_)
            | Expr::Unsafe(_)
            | Expr::Loop(_)) => value_tails(other)
                .into_iter()
                .filter_map(|tail| self.output_of(tail))
                .max(),
            _ => None,
        }
    }

    /// What an immediately invoked closure gives. Each parameter holds what
    /// its argument holds.
    fn invoked(&self, call: &ExprCall, awaited: bool) -> Option<Kind> {
        let closure = immediately_invoked_closure(&call.func)?;
        let params: Vec<Kind> = call.args.iter().map(|a| self.value_of(a)).collect();
        Some(self.closure_value(closure, &params, Kind::Plain, awaited))
    }

    /// What `closure` returns when parameter `i` holds `params[i]`, or
    /// `rest` past the end. When it is `awaited`, a body of `async { … }`
    /// gives what its block gives.
    pub(super) fn closure_value(
        &self,
        closure: &syn::ExprClosure,
        params: &[Kind],
        rest: Kind,
        awaited: bool,
    ) -> Kind {
        let mut probe = self.probe();
        probe.env.push();
        for (i, input) in closure.inputs.iter().enumerate() {
            probe.bind_pat(input, params.get(i).copied().unwrap_or(rest));
        }
        let tail = match &*closure.body {
            Expr::Block(b) => probe.block_value(&b.block),
            Expr::Async(a) if awaited => probe.block_value(&a.block),
            body => {
                // Run the body for its `return`s, then read its value.
                let _ = probe.expr(body);
                probe.result_value(body)
            }
        };
        tail.max(probe.returned)
    }

    /// Run a block's statements, then give what its tail expression holds.
    pub(super) fn block_value(&mut self, block: &Block) -> Kind {
        self.scoped(|s| {
            let mut kind = Kind::Plain;
            for (i, stmt) in block.stmts.iter().enumerate() {
                match stmt {
                    Stmt::Expr(tail, None) if i + 1 == block.stmts.len() => {
                        // Run the tail for its `return`s, then read its value.
                        let _ = s.expr(tail);
                        kind = s.result_value(tail);
                    }
                    _ => {
                        s.stmt(stmt);
                    }
                }
            }
            kind
        })
    }

    /// What a callback gives back in `e`. A query built there is counted
    /// there, so its result is plain, not a handle.
    pub(super) fn result_value(&self, e: &Expr) -> Kind {
        if self.is_counted_query_future(e) {
            Kind::Plain
        } else {
            self.value_of(e)
        }
    }

    /// Does the closure `c` capture a handle: a tracked name, or a handle
    /// accessor (`state.repo`, `self.db()`) on a value it did not get as a
    /// parameter? Its own parameters are not captures (`|repo| repo.len()`).
    pub(super) fn closure_captures_handle(&self, c: &syn::ExprClosure) -> bool {
        /// Finds an accessor whose root is not a closure parameter.
        struct Accessors<'p> {
            params: &'p [String],
            found: bool,
        }
        impl Accessors<'_> {
            fn outside(&self, base: &Expr) -> bool {
                place_root(base).is_none_or(|root| !self.params.contains(&root))
            }
        }
        impl<'a> Visit<'a> for Accessors<'_> {
            fn visit_expr_field(&mut self, f: &'a syn::ExprField) {
                self.found |= member_is_handle_accessor(&f.member) && self.outside(&f.base);
                syn::visit::visit_expr_field(self, f);
            }
            fn visit_expr_method_call(&mut self, m: &'a ExprMethodCall) {
                self.found |= HANDLE_ACCESSORS.contains(&m.method.to_string().as_str())
                    && self.outside(&m.receiver);
                syn::visit::visit_expr_method_call(self, m);
            }
        }
        let params = pattern_names(c.inputs.iter());
        let mut free = FreeNames {
            scopes: vec![c.inputs.iter().flat_map(bound_names).collect()],
            tracked: &|name| self.env.is_tracked(name),
            found: false,
        };
        free.visit_expr(&c.body);
        if free.found {
            return true;
        }
        let mut accessors = Accessors {
            params: &params,
            found: false,
        };
        accessors.visit_expr(&c.body);
        accessors.found
    }
}
