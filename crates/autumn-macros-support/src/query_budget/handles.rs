//! Analyzer: handle and carrier checks.

use quote::ToTokens as _;
use syn::{Block, Expr, ExprMethodCall};

use super::analyzer::Analyzer;
use super::env::Kind;
use super::helpers::{
    block_tail, break_results, call_path_name, is_handle_constructor, member_is_handle_accessor,
    member_name, name_is_handle_part, overloads_output, path_ident, peel_parens, peel_refs,
    wrapper_root,
};
use super::shape::{Shape, callback_side};
use super::std_paths::value_tails;
use super::surface::{
    CARRIER_METHODS, ELEMENT_METHODS, EXECUTORS, HANDLE_ACCESSORS, HANDLE_BUILDERS,
    HANDLE_TRANSITIONS, OUTPUT_CALLBACKS, RESULT_UNWRAP_METHODS, SAME_TYPE_METHODS,
};
use super::types::tokens_mention_any;

impl Analyzer {
    /// Is `e` a user value that holds a handle (`Ctx { repo }`)? Its methods
    /// are the user's, so none of them is a known container method.
    pub(super) fn expr_is_holder(&self, e: &Expr) -> bool {
        if let Some(kind) = self.produced(e) {
            return kind == Kind::Holder;
        }
        match e {
            Expr::Struct(st) => {
                !self.expr_is_handle(e)
                    && (st.fields.iter().any(|f| self.holds(&f.expr))
                        || st.rest.as_deref().is_some_and(|r| self.holds(r)))
            }
            Expr::Path(_) => path_ident(e).is_some_and(|name| self.env.get(&name) == Kind::Holder),
            Expr::Field(f) => self.part_kind(f) == Some(Kind::Holder),
            // `ctx.clone()` has the type of `ctx`.
            Expr::MethodCall(mc) => {
                (SAME_TYPE_METHODS.contains(&mc.method.to_string().as_str())
                    && self.expr_is_holder(&mc.receiver))
                    || self.callback_result(mc) == Kind::Holder
                    // `helper.identity(repo)`: an opaque method may give back
                    // the handle it is handed. A known std method or a
                    // counted query (`table.load(&mut db)`, `repo.find(…)`)
                    // does not. A user `len` may: a name alone is no proof.
                    || (mc.args.iter().any(|a| self.expr_carries_handle(a))
                        && !EXECUTORS.contains(&mc.method.to_string().as_str())
                        && !self.chain_root_is_handle(e)
                        && !self.known_container_method(
                            &mc.receiver,
                            &mc.method.to_string(),
                            mc.args.len(),
                        ))
            }
            // `Ctx(repo)`: a user tuple struct that holds the handle.
            // `identity(repo)`: an opaque helper may give it back.
            Expr::Call(c) => {
                !self.is_container_constructor(c)
                    && !is_handle_constructor(c)
                    && c.args.iter().any(|a| self.holds(a))
            }
            Expr::Loop(_) | Expr::Block(syn::ExprBlock { label: Some(_), .. }) => {
                break_results(e).into_iter().any(|v| self.expr_is_holder(v))
            }
            // `{ move || repo }`, `if flag { Ctx { repo } } else { … }`.
            Expr::If(_) | Expr::Match(_) | Expr::Block(_) | Expr::Unsafe(_) => {
                value_tails(e).into_iter().any(|v| self.expr_is_holder(v))
            }
            // A closure that captures a handle holds it, like a user value.
            Expr::Closure(c) => self.closure_captures_handle(c),
            // A future that gives a handle holds it: `async { &repo }`.
            Expr::Async(a) => {
                tokens_mention_any(&a.block.to_token_stream(), &|name| {
                    self.env.is_tracked(name)
                }) && self.async_output(&a.block) != Kind::Plain
            }
            Expr::Reference(r) => self.expr_is_holder(&r.expr),
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => self.expr_is_holder(&u.expr),
            // `repo + x`, `-repo`: an overloaded operator may give the handle
            // back, like an opaque helper.
            Expr::Binary(b) => {
                overloads_output(&b.op)
                    && (self.expr_carries_handle(&b.left) || self.expr_carries_handle(&b.right))
            }
            Expr::Unary(u) => self.expr_carries_handle(&u.expr),
            Expr::Paren(p) => self.expr_is_holder(&p.expr),
            Expr::Group(g) => self.expr_is_holder(&g.expr),
            _ => false,
        }
    }

    /// What `f` holds, when its base is a name bound to a struct or tuple
    /// literal.
    pub(super) fn part_kind(&self, f: &syn::ExprField) -> Option<Kind> {
        self.env
            .part(&path_ident(&f.base)?, &member_name(&f.member))
    }

    /// Does this expression *evaluate to* a database handle (as opposed to
    /// merely mentioning one)?
    pub(super) fn expr_is_handle(&self, expr: &Expr) -> bool {
        if self.expr_is_nested(expr) {
            return false;
        }
        if let Some(kind) = self.produced(expr) {
            return kind.is_handle();
        }
        match expr {
            Expr::Path(p) => p
                .path
                .get_ident()
                .is_some_and(|i| self.env.get(&i.to_string()).is_handle()),
            Expr::Reference(r) => self.expr_is_handle(&r.expr),
            Expr::RawAddr(r) => self.expr_is_handle(&r.expr),
            Expr::Cast(c) => self.expr_is_handle(&c.expr),
            Expr::Paren(p) => self.expr_is_handle(&p.expr),
            Expr::Group(g) => self.expr_is_handle(&g.expr),
            // `self.conn().await?`. Only `?` unwraps to the handle: a bare
            // `.await` on a fallible accessor is a `Result` (#2546 review,
            // round 3). Recurses into the narrower check so that an awaited
            // deferred future (`pending.await?`) is not a handle (#2546).
            // `?` on a carrier takes its part (`maybe?`, `maybe.ok_or(e)?`),
            // and `?` on a name that holds a `Result<Db, E>` gives the `Db`.
            Expr::Try(t) => {
                self.awaited_expr_is_fresh_handle(&t.expr)
                    || self.expr_is_carrier(&t.expr)
                    || (path_ident(&t.expr).is_some() && self.expr_is_handle(&t.expr))
            }
            Expr::Unary(u) => matches!(u.op, syn::UnOp::Deref(_)) && self.expr_is_handle(&u.expr),
            // `Arc::new(repo)`: a smart pointer derefs to the handle.
            // `PgPostRepository(pool)`: a value of a handle type is a handle.
            Expr::Call(c) => {
                (self.is_smart_pointer_new(c)
                    && c.args.first().is_some_and(|a| self.expr_is_handle(a)))
                    || is_handle_constructor(c)
            }
            Expr::Struct(st) => st
                .path
                .segments
                .last()
                .is_some_and(|s| name_is_handle_part(&s.ident.to_string())),
            // A field of a handle (`db.inner`), a field that conventionally
            // holds one (`self.repo`), or a field of a carrier (`pair.0`).
            Expr::Field(f) => {
                if let Some(kind) = self.part_kind(f) {
                    return kind.is_handle() || member_is_handle_accessor(&f.member);
                }
                self.expr_is_handle(&f.base)
                    || member_is_handle_accessor(&f.member)
                    || self.expr_is_carrier(&f.base)
            }
            // An element of a carrier: `repos[0]`.
            Expr::Index(i) => self.expr_is_carrier(&i.expr) || self.expr_is_handle(&i.expr),
            Expr::MethodCall(mc) => self.method_is_handle(mc),
            // A handle selected through a conditional is still a handle. Any
            // arm is enough (#1667 review, round four).
            Expr::If(i) => {
                self.block_tail_is_handle(&i.then_branch)
                    || i.else_branch
                        .as_ref()
                        .is_some_and(|(_, e)| self.expr_is_handle(e))
            }
            Expr::Match(m) => m.arms.iter().any(|arm| self.expr_is_handle(&arm.body)),
            Expr::Loop(_) | Expr::Block(syn::ExprBlock { label: Some(_), .. }) => {
                break_results(expr)
                    .into_iter()
                    .any(|v| self.expr_is_handle(v))
            }
            Expr::Block(b) => self.block_tail_is_handle(&b.block),
            Expr::Unsafe(u) => self.block_tail_is_handle(&u.block),
            _ => false,
        }
    }

    /// Does this `map` (or an `Option`'s `and_then`) replace every part of an
    /// `Option` or an iterator with its closure's output? Then the result
    /// holds only what the closure returns (`Some(repo).map(|_| 1)` is
    /// plain). A `Result`'s `map` and `and_then` keep its `Err` side.
    pub(super) fn maps_away(&self, mc: &ExprMethodCall) -> bool {
        let shape = self.shape_of(&mc.receiver);
        matches!(mc.args.last(), Some(Expr::Closure(_)))
            && match mc.method.to_string().as_str() {
                "map" => matches!(
                    shape,
                    Some(Shape::Opt | Shape::OptRef | Shape::Iter | Shape::IterRef)
                ),
                // `Option::and_then` gives what its closure returns.
                "and_then" => matches!(shape, Some(Shape::Opt | Shape::OptRef)),
                _ => false,
            }
            || self.keeps_plain_side(mc)
    }

    /// Does `mc` map one side of a named `Result` and keep a side that is
    /// plain? `result.map(|_| 1)` keeps the `Err` side.
    fn keeps_plain_side(&self, mc: &ExprMethodCall) -> bool {
        if self.shape_of(&mc.receiver) != Some(Shape::Res) {
            return false;
        }
        let kept = match mc.method.to_string().as_str() {
            "map" | "and_then" => "Err",
            "map_err" | "or_else" => "Ok",
            _ => return false,
        };
        self.side_kind(&mc.receiver, kept) == Some(Kind::Plain)
    }

    /// What callback `arg` of `mc` takes when the receiver is a named
    /// `Result` with known sides: `result.map_err(|e| …)` takes the error.
    pub(super) fn side_param(&self, mc: &ExprMethodCall, arg: usize) -> Option<Kind> {
        if self.shape_of(&mc.receiver) != Some(Shape::Res) {
            return None;
        }
        let side = callback_side(&mc.method.to_string(), arg, mc.args.len())?;
        self.side_kind(&mc.receiver, side)
    }

    /// What side `side` (`Ok` or `Err`) of a named `Result` with known sides
    /// holds: `result`, `result.as_ref()`, `result.as_mut()`.
    pub(super) fn side_kind(&self, e: &Expr, side: &str) -> Option<Kind> {
        match (side, self.sides_of(e)) {
            ("Ok", Some((ok, _))) => Some(ok),
            ("Err", Some((_, err))) => Some(err),
            _ => self.env.part(&wrapper_root(e)?, side),
        }
    }

    /// What the `Ok` and `Err` sides of a `Result` hold, when known: a named
    /// `Result`, through `as_ref`, `as_mut`, `inspect`, `inspect_err` and
    /// `clone`, and after `map` or `map_err`.
    pub(super) fn sides_of(&self, e: &Expr) -> Option<(Kind, Kind)> {
        let mc = match peel_refs(e) {
            Expr::MethodCall(mc) => mc,
            // `Ok::<T, E>(x)`: the other side holds nothing.
            Expr::Call(c) if self.is_container_constructor(c) => {
                let held = c.args.first().map_or(Kind::Plain, |a| self.value_of(a));
                return match call_path_name(c).as_deref() {
                    Some("Ok") => Some((held, Kind::Plain)),
                    Some("Err") => Some((Kind::Plain, held)),
                    _ => None,
                };
            }
            other => {
                let name = path_ident(other)?;
                return Some((self.env.part(&name, "Ok")?, self.env.part(&name, "Err")?));
            }
        };
        let method = mc.method.to_string();
        let callback = |side: Kind| match mc.args.last() {
            Some(f @ Expr::Closure(_)) => Some(self.closure_output(f, side)),
            _ => None,
        };
        match method.as_str() {
            "as_ref" | "as_mut" | "inspect" | "inspect_err" | "clone" => {
                self.sides_of(&mc.receiver)
            }
            "map" => {
                let (ok, err) = self.sides_of(&mc.receiver)?;
                Some((callback(ok)?, err))
            }
            "map_err" => {
                let (ok, err) = self.sides_of(&mc.receiver)?;
                Some((ok, callback(err)?))
            }
            // The callback gives a `Result`: `and_then` keeps the old error
            // side too, `or_else` the old value side.
            "and_then" => {
                let (ok, err) = self.sides_of(&mc.receiver)?;
                let (new_ok, new_err) = self.callback_sides(mc.args.last()?, ok)?;
                Some((new_ok, err.max(new_err)))
            }
            "or_else" => {
                let (ok, err) = self.sides_of(&mc.receiver)?;
                let (new_ok, new_err) = self.callback_sides(mc.args.last()?, err)?;
                Some((ok.max(new_ok), new_err))
            }
            _ => None,
        }
    }

    /// The sides of the `Result` a callback gives when its parameter holds
    /// `param`: its tail is `Ok(x)`, `Err(x)` or a `Result` with known
    /// sides. `None` for a body with statements or a `return`.
    fn callback_sides(&self, f: &Expr, param: Kind) -> Option<(Kind, Kind)> {
        let Expr::Closure(closure) = f else {
            return None;
        };
        let tail = match &*closure.body {
            Expr::Block(b) if b.block.stmts.len() == 1 => block_tail(&b.block)?,
            Expr::Block(_) => return None,
            body => body,
        };
        let mut probe = self.probe();
        probe.env.push();
        for input in &closure.inputs {
            probe.bind_pat(input, param);
        }
        let _ = probe.expr(tail);
        if probe.returned != Kind::Plain {
            return None;
        }
        probe.sides_of(peel_parens(tail))
    }

    /// Is `e` a database connection: a handle with the `Db` shape? A
    /// repository is not one, so a `RunnerRepository::tx` may run its
    /// callback many times. A `LazyDb` is not one either: it has only
    /// `checkout`, so its `tx` is a user's.
    pub(super) fn is_connection(&self, e: &Expr) -> bool {
        self.value_of(e) == Kind::Handle && self.shape_of(e) == Some(Shape::Db)
    }

    /// Does this call give an `Option` of a part (`deque.remove(0)`)?
    fn gives_option_of_part(&self, mc: &ExprMethodCall) -> bool {
        let method = mc.method.to_string();
        self.shape_of(&mc.receiver)
            .is_some_and(|shape| shape.option_of_part(&method))
    }

    /// Does this method call evaluate to a handle?
    pub(super) fn method_is_handle(&self, mc: &ExprMethodCall) -> bool {
        let method = mc.method.to_string();
        if HANDLE_ACCESSORS.contains(&method.as_str()) || self.callback_result(mc) == Kind::Handle {
            return true;
        }
        // A method on a carrier that returns a part: `repos.remove(0)`.
        if self.expr_is_carrier(&mc.receiver) {
            return ELEMENT_METHODS.contains(&method.as_str())
                && !OUTPUT_CALLBACKS.contains(&method.as_str())
                && !self.gives_option_of_part(mc)
                && !self
                    .shape_of(&mc.receiver)
                    .is_some_and(|shape| shape.scalar_result(&method));
        }
        // `.expect(...)`/`.unwrap()` stand in for `?`
        // (`ctx.conn().await.expect("connection")`, #2546 review round 5).
        //
        // KNOWN LIMITATION (#2546 review, round 7): `let result =
        // ctx.conn().await; let db = result.unwrap();` is not caught. `result`
        // would need a new `Kind`: "a `Result` that unwraps to a handle".
        if RESULT_UNWRAP_METHODS.contains(&method.as_str()) {
            return self.awaited_expr_is_fresh_handle(&mc.receiver);
        }
        HANDLE_BUILDERS.contains(&method.as_str()) && self.expr_is_handle(&mc.receiver)
    }

    /// The peeled target of a `.await`/`?`: does *this* expression produce a
    /// fresh handle? A bare name never does here, so the result of an awaited
    /// deferred future is not a handle.
    fn awaited_expr_is_fresh_handle(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Reference(r) => self.awaited_expr_is_fresh_handle(&r.expr),
            Expr::RawAddr(r) => self.awaited_expr_is_fresh_handle(&r.expr),
            Expr::Cast(c) => self.awaited_expr_is_fresh_handle(&c.expr),
            Expr::Paren(p) => self.awaited_expr_is_fresh_handle(&p.expr),
            Expr::Group(g) => self.awaited_expr_is_fresh_handle(&g.expr),
            Expr::Await(a) => self.awaited_expr_is_fresh_handle(&a.base),
            Expr::Try(t) => self.awaited_expr_is_fresh_handle(&t.expr),
            Expr::Field(f) => self.expr_is_handle(&f.base) || member_is_handle_accessor(&f.member),
            // Accessors only, never `HANDLE_BUILDERS`: an awaited builder name
            // is counted as the query, so its result is rows, not a handle
            // (#2546 review, round 4).
            //
            // KNOWN LIMITATION (#2546 review, round 6): `db.pool().get().await?`
            // is not caught; it has the shape of a query through an accessor.
            // `checkout` counts only on a known `LazyDb` (PR #2762, round 3).
            Expr::MethodCall(mc) => {
                let method = mc.method.to_string();
                // `checkout` on any handle gives a handle: a `LazyDb` taken
                // from a container (`[lazy].into_iter().next()`) is a plain
                // handle here, and its connection must stay tracked.
                HANDLE_ACCESSORS.contains(&method.as_str())
                    || (HANDLE_TRANSITIONS.contains(&method.as_str())
                        && (self.expr_is_lazy_db(&mc.receiver)
                            || self.expr_is_handle(&mc.receiver)))
            }
            _ => false,
        }
    }

    /// Is this expression known to be a `LazyDb`, not only some handle?
    /// Narrow on purpose: a name convention (`HANDLE_ACCESSORS`) says "some
    /// handle", never "a `LazyDb`". A missed `LazyDb` only makes its
    /// `checkout` count as a query.
    pub(super) fn expr_is_lazy_db(&self, expr: &Expr) -> bool {
        if let Some(kind) = self.produced(expr) {
            return kind == Kind::LazyDb;
        }
        match expr {
            Expr::Path(p) => p
                .path
                .get_ident()
                .is_some_and(|i| self.env.get(&i.to_string()) == Kind::LazyDb),
            Expr::Reference(r) => self.expr_is_lazy_db(&r.expr),
            Expr::RawAddr(r) => self.expr_is_lazy_db(&r.expr),
            Expr::Cast(c) => self.expr_is_lazy_db(&c.expr),
            Expr::Paren(p) => self.expr_is_lazy_db(&p.expr),
            Expr::Group(g) => self.expr_is_lazy_db(&g.expr),
            Expr::Unary(u) => matches!(u.op, syn::UnOp::Deref(_)) && self.expr_is_lazy_db(&u.expr),
            // `lazy?` on a `Result<LazyDb, E>`.
            Expr::Try(t) => path_ident(&t.expr).is_some() && self.expr_is_lazy_db(&t.expr),
            // `lazy_db.expect(...)` on a `Result<LazyDb, E>` (Codex review,
            // PR #2762, round 6).
            Expr::MethodCall(mc) => {
                RESULT_UNWRAP_METHODS.contains(&mc.method.to_string().as_str())
                    && self.expr_is_lazy_db(&mc.receiver)
            }
            // Every arm of a value-producing `if`/`match` has one type, so
            // one `LazyDb` arm makes them all `LazyDb` (PR #2762, round 5).
            Expr::If(i) => {
                self.block_tail_is_lazy_db(&i.then_branch)
                    || i.else_branch
                        .as_ref()
                        .is_some_and(|(_, e)| self.expr_is_lazy_db(e))
            }
            Expr::Match(m) => m.arms.iter().any(|arm| self.expr_is_lazy_db(&arm.body)),
            Expr::Loop(_) | Expr::Block(syn::ExprBlock { label: Some(_), .. }) => {
                break_results(expr)
                    .into_iter()
                    .any(|v| self.expr_is_lazy_db(v))
            }
            Expr::Block(b) => self.block_tail_is_lazy_db(&b.block),
            Expr::Unsafe(u) => self.block_tail_is_lazy_db(&u.block),
            _ => false,
        }
    }

    /// Does this expression evaluate to a value that holds handles without
    /// being one? The container rule (#2316):
    ///
    /// * an array, tuple, `vec!` or `Some`/`Ok`/`Err` that holds a handle is a
    ///   carrier; a user struct literal that holds one is a holder
    ///   ([`Self::expr_is_holder`]), which this also accepts;
    /// * on a carrier, a method in `CARRIER_METHODS` gives a carrier
    ///   (`repos.iter()`), one in `ELEMENT_METHODS` gives a handle
    ///   (`repos.remove(0)`), one in `SCALAR_METHODS` gives a plain value
    ///   (`repos.len()`), and any other method is reported;
    /// * an index, a field, a pattern or `?` on a carrier gives a handle (see
    ///   [`Self::expr_is_handle`]).
    pub(super) fn expr_is_carrier(&self, expr: &Expr) -> bool {
        if self.expr_is_nested(expr) {
            return true;
        }
        if let Some(kind) = self.produced(expr) {
            return matches!(kind, Kind::Carrier | Kind::Holder);
        }
        let holds = |e: &Expr| self.holds(e);
        match expr {
            Expr::Path(p) => p.path.get_ident().is_some_and(|i| {
                matches!(self.env.get(&i.to_string()), Kind::Carrier | Kind::Holder)
            }),
            Expr::Reference(r) => self.expr_is_carrier(&r.expr),
            Expr::RawAddr(r) => self.expr_is_carrier(&r.expr),
            Expr::Cast(c) => self.expr_is_carrier(&c.expr),
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => self.expr_is_carrier(&u.expr),
            Expr::Paren(p) => self.expr_is_carrier(&p.expr),
            Expr::Group(g) => self.expr_is_carrier(&g.expr),
            Expr::Array(a) => a.elems.iter().any(holds),
            Expr::Tuple(t) => t.elems.iter().any(holds),
            Expr::Repeat(r) => holds(&r.expr),
            Expr::Struct(s) => {
                !self.expr_is_handle(expr)
                    && (s.fields.iter().any(|f| holds(&f.expr))
                        || s.rest.as_deref().is_some_and(holds))
            }
            Expr::Call(c) => {
                (self.is_container_constructor(c) || self.is_smart_pointer_new(c))
                    && c.args.iter().any(holds)
            }
            Expr::Field(f) => matches!(self.part_kind(f), Some(Kind::Carrier | Kind::Holder)),
            Expr::Macro(m) => self
                .std_vec(&m.mac)
                .is_some_and(|elems| elems.iter().any(holds)),
            Expr::MethodCall(mc) => {
                ((CARRIER_METHODS.contains(&mc.method.to_string().as_str())
                    || self.gives_option_of_part(mc))
                    && !self.maps_away(mc)
                    && self.expr_is_carrier(&mc.receiver))
                    // `ids.iter().map(|_| &repo)` gives handles.
                    || self.callback_result(mc) == Kind::Carrier
                    // `chain` yields the parts of either side.
                    || (mc.method == "chain" && mc.args.iter().any(|a| self.expr_is_carrier(a)))
            }
            Expr::If(i) => {
                block_tail(&i.then_branch).is_some_and(|e| self.expr_is_carrier(e))
                    || i.else_branch
                        .as_ref()
                        .is_some_and(|(_, e)| self.expr_is_carrier(e))
            }
            Expr::Match(m) => m.arms.iter().any(|arm| self.expr_is_carrier(&arm.body)),
            Expr::Loop(_) | Expr::Block(syn::ExprBlock { label: Some(_), .. }) => {
                break_results(expr)
                    .into_iter()
                    .any(|v| self.expr_is_carrier(v))
            }
            Expr::Block(b) => block_tail(&b.block).is_some_and(|e| self.expr_is_carrier(e)),
            Expr::Unsafe(u) => block_tail(&u.block).is_some_and(|e| self.expr_is_carrier(e)),
            _ => false,
        }
    }

    /// Does a block *evaluate to* a handle — i.e. does its tail expression?
    fn block_tail_is_handle(&self, block: &Block) -> bool {
        block_tail(block).is_some_and(|e| self.expr_is_handle(e))
    }

    /// [`Self::block_tail_is_handle`] for a `LazyDb`.
    fn block_tail_is_lazy_db(&self, block: &Block) -> bool {
        block_tail(block).is_some_and(|e| self.expr_is_lazy_db(e))
    }

    /// Is this a method chain whose root is a handle (`repo.aggregate().order()`)?
    /// This keeps a deferred future or a split builder chain a handle. It does
    /// not peel `.await`/`?`: an awaited query's result is rows, not a handle.
    pub(super) fn chain_root_is_handle(&self, expr: &Expr) -> bool {
        match expr {
            Expr::MethodCall(mc) => {
                self.expr_is_handle(&mc.receiver) || self.chain_root_is_handle(&mc.receiver)
            }
            Expr::Paren(p) => self.chain_root_is_handle(&p.expr),
            Expr::Group(g) => self.chain_root_is_handle(&g.expr),
            _ => false,
        }
    }

    /// Does this expression *carry* a handle into a callee — directly, as a
    /// carrier, or wrapped in a context struct, tuple or slice?
    pub(super) fn expr_carries_handle(&self, expr: &Expr) -> bool {
        // `expr_is_carrier` also covers a nested value. A holder includes a
        // closure that captures a handle (`drive(|| &repo)`).
        if self.expr_is_handle(expr) || self.expr_is_carrier(expr) || self.expr_is_holder(expr) {
            return true;
        }
        match expr {
            Expr::Struct(s) => s.fields.iter().any(|f| self.expr_carries_handle(&f.expr)),
            Expr::Tuple(t) => t.elems.iter().any(|e| self.expr_carries_handle(e)),
            Expr::Array(a) => a.elems.iter().any(|e| self.expr_carries_handle(e)),
            Expr::Call(c) => c.args.iter().any(|a| self.expr_carries_handle(a)),
            Expr::Reference(r) => self.expr_carries_handle(&r.expr),
            Expr::RawAddr(r) => self.expr_carries_handle(&r.expr),
            Expr::Cast(c) => self.expr_carries_handle(&c.expr),
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => {
                self.expr_carries_handle(&u.expr)
            }
            Expr::Paren(p) => self.expr_carries_handle(&p.expr),
            Expr::Group(g) => self.expr_carries_handle(&g.expr),
            // No `Await`/`Try` arms: `expr_is_handle` covers a fresh handle,
            // and a bare name under them is a resolved result.
            _ => false,
        }
    }

    pub(super) fn last_counted(&self) -> String {
        self.ledger
            .last()
            .cloned()
            .unwrap_or_else(|| "a database query".to_string())
    }
}
