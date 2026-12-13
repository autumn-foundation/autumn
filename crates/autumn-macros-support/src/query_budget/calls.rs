//! Analyzer: method chains, calls and macros.

use syn::spanned::Spanned;
use syn::{Expr, ExprCall, ExprMethodCall};

use super::analyzer::Analyzer;
use super::attrs::DECLARE_HINT;
use super::cost::{Cost, Flow};
use super::env::Kind;
use super::expand::ClosureRuns;
use super::helpers::{
    call_path_name, chain_parts, count_associations, is_handle_builder, is_handle_constructor,
    place_root, tokens_contain_await,
};
use super::shape::Shape;
use super::std_paths::std_prefix;
use super::surface::{
    AT_MOST_ONCE_CLOSURE_METHODS, CALLBACK_METHODS, EXECUTORS, HANDLE_TRANSITIONS, INERT_MACROS,
    TRANSACTION_FREE_FNS, TRANSACTION_METHODS, UNBOUNDED_METHODS,
};
use super::types::tokens_mention_any;

impl Analyzer {
    /// Analyse a `recv.a().b().c()` chain as one unit: in autumn a chain rooted
    /// at a handle is *one* query, however many builder methods it carries.
    pub(super) fn method_chain(&mut self, outermost: &ExprMethodCall, awaited: bool) -> Flow {
        // The root and the arguments run first. A `return` or `?` in them
        // leaves before the chain runs.
        let (root, methods) = chain_parts(outermost);
        let pre = self.expr(root).then(self.chain_args(&methods));
        let cost = pre.fall.clone().unwrap_or(Cost::ZERO);
        let cost = self.chain_cost(outermost, awaited, cost);
        pre.with_fall(cost)
    }

    /// What a chain costs after its root and arguments ran (`cost`).
    fn chain_cost(&mut self, outermost: &ExprMethodCall, awaited: bool, mut cost: Cost) -> Cost {
        let (root, methods) = chain_parts(outermost);
        // Where the handle enters the chain: the root itself, or the first
        // method that yields one (`app.db()…`, `slot.unwrap()…`). Methods
        // before it are ordinary; methods after it act on a handle.
        let handle_from = if self.expr_is_handle(root) {
            Some(0)
        } else {
            methods
                .iter()
                .position(|m| self.method_is_handle(m))
                .map(|i| i + 1)
        };

        if matches!(cost, Cost::Unbounded(_)) {
            return cost;
        }
        if let Some(opaque) = self.opaque_container_method(&methods) {
            return opaque;
        }

        if let Some(from) = handle_from {
            let on_handle = &methods[from.min(methods.len())..];
            if let Some(walker) = on_handle
                .iter()
                .find(|m| UNBOUNDED_METHODS.contains(&m.method.to_string().as_str()))
            {
                return Cost::unbounded(
                    walker.span(),
                    format!(
                        "`{}` walks the whole table through a keyset cursor, so it issues one \
                         query per batch — a count that depends on the table's size, not on the \
                         code",
                        walker.method
                    ),
                    DECLARE_HINT,
                );
            }
            if let Some(preload) = on_handle.iter().find(|m| m.method == "preload") {
                cost = cost.then(self.preload_cost(preload));
                // A finder ahead of the preload is its own query:
                // `repo.recent_page(1).preload(rows, spec)` is 1 + N, not N.
                if on_handle
                    .iter()
                    .any(|m| m.method != "preload" && !is_handle_builder(&m.method.to_string()))
                {
                    cost = cost.then(self.count("finder ahead of `preload`"));
                }
                return cost;
            }
            // The chain is counted where it is *built*, not where it is
            // awaited: `let fut = repo.find_all();` still costs a query, and
            // collecting such futures to `join_all` later is still an N+1.
            let Some(last) = on_handle.last().map(|m| m.method.to_string()) else {
                return cost;
            };
            // `LazyDb::checkout` hands over a connection and costs nothing,
            // awaited or not. Only on a known `LazyDb`: a repository's own
            // `checkout` may be a real query (Codex review, PR #2762).
            // Only `checkout` called on the `LazyDb` itself: `lazy.wrap()` may
            // give a user type with its own `checkout`.
            let receiver = on_handle.last().map(|m| &*m.receiver);
            if HANDLE_TRANSITIONS.contains(&last.as_str())
                && receiver.is_some_and(|r| self.expr_is_lazy_db(r))
            {
                return cost;
            }
            // A builder name refines the *next* query rather than issuing one —
            // unless the chain is awaited here, in which case the terminal call
            // really did run (a user finder may share a builder's name).
            if is_handle_builder(&last) && !awaited {
                return cost;
            }
            return cost.then(self.count(&last));
        }

        // Not rooted at a handle: a diesel executor call is the round trip.
        for method in &methods {
            // `repos.push(repo)`: a known container method stores the handle.
            if self.known_container_method(
                &method.receiver,
                &method.method.to_string(),
                method.args.len(),
            ) {
                continue;
            }
            let is_executor = EXECUTORS.contains(&method.method.to_string().as_str());
            let takes_handle = method.args.iter().any(|a| self.expr_carries_handle(a));
            // A diesel executor is handed the connection
            // (`query.load(&mut conn)`). Without it, `store.load(id)` is an
            // ordinary async API (#1667 review, round three).
            if is_executor && takes_handle {
                let name = method.method.to_string();
                cost = cost.then(self.count(&name));
            } else if takes_handle && !is_executor {
                return Cost::unbounded(
                    method.span(),
                    format!(
                        "`{}` is handed the database handle, and what it does with it is another \
                         function's business",
                        method.method
                    ),
                    DECLARE_HINT,
                );
            }
        }
        cost
    }

    /// An unknown method on a container of handles (an extension-trait
    /// `repos.refresh_all()`), or any method on a user struct that holds one,
    /// may query through them.
    fn opaque_container_method(&self, methods: &[&ExprMethodCall]) -> Option<Cost> {
        // A handle in an `Option` or a `Result` (`Result<LazyDb, E>`) has only
        // their methods: any other comes from an extension trait.
        let unknown = methods.iter().find(|m| {
            (self.expr_is_carrier(&m.receiver)
                || (self.expr_is_handle(&m.receiver)
                    && matches!(
                        self.shape_of(&m.receiver),
                        Some(Shape::Opt | Shape::OptRef | Shape::Res)
                    )))
                && !self.known_container_method(&m.receiver, &m.method.to_string(), m.args.len())
        })?;
        Some(Cost::unbounded(
            unknown.span(),
            format!(
                "`{}` is called on a container of database handles, and what it does with them \
                 is another function's business",
                unknown.method
            ),
            DECLARE_HINT,
        ))
    }

    /// One method call's arguments. A transaction runs its closure once and
    /// hands it a connection. An `Option`/`Result` combinator runs its
    /// closure at most once. Any other closure may run once per element.
    /// Run the arguments of each method in a chain. They run regardless of
    /// what the chain does with them. Each store reads its own arguments
    /// right after they ran, before a later method's arguments run:
    /// `dest.push({ source.push(repo); … })`.
    fn chain_args(&mut self, methods: &[&ExprMethodCall]) -> Flow {
        let mut cost = Flow::ZERO;
        let mut reads = Vec::new();
        for (i, method) in methods.iter().enumerate() {
            if !method.args.is_empty() {
                reads.push(self.env.clone());
            }
            let mut args = self.method_args(method);
            // `ctx.refresh_all().get(return …)`: the methods before this one
            // ran before an argument left early.
            if i > 0 && (args.ret.is_some() || !args.exits.is_empty()) {
                let ran = self.probe().chain_cost(methods[i - 1], false, Cost::ZERO);
                args = args.charge_exits(&ran);
            }
            cost = cost.then(args);
            let args: Vec<&Expr> = method.args.iter().collect();
            self.store_into(&method.receiver, &method.method.to_string(), &args);
        }
        self.keep_reads(reads);
        cost
    }

    fn method_args(&mut self, method: &ExprMethodCall) -> Flow {
        let name = method.method.to_string();
        // A user type may have a method with a transaction name that calls
        // its closure many times, so the receiver must be a handle.
        let is_transaction =
            TRANSACTION_METHODS.contains(&name.as_str()) && self.is_connection(&method.receiver);
        // Only an `Option` or a `Result` is known to call its closure at most
        // once; a user type's `unwrap_or_else` may call it many times.
        let runs_once = is_transaction
            || (AT_MOST_ONCE_CLOSURE_METHODS.contains(&name.as_str())
                && matches!(
                    self.shape_of(&method.receiver),
                    Some(Shape::Opt | Shape::OptRef | Shape::Res)
                ))
            // `bool::then` runs its closure at most once.
            || (name == "then" && self.shape_of(&method.receiver) == Some(Shape::Bool));
        // A closure handed to a method on a carrier takes its elements:
        // `repos.iter().for_each(|r| …)`.
        let param = if is_transaction {
            Kind::Handle
        } else if self.expr_is_nested(&method.receiver) || self.expr_is_holder(&method.receiver) {
            Kind::Nested
        } else if self.expr_is_carrier(&method.receiver) {
            Kind::Handle
        } else if TRANSACTION_METHODS.contains(&name.as_str())
            && self.expr_is_handle(&method.receiver)
        {
            // `repo.tx(|conn| …)` on a repository may hand its callback a
            // connection, maybe many times.
            Kind::Handle
        } else {
            Kind::Plain
        };
        // A fold's closure also gets its accumulator, first.
        let (param, fold_params) = self.fold_acc(method, param).map_or_else(
            || (param, Vec::new()),
            |acc| (param.max(acc), vec![acc, param]),
        );
        // A function given by path where a closure would run is opaque.
        // An at-most-once method calls its argument too: `inspect_err(f)`.
        let takes_callback = is_transaction
            || ((CALLBACK_METHODS.contains(&name.as_str())
                || AT_MOST_ONCE_CLOSURE_METHODS.contains(&name.as_str()))
                && self.value_of(&method.receiver) != Kind::Plain);
        // The callback is the last argument: `db.tx_with(opts, |conn| …)`,
        // `opt.map_or(default, f)`. Every argument of `map_or_else` is one.
        let last = method.args.len().saturating_sub(1);
        let every = name == "map_or_else";
        let mut cost = Flow::ZERO;
        // `opt.map_or_else(|| a, |x| b)` on an `Option` or a `Result` runs
        // one of its two callbacks.
        let one_of = every && runs_once && method.args.len() == 2;
        let mut first = None;
        // `slots.iter_mut().for_each(|t| …)`: a parameter borrows into the
        // place the receiver borrows.
        // `slots.retain(|_, slot| …)` on a plain place: into that place.
        let mut borrows = self.referents_of(&method.receiver);
        if borrows.is_empty() {
            borrows.extend(place_root(&method.receiver));
        }
        let mut reads = Vec::new();
        for (i, arg) in method.args.iter().enumerate() {
            if i > 0 {
                reads.push(self.env.clone());
            }
            let callback = takes_callback && (every || i == last);
            let param = self.side_param(method, i).unwrap_or(param);
            self.param_referents.clone_from(&borrows);
            if runs_once {
                self.connection_params = is_transaction;
            }
            if i == last {
                self.closure_params.clone_from(&fold_params);
            }
            let next = self.arg_flow(arg, param, callback, ClosureRuns::at_most_once(runs_once));
            self.closure_params.clear();
            // Only this argument's closure borrows: a named callback never
            // takes the field, so it must not reach a later closure.
            self.param_referents.clear();
            if one_of && i == 0 {
                first = Some(next);
            } else if let Some(other) = first.take() {
                cost = cost.then(other.or_worst(next));
            } else {
                cost = cost.then(next);
            }
        }
        self.keep_reads(reads);
        cost
    }

    /// `.preload(rows, Post::preload().author().tags())` issues one batched
    /// `WHERE ... IN (...)` per association named in the spec.
    fn preload_cost(&mut self, preload: &ExprMethodCall) -> Cost {
        let Some(spec) = preload.args.iter().nth(1) else {
            return Cost::unbounded(
                preload.span(),
                "`preload(...)` was called without an association spec, so its batched queries \
                 cannot be counted",
                DECLARE_HINT,
            );
        };
        let associations = count_associations(spec);
        if associations == 0 {
            return Cost::unbounded(
                spec.span(),
                "the `preload(...)` association spec is not a literal builder chain \
                 (e.g. `Post::preload().author()`), so its batched queries cannot be counted",
                DECLARE_HINT,
            );
        }
        for _ in 0..associations {
            self.ledger.push("`preload` association".to_string());
        }
        Cost::Exact(associations)
    }

    pub(super) fn call(&mut self, call: &ExprCall, awaited: bool) -> Flow {
        let name = call_path_name(call);
        // `scoped_transaction` / `savepoint` run their closure once and hand
        // it a connection.
        // Only with the connection as its first argument: a user function of
        // the same name may call its closure many times.
        let runs_once = name
            .as_deref()
            .is_some_and(|n| TRANSACTION_FREE_FNS.contains(&n))
            && call.args.first().is_some_and(|a| self.is_connection(a));

        // The callee and the arguments run first. A `return` or `?` in them
        // leaves before the call.
        let mut flow = self.expr(&call.func);
        let last = call.args.len().saturating_sub(1);
        let mut reads = Vec::new();
        for (i, arg) in call.args.iter().enumerate() {
            reads.push(self.env.clone());
            let next = if runs_once {
                self.connection_params = true;
                self.arg_flow(arg, Kind::Handle, i == last, ClosureRuns::AtMostOnce)
            } else {
                self.expr(arg)
            };
            flow = flow.then(next);
        }
        self.keep_reads(reads);
        let cost = flow.fall.clone().unwrap_or(Cost::ZERO);
        let cost = self.call_cost(
            call,
            awaited,
            name,
            ClosureRuns::at_most_once(runs_once),
            cost,
        );
        flow.with_fall(cost)
    }

    /// What a call costs after its callee and arguments ran (`cost`).
    fn call_cost(
        &mut self,
        call: &ExprCall,
        awaited: bool,
        name: Option<String>,
        runs: ClosureRuns,
        cost: Cost,
    ) -> Cost {
        // `fill(&mut repos, &repo)` or `fill(slot, &repo)`: a `&mut`
        // argument may receive a handle from another argument, or from a
        // stored closure that captures one. The arguments ran first, so what
        // they hold is known.
        for (i, arg) in call.args.iter().enumerate() {
            let place = match arg {
                Expr::Reference(r) if r.mutability.is_some() => &*r.expr,
                _ if !self.referents_of(arg).is_empty() => arg,
                _ => continue,
            };
            let others: Vec<&Expr> = call
                .args
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .map(|(_, a)| a)
                .chain(std::iter::once(&*call.func))
                .collect();
            self.store_into(place, "", &others);
        }
        // The connection is the callback's, not an escape into opaque code.
        // An unreadable argument already explains itself.
        if runs == ClosureRuns::AtMostOnce || matches!(cost, Cost::Unbounded(_)) {
            return cost;
        }
        // An awaited `drop` is a user `async fn` of that name.
        if !awaited && self.is_std_free_fn(call) {
            return cost;
        }
        // `Some(repo)`, `Ok(db)`, `Arc::new(repo)`, `PgPostRepository(pool)`:
        // these build a value that holds the handle and run no query. Any
        // other uppercase callee may be a user type that runs queries. No
        // std constructor gives a future, so an awaited one is a user
        // `async fn`, which can run queries.
        if !awaited
            && (self.is_container_constructor(call)
                || self.is_smart_pointer_new(call)
                || is_handle_constructor(call))
        {
            return cost;
        }
        // Any other callee is opaque, `Post::published(&mut db)` included:
        // nothing at the call site tells a one-query finder from a helper
        // that loops (#2316).
        if call.args.iter().any(|a| self.expr_carries_handle(a)) {
            let label = name.unwrap_or_else(|| "this call".to_string());
            return Cost::unbounded(
                call.span(),
                format!(
                    "`{label}` is handed the database handle, and what it does with it is \
                     another function's business"
                ),
                DECLARE_HINT,
            );
        }
        cost
    }

    /// A macro's flow. `vec![a, b]` and `vec![a; n]` are read like an array,
    /// so a `return` in an element keeps its path.
    pub(super) fn mac_flow(&mut self, mac: &syn::Macro) -> Flow {
        match self.std_vec(mac) {
            Some(elems) => self.each(elems.iter()),
            None => Flow::cost(self.mac(mac)),
        }
    }

    /// A macro body is an opaque token soup to `syn`. If it so much as names a
    /// handle, the queries it may hide are reported rather than assumed absent.
    fn mac(&self, mac: &syn::Macro) -> Cost {
        if !tokens_mention_any(&mac.tokens, &|name| self.env.is_tracked(name)) {
            return Cost::ZERO;
        }
        let name = mac
            .path
            .segments
            .last()
            .map_or_else(|| "macro".to_string(), |s| s.ident.to_string());
        // An `await` anywhere in the body is a future being driven right here,
        // whatever macro wraps it — checked *before* the allowlist so that
        // `html! { div { (fetch_title(&mut db).await?) } }` is still reported.
        if tokens_contain_await(&mac.tokens) {
            return Self::opaque_macro(mac, &name);
        }
        // A logging, formatting or template macro cannot itself issue a query,
        // however it names the handle: it does not await, and a sync helper it
        // hands the handle to cannot run an async query. Anything else that
        // names a handle is reported (#1667 review, round two).
        // A name the handler body defines, or a `vec!` that is not std, is
        // the user's macro.
        let users = self.is_shadowed(mac, &name)
            || self.head_shadowed(mac, &mac.path)
            || (name == "vec" && !std_prefix(&mac.path));
        if INERT_MACROS.contains(&name.as_str()) && !users {
            return Cost::ZERO;
        }
        Self::opaque_macro(mac, &name)
    }

    /// Report a macro body the analysis cannot read but which names a handle.
    fn opaque_macro(mac: &syn::Macro, name: &str) -> Cost {
        Cost::unbounded(
            mac.span(),
            format!(
                "the `{name}!` macro body names the database handle, and a macro body is opaque \
                 token soup to the analysis"
            ),
            "Move the query out of the macro and into a statement the analysis can read, declare \
             the statement with `#[query_cost(N)]`, or exempt it with \
             `#[query_exempt(reason = ...)]`. See docs/guide/query-budgets.md.",
        )
    }
}
