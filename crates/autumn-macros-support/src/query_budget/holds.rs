//! Analyzer: what an expression holds.

use syn::visit::Visit;
use syn::{Expr, ExprCall, ExprMethodCall, Type};

use super::analyzer::Analyzer;
use super::attrs::{STORE_METHODS, UNWRAP_METHODS};
use super::env::Kind;
use super::helpers::{
    block_tail, break_results, call_path_name, is_container_constructor_path, is_handle_builder,
    is_smart_pointer_new_path, member_is_db_accessor, path_ident, peel_parens, peel_refs,
    place_root, std_arities, vec_elems, wrapper_root,
};
use super::shape::{Shape, shape_named, type_shape};
use super::std_paths::{branch_tails, shadows, std_owner, std_prefix};
use super::surface::{
    CALLBACK_METHODS, DB_ACCESSORS, DIRECT_CALLBACKS, EXECUTORS, FLATTENING_CALLBACKS,
    HANDLE_ACCESSORS, HANDLE_TRANSITIONS, SAFE_FREE_FNS, SAME_TYPE_METHODS, SCALAR_METHODS,
    WRAPPING_CALLBACKS,
};

impl Analyzer {
    // ── What an expression holds ─────────────────────────────────────

    /// What `expr` evaluates to.
    pub(super) fn value_of(&self, expr: &Expr) -> Kind {
        // Std `drop` gives `()`. A value from a bare `drop` that took a
        // handle may be a module-level function's (`let pending =
        // drop(repo);`). One under a `std` or `core` path is std.
        if let Expr::Call(c) = peel_parens(expr)
            && self.is_std_free_fn(c)
        {
            let rooted = matches!(&*c.func, Expr::Path(p) if p.path.segments.len() > 1
                && p.path.segments.first().is_some_and(|s| s.ident == "std" || s.ident == "core"));
            if rooted {
                return Kind::Plain;
            }
            if c.args.iter().any(|a| self.expr_carries_handle(a)) {
                return Kind::Holder;
            }
        }
        if self.expr_is_nested(expr) {
            Kind::Nested
        } else if self.expr_is_lazy_db(expr) {
            Kind::LazyDb
        } else if self.expr_is_handle(expr) || self.chain_root_is_handle(expr) {
            Kind::Handle
        } else if self.expr_is_holder(expr) {
            Kind::Holder
        } else if self.expr_is_carrier(expr) {
            Kind::Carrier
        } else {
            Kind::Plain
        }
    }

    /// Does `e`, as a part of a container, hold a handle? A query future
    /// does not count: it was paid for where it was built, and a future runs
    /// at most one query.
    pub(super) fn holds(&self, e: &Expr) -> bool {
        !self.is_counted_query_future(e) && self.value_of(e) != Kind::Plain
    }

    /// Is `e` a query future that `method_chain` counts where it is built:
    /// `repo.recent(10)`?
    pub(super) fn is_counted_query_future(&self, e: &Expr) -> bool {
        let Expr::MethodCall(mc) = e else {
            return false;
        };
        let last = mc.method.to_string();
        self.chain_root_is_handle(e)
            && !self.method_is_handle(mc)
            && !is_handle_builder(&last)
            && !HANDLE_TRANSITIONS.contains(&last.as_str())
    }

    /// The shape of an `if`, `match` or block whose tails all have it.
    fn tails_shape(&self, e: &Expr) -> Option<Shape> {
        let tails = branch_tails(e)?;
        let first = self.shape_of(tails.first()?)?;
        tails
            .iter()
            .all(|t| self.shape_of(t) == Some(first))
            .then_some(first)
    }

    /// The container shape of `e`, when it is known.
    pub(super) fn shape_of(&self, e: &Expr) -> Option<Shape> {
        match e {
            Expr::Path(p)
                if p.path.is_ident("None") && self.env.binding("None").shape.is_none() =>
            {
                Some(Shape::Opt)
            }
            Expr::Path(_) => path_ident(e).and_then(|name| self.env.binding(&name).shape),
            // `self.db`, `state.conn`: a connection accessor.
            Expr::Field(f) if member_is_db_accessor(&f.member) => Some(Shape::Db),
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => self.shape_of(&u.expr),
            // `res?` on a `Result<Db, E>` gives a `Db`.
            Expr::Try(t) => self
                .shape_of(&t.expr)
                .filter(|s| *s == Shape::Db)
                .or_else(|| self.inner_shape(&t.expr)),
            Expr::Await(a) => self.shape_of(&a.base).filter(|s| *s == Shape::Db),
            Expr::Reference(r) => self.shape_of(&r.expr),
            Expr::Paren(p) => self.shape_of(&p.expr),
            Expr::Group(g) => self.shape_of(&g.expr),
            Expr::Array(_) | Expr::Repeat(_) => Some(Shape::Array),
            Expr::Tuple(_) => Some(Shape::Tuple),
            Expr::If(_) | Expr::Match(_) | Expr::Block(_) => self.tails_shape(e),
            // A comparison, `&&`, `||`, `!` or a `bool` literal.
            Expr::Binary(b)
                if matches!(
                    b.op,
                    syn::BinOp::Eq(_)
                        | syn::BinOp::Ne(_)
                        | syn::BinOp::Lt(_)
                        | syn::BinOp::Le(_)
                        | syn::BinOp::Gt(_)
                        | syn::BinOp::Ge(_)
                        | syn::BinOp::And(_)
                        | syn::BinOp::Or(_)
                ) =>
            {
                Some(Shape::Bool)
            }
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Not(_)) => Some(Shape::Bool),
            Expr::Lit(l) if matches!(l.lit, syn::Lit::Bool(_)) => Some(Shape::Bool),
            Expr::Macro(m) => self.std_vec(&m.mac).map(|_| Shape::Vec),
            Expr::Call(c) if self.is_smart_pointer_new(c) => {
                c.args.first().and_then(|a| self.shape_of(a))
            }
            // `use custom::Item as Some;`: an application item has no std
            // shape.
            Expr::Call(c) if self.call_head_shadowed(c) => None,
            Expr::Call(c) => match call_path_name(c).as_deref() {
                Some("Some") if matches!(c.args.first(), Some(Expr::Reference(_))) => {
                    Some(Shape::OptRef)
                }
                Some("Some") => Some(Shape::Opt),
                Some("Ok" | "Err") => Some(Shape::Res),
                // `Vec::new()`, `HashMap::with_capacity(n)`. Not
                // `custom::Vec::new()`.
                Some("new" | "with_capacity" | "default") => match &*c.func {
                    Expr::Path(p) if std_owner(&p.path) => p
                        .path
                        .segments
                        .iter()
                        .rev()
                        .nth(1)
                        .and_then(|s| shape_named(&s.ident.to_string())),
                    _ => None,
                },
                _ => None,
            },
            Expr::MethodCall(mc) => {
                let method = mc.method.to_string();
                // `state.db()`, `ctx.conn().await?`, `lazy.checkout().await?`: a
                // connection.
                if DB_ACCESSORS.contains(&method.as_str())
                    || (method == "checkout" && self.expr_is_lazy_db(&mc.receiver))
                {
                    return Some(Shape::Db);
                }
                // `try_for_each(|_| Err(&repo))` gives what its callback gives.
                if matches!(method.as_str(), "try_for_each" | "try_fold") {
                    let tail = match mc.args.last()? {
                        Expr::Closure(c) => match &*c.body {
                            Expr::Block(b) => block_tail(&b.block)?,
                            body => body,
                        },
                        _ => return None,
                    };
                    return self.shape_of(tail);
                }
                // `maybe.unwrap()` on an `Option<Db>` gives a `Db`.
                if UNWRAP_METHODS.contains(&method.as_str())
                    && matches!(
                        self.shape_of(&mc.receiver),
                        Some(Shape::Opt | Shape::OptRef | Shape::Res)
                    )
                {
                    return self.inner_shape(&mc.receiver);
                }
                if method == "collect" {
                    // `collect::<Vec<_>>()` names its shape.
                    return mc.turbofish.as_ref().and_then(|t| {
                        t.args.iter().find_map(|arg| match arg {
                            syn::GenericArgument::Type(ty) if !self.type_is_shadowed(ty) => {
                                type_shape(ty)
                            }
                            _ => None,
                        })
                    });
                }
                self.shape_of(&mc.receiver)?.after(&method)
            }
            _ => None,
        }
    }

    /// The shape of a part of the named wrapper `e`, when it is known.
    fn inner_shape(&self, e: &Expr) -> Option<Shape> {
        self.env.binding(&wrapper_root(e)?).inner
    }

    /// Is `e` the plain result of a known container method on a receiver
    /// that holds handles (`repos.push(repo)`, `repos.len()`), or a name
    /// bound to one? A std method of this kind gives no future.
    pub(super) fn is_container_result(&self, e: &Expr) -> bool {
        match peel_parens(e) {
            Expr::MethodCall(mc) => {
                self.known_container_method(&mc.receiver, &mc.method.to_string(), mc.args.len())
                    && self.value_of(&mc.receiver) != Kind::Plain
                    && self.value_of(e) == Kind::Plain
            }
            other => path_ident(other).is_some_and(|name| self.env.binding(&name).container_result),
        }
    }

    /// Is `method`, called with `args` arguments, a known method of the
    /// standard container `receiver`? Not on a user value or a nested
    /// container: their methods are the user's. Not with an argument count
    /// the standard method does not take: `repos.push()` is a trait method.
    /// Not a method that borrows `receiver`, and not on `&receiver`: a trait
    /// method may run in its place (see [`CONTAINER_SELF_METHODS`]).
    ///
    /// [`CONTAINER_SELF_METHODS`]: super::surface::CONTAINER_SELF_METHODS
    pub(super) fn known_container_method(
        &self,
        receiver: &Expr,
        method: &str,
        args: usize,
    ) -> bool {
        !self.expr_is_holder(receiver)
            && !self.expr_is_nested(receiver)
            && !matches!(peel_parens(receiver), Expr::Reference(_))
            && self.shape_of(receiver).is_some_and(|shape| {
                shape.has(method)
                    && shape.takes_self(method)
                    && std_arities(shape, method).contains(&args)
            })
    }

    /// `receiver.method(arg)` may store `arg` in `receiver`. When an argument
    /// holds a handle, the name at the root of `receiver` now holds it too.
    pub(super) fn store_into(&mut self, receiver: &Expr, method: &str, args: &[&Expr]) {
        // An opaque value stored into a container with a floor has the
        // element type: `repos.push(make_repo())` into a `Vec<PgPostRepository>`.
        if STORE_METHODS.contains(&method)
            && args.iter().any(|a| self.is_opaque_value(a))
            && let Some(root) = place_root(receiver)
            && let Some(floor) = self.env.binding(&root).declared
            && floor.kind != Kind::Plain
        {
            self.raise(root, floor.kind);
        }
        // An executor uses the connection for one query and gives it back.
        // A known container method stores only if it is a store method.
        if EXECUTORS.contains(&method)
            || (self.known_container_method(receiver, method, args.len())
                && !STORE_METHODS.contains(&method))
        {
            return;
        }
        // A callback stores what it returns: `slot.get_or_insert_with(|| …)`.
        let held = args
            .iter()
            .map(|a| match a {
                // A std callback method gives its callback's result back.
                Expr::Closure(_)
                    if CALLBACK_METHODS.contains(&method) && !STORE_METHODS.contains(&method) =>
                {
                    Kind::Plain
                }
                Expr::Closure(_) => self.closure_output(a, Kind::Plain),
                // A query future was paid for where it was built.
                _ if self.is_counted_query_future(a) => Kind::Plain,
                _ => self.value_of(a),
            })
            .max()
            .unwrap_or(Kind::Plain);
        if held == Kind::Plain {
            return;
        }
        // `slots.entry(k).or_insert(repo)`: a store through a borrow is a
        // store into what it borrows, at an unknown depth.
        let Some(root) = place_root(receiver) else {
            for target in self.referents_of(receiver) {
                self.raise(target, Kind::Nested);
            }
            return;
        };
        // `append` and `extend` add the parts of a sequence, an `Option` or a
        // set, not the container. A map's parts are tuples.
        let flat = matches!(method, "append" | "extend")
            && args.iter().all(|a| {
                self.value_of(a) != Kind::Carrier
                    || !matches!(
                        self.shape_of(a),
                        None | Some(Shape::Map | Shape::SortedMap | Shape::Tuple)
                    )
            });
        let kind = match held {
            Kind::Handle | Kind::LazyDb if STORE_METHODS.contains(&method) => Kind::Carrier,
            Kind::Carrier if flat => Kind::Carrier,
            Kind::Handle | Kind::LazyDb => Kind::Holder,
            _ => Kind::Nested,
        };
        // A store into a part (`lists[0].push(repo)`) puts the handle one
        // layer down: the root holds it at an unknown depth.
        let kind = if matches!(peel_refs(receiver), Expr::Path(_)) {
            kind
        } else {
            Kind::Nested
        };
        self.raise(root, kind);
    }

    /// `root` now holds at least `kind`. A store through `slot = &mut repos`
    /// is a store into `repos` too.
    pub(super) fn raise(&mut self, root: String, kind: Kind) {
        // A place an alias borrows only a part of (`&mut slots[0]`) holds
        // the value one layer down.
        let whole = self.env.binding(&root).whole;
        for (i, name) in self.alias_targets(root).into_iter().enumerate() {
            let held = if i == 0 || whole { kind } else { Kind::Nested };
            self.raise_one(name, held);
        }
    }

    /// Raise `name` alone to hold at least `kind`.
    pub(super) fn raise_one(&mut self, name: String, kind: Kind) {
        let mut binding = self.env.binding(&name);
        if kind > binding.kind {
            binding.kind = kind;
            binding.parts = None;
            if kind != Kind::Carrier {
                binding.shape = None;
            }
            self.env.assign(name, binding);
        }
    }

    /// Does `e` hold handles at an unknown depth ([`Kind::Nested`])? A
    /// container of containers or of user values, or any part of one.
    pub(super) fn expr_is_nested(&self, e: &Expr) -> bool {
        if let Some(kind) = self.produced(e) {
            return kind == Kind::Nested;
        }
        let container = |e: &Expr| {
            !self.is_counted_query_future(e)
                && matches!(
                    self.value_of(e),
                    Kind::Carrier | Kind::Holder | Kind::Nested
                )
        };
        match e {
            // `try { repo }` wraps its tail in a type the macro cannot see:
            // a value that holds anything is read as nested.
            Expr::TryBlock(t) => {
                block_tail(&t.block).is_some_and(|tail| self.value_of(tail) != Kind::Plain)
            }
            // `repo..`: a range holds its ends.
            Expr::Range(r) => [&r.start, &r.end]
                .into_iter()
                .flatten()
                .any(|end| self.value_of(end) != Kind::Plain),
            Expr::Path(_) => path_ident(e).is_some_and(|name| self.env.get(&name) == Kind::Nested),
            Expr::Reference(r) => self.expr_is_nested(&r.expr),
            Expr::RawAddr(r) => self.expr_is_nested(&r.expr),
            Expr::Cast(c) => self.expr_is_nested(&c.expr),
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => self.expr_is_nested(&u.expr),
            Expr::Paren(p) => self.expr_is_nested(&p.expr),
            Expr::Group(g) => self.expr_is_nested(&g.expr),
            // A part of a user value with no recorded parts may itself be a
            // container.
            Expr::Field(f) => self.part_kind(f).map_or_else(
                || self.expr_is_nested(&f.base) || self.expr_is_holder(&f.base),
                |k| k == Kind::Nested,
            ),
            Expr::Index(i) => self.expr_is_nested(&i.expr) || self.expr_is_holder(&i.expr),
            Expr::Try(t) => self.expr_is_nested(&t.expr) || self.expr_is_holder(&t.expr),
            // Any part of a nested value, the result of a user method on a
            // holder, or a mapping whose closure gives containers or user
            // values (`map(|r| Ctx { repo: r })`): its shape is not known.
            Expr::MethodCall(mc) => {
                let method = mc.method.to_string();
                // A scalar name gives a plain value only on a std container:
                // a user's `ctx.clear()` may return anything.
                !(SCALAR_METHODS.contains(&method.as_str())
                    && self.known_container_method(&mc.receiver, &method, mc.args.len()))
                    && ((self.expr_is_nested(&mc.receiver) && !self.maps_away(mc))
                        // `repos.chunks(2)` yields slices of handles.
                        || (matches!(method.as_str(), "chunks" | "windows")
                            && self.expr_is_carrier(&mc.receiver))
                        // `zip` yields tuples, with handles on either side.
                        || (method == "zip"
                            && (self.holds(&mc.receiver) || mc.args.iter().any(|a| self.holds(a))))
                        || (method == "chain" && mc.args.iter().any(|a| self.expr_is_nested(a)))
                        // `enumerate` and a map's iterators yield tuples.
                        || (method == "enumerate" && self.holds(&mc.receiver))
                        // `repos.into_repo()`: an unknown method on a
                        // container may give any part of it.
                        || (self.expr_is_carrier(&mc.receiver)
                            && !self.known_container_method(&mc.receiver, &method, mc.args.len()))
                        || (matches!(method.as_str(), "iter" | "iter_mut" | "into_iter" | "drain")
                            && matches!(
                                self.shape_of(&mc.receiver),
                                Some(Shape::Map | Shape::SortedMap)
                            )
                            && self.holds(&mc.receiver))
                        || (self.expr_is_holder(&mc.receiver)
                            && !SAME_TYPE_METHODS.contains(&method.as_str())
                            && !HANDLE_ACCESSORS.contains(&method.as_str()))
                        || self.callback_result(mc) == Kind::Nested)
            }
            Expr::Array(a) => a.elems.iter().any(container),
            Expr::Tuple(t) => t.elems.iter().any(container),
            Expr::Repeat(r) => container(&r.expr),
            Expr::Call(c) => {
                ((self.is_container_constructor(c) || self.is_smart_pointer_new(c))
                    && c.args.iter().any(container))
                    // `make()`, where `make` is a closure that holds a handle.
                    || path_ident(&c.func).is_some_and(|name| self.env.get(&name) != Kind::Plain)
            }
            Expr::Macro(m) => self
                .std_vec(&m.mac)
                .is_some_and(|elems| elems.iter().any(container)),
            Expr::If(i) => {
                block_tail(&i.then_branch).is_some_and(|e| self.expr_is_nested(e))
                    || i.else_branch
                        .as_ref()
                        .is_some_and(|(_, e)| self.expr_is_nested(e))
            }
            Expr::Match(m) => m.arms.iter().any(|arm| self.expr_is_nested(&arm.body)),
            Expr::Loop(_) | Expr::Block(syn::ExprBlock { label: Some(_), .. }) => {
                break_results(e).into_iter().any(|v| self.expr_is_nested(v))
            }
            Expr::Block(b) => block_tail(&b.block).is_some_and(|e| self.expr_is_nested(e)),
            Expr::Unsafe(u) => block_tail(&u.block).is_some_and(|e| self.expr_is_nested(e)),
            _ => false,
        }
    }

    /// What a fold's accumulator holds: the seed, then what the closure
    /// returns when it gets the accumulator and an `element`. `None` for
    /// any other method.
    pub(super) fn fold_acc(&self, method: &ExprMethodCall, element: Kind) -> Option<Kind> {
        if !matches!(
            method.method.to_string().as_str(),
            "fold" | "try_fold" | "rfold" | "try_rfold" | "scan"
        ) {
            return None;
        }
        let mut acc = method
            .args
            .iter()
            .filter(|a| !matches!(a, Expr::Closure(_)))
            .map(|a| self.value_of(a))
            .fold(Kind::Plain, Kind::max);
        loop {
            let out = method.args.last().map_or(Kind::Plain, |f| match f {
                Expr::Closure(c) => self.closure_value(c, &[acc, element], element, false),
                _ => Kind::Plain,
            });
            if out <= acc {
                return Some(acc);
            }
            acc = acc.max(out);
        }
    }

    /// What a callback method's result holds, from what its callback
    /// returns and its other arguments hold. Plain for any other method.
    pub(super) fn callback_result(&self, mc: &ExprMethodCall) -> Kind {
        let method = mc.method.to_string();
        let flattens = FLATTENING_CALLBACKS.contains(&method.as_str());
        let wraps = flattens || WRAPPING_CALLBACKS.contains(&method.as_str());
        if !wraps && !DIRECT_CALLBACKS.contains(&method.as_str()) {
            return Kind::Plain;
        }
        let param = match self.value_of(&mc.receiver) {
            Kind::Plain => Kind::Plain,
            kind => kind.element(),
        };
        // A fold gives its accumulator. `scan` yields what its closure
        // returns.
        if method != "scan"
            && let Some(acc) = self.fold_acc(mc, param)
        {
            return acc;
        }
        let out = mc
            .args
            .iter()
            .enumerate()
            .map(|(i, a)| match a {
                Expr::Closure(_) => self.closure_output(a, self.side_param(mc, i).unwrap_or(param)),
                _ => self.value_of(a),
            })
            .max()
            .unwrap_or(Kind::Plain);
        // A flattening adapter yields the parts of each output.
        let out = if flattens { out.element() } else { out };
        match out {
            Kind::Handle | Kind::LazyDb if wraps => Kind::Carrier,
            Kind::Carrier | Kind::Holder if wraps => Kind::Nested,
            kind => kind,
        }
    }

    /// What the closure `f` returns when its parameters hold `param`. It is
    /// read in a copy of the bindings. Plain when `f` is not a closure.
    pub(super) fn closure_output(&self, f: &Expr, param: Kind) -> Kind {
        let Expr::Closure(closure) = f else {
            return Kind::Plain;
        };
        self.closure_value(closure, &[], param, false)
    }

    /// A copy of the analysis that reads a body. Its own record of closed
    /// scopes keeps the body's handle parameters out of the real one.
    /// Is `name` defined or imported by the handler body?
    pub(super) fn is_shadowed<T>(&self, node: &T, name: &str) -> bool {
        shadows(self.shadowed_at(node), name)
    }

    /// The names in scope at `node`: its own block and the blocks around
    /// it.
    pub(super) fn shadowed_at<T>(&self, node: &T) -> &[String] {
        self.scopes
            .get(&std::ptr::from_ref(node).addr())
            .map_or(&self.shadowed, |names| names)
    }

    /// Does the handler body define or import the first name of `call`'s
    /// path: `use custom::Item as Some;`, `use custom::Arc;`?
    fn call_head_shadowed(&self, call: &ExprCall) -> bool {
        let Expr::Path(path) = &*call.func else {
            return false;
        };
        self.head_shadowed(call, &path.path)
    }

    /// Does the body define or import the first name of `path`, at `node`?
    /// Only the first name resolves in the body: `mem` in `mem::drop` after
    /// `use custom as mem;`.
    pub(super) fn head_shadowed<T>(&self, node: &T, path: &syn::Path) -> bool {
        path.segments
            .first()
            .is_some_and(|s| self.is_shadowed(node, &s.ident.to_string()))
    }

    /// A std `Some`, `Ok` or `Err` call that the body does not shadow.
    pub(super) fn is_container_constructor(&self, call: &ExprCall) -> bool {
        is_container_constructor_path(call) && !self.call_head_shadowed(call)
    }

    /// A std smart pointer's `new` that the body does not shadow.
    pub(super) fn is_smart_pointer_new(&self, call: &ExprCall) -> bool {
        is_smart_pointer_new_path(call) && !self.call_head_shadowed(call)
    }

    /// Does `ty` name an item that the handler body defines or imports?
    pub(super) fn type_is_shadowed(&self, ty: &Type) -> bool {
        struct Names<'s>(&'s [String], bool);
        impl<'a> Visit<'a> for Names<'_> {
            fn visit_path_segment(&mut self, s: &'a syn::PathSegment) {
                self.1 |= shadows(self.0, &s.ident.to_string());
                syn::visit::visit_path_segment(self, s);
            }
        }
        let shadowed = self.shadowed_at(ty);
        if shadowed.is_empty() {
            return false;
        }
        let mut names = Names(shadowed, false);
        names.visit_type(ty);
        names.1
    }

    /// The elements of a std `vec!`: bare or under a std path, and not
    /// defined by the handler body.
    pub(super) fn std_vec(&self, mac: &syn::Macro) -> Option<Vec<Expr>> {
        (std_prefix(&mac.path) && !self.head_shadowed(mac, &mac.path))
            .then(|| vec_elems(mac))
            .flatten()
    }

    /// Is `call` the std `drop` (`drop`, `std::mem::drop`), not one the
    /// handler body defines?
    pub(super) fn is_std_free_fn(&self, call: &ExprCall) -> bool {
        let Expr::Path(path) = &*call.func else {
            return false;
        };
        call_path_name(call)
            .is_some_and(|n| SAFE_FREE_FNS.contains(&n.as_str()) && !self.call_head_shadowed(call))
            && std_prefix(&path.path)
    }
}
