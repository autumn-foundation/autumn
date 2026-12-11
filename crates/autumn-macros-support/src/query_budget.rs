//! `#[query_budget(N)]` — a compile-time, per-route database query budget
//! (issue #1667).
//!
//! Autumn owns 100% of the query-issuing surface: every statement reaches the
//! database through a `#[repository]` method, a [`preload`] batch, or a
//! diesel-async executor call handed the request's `Db` handle. That ownership
//! is what makes a *static* per-route query count tractable at all — the
//! handle is always named in the handler's signature, so any construct that
//! can issue a query either names it or is reachable from something that does.
//!
//! This module turns that ownership into a build-time gate. It walks the
//! annotated function's AST and computes a conservative upper bound on the
//! number of queries any statically reachable path can issue:
//!
//! * straight-line statements **sum**,
//! * `if` / `match` arms take the **maximum** (the worst reachable path),
//! * a path that leaves early (`return`, `break`, `continue`) does **not**
//!   include the cost of the code it skips ([`Flow`]),
//! * a loop whose body issues a query is **unbounded** unless the iterable has
//!   a literal, compile-time bound — this is the classic N+1,
//! * anything the analysis cannot read (a helper or associated function handed
//!   the handle, a macro body mentioning it, a closure that may run per
//!   element) is **reported**, never silently skipped.
//!
//! Three escape hatches keep legitimately dynamic code compiling:
//! `#[query_budget(unbounded, reason = ...)]` on the handler, and
//! `#[query_cost(N)]` / `#[query_exempt(reason = ...)]` on a statement.
//!
//! A scoped [`Env`] follows each handle through every binding, branch, exit
//! and container ([`Kind`]).
//!
//! See `docs/guide/query-budgets.md` for the user-facing guide.
//!
//! [`Flow`]: cost::Flow
//! [`Env`]: env::Env
//! [`Kind`]: env::Kind

mod analyzer;
mod annotation;
mod args;
mod attrs;
mod bindings;
mod blocks;
mod calls;
mod cost;
mod env;
mod expand;
mod exprs;
mod handles;
mod helpers;
mod holds;
mod probe;
mod scopes;
mod shape;
mod std_paths;
mod strip;
mod surface;
mod types;

pub use self::expand::query_budget_macro;
#[cfg(test)]
mod tests;
