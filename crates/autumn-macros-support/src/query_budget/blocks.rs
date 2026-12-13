//! Analyzer: blocks and statements.

use std::rc::Rc;
use syn::{Attribute, Block, Local, Stmt};

use super::analyzer::Analyzer;
use super::annotation::Annotation;
use super::attrs::{ATTR_QUERY_COST, ATTR_QUERY_EXEMPT};
use super::cost::Flow;
use super::env::Kind;
use super::helpers::{parse_reason, stmt_expr_attrs};
use super::std_paths::{block_items, item_names};

impl Analyzer {
    // ── Blocks and statements ────────────────────────────────────────

    pub(super) fn block(&mut self, block: &Block) -> Flow {
        // For a node the analysis builds (not in `scopes`): an item shadows
        // its whole block, and a statement sees the items of the blocks
        // nested in it, since a value can leave such a block.
        let outer = Rc::clone(&self.shadowed);
        let mut own = outer.to_vec();
        own.extend(block_items(block));
        let own = Rc::new(own);
        let flow = self.scoped(|s| {
            let mut flow = Flow::ZERO;
            for stmt in &block.stmts {
                let nested = item_names(|v| v.visit_stmt(stmt));
                s.shadowed = if nested.is_empty() {
                    Rc::clone(&own)
                } else {
                    Rc::new(own.iter().cloned().chain(nested).collect())
                };
                if flow.fall.is_none() {
                    // No path reaches this statement. Read it for its
                    // diagnostics only.
                    s.unreachable(|s| s.stmt(stmt));
                    continue;
                }
                let next = s.stmt(stmt);
                flow = flow.then(next);
            }
            flow
        });
        self.shadowed = outer;
        flow
    }

    /// Run `f` on code that never runs: keep its errors, and drop its
    /// bindings and its ledger entries.
    pub(super) fn unreachable<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let (env, ledger) = (self.env.clone(), self.ledger.len());
        let out = f(self);
        self.env = env;
        self.ledger.truncate(ledger);
        out
    }

    pub(super) fn stmt(&mut self, stmt: &Stmt) -> Flow {
        let attrs: &[Attribute] = match stmt {
            Stmt::Local(local) => &local.attrs,
            Stmt::Expr(expr, _) => stmt_expr_attrs(expr),
            Stmt::Macro(m) => &m.attrs,
            // A nested `fn`/`struct`/`impl` is a *definition*; nothing runs
            // here. A call to it is analysed at the call site instead.
            Stmt::Item(_) => return Flow::ZERO,
        };
        self.env.open_statement();
        let flow = self.annotated(attrs, |s| s.stmt_unannotated(stmt));
        self.env.close_statement();
        flow
    }

    fn stmt_unannotated(&mut self, stmt: &Stmt) -> Flow {
        match stmt {
            Stmt::Local(local) => self.local(local),
            Stmt::Expr(expr, _) => self.expr(expr),
            Stmt::Macro(m) => self.mac_flow(&m.mac),
            Stmt::Item(_) => Flow::ZERO,
        }
    }

    fn local(&mut self, local: &Local) -> Flow {
        let Some(init) = &local.init else {
            // `let repo;` holds nothing yet.
            self.bind_pat(&local.pat, Kind::Plain);
            return Flow::ZERO;
        };
        let mut flow = self.expr(&init.expr);
        if let Some((_, diverge)) = &init.diverge {
            // The `else` block always leaves, so its bindings do not reach
            // the next statement. Its exits record their own.
            let entry = self.env.clone();
            let diverge = self.expr(diverge);
            self.env = entry;
            flow = flow.then(Flow::ZERO.or_worst(diverge));
        }
        self.bind_init(&local.pat, &init.expr);
        flow
    }

    /// Read a `#[query_cost(N)]` / `#[query_exempt(...)]` statement annotation.
    pub(super) fn annotation(&mut self, attrs: &[Attribute]) -> Option<Annotation> {
        let annotated: Vec<&Attribute> = attrs
            .iter()
            .filter(|a| a.path().is_ident(ATTR_QUERY_COST) || a.path().is_ident(ATTR_QUERY_EXEMPT))
            .collect();
        if annotated.len() > 1 {
            self.errors.push(syn::Error::new_spanned(
                annotated[1],
                "a statement carries more than one query annotation; keep exactly one of \
                 `#[query_cost(N)]` or `#[query_exempt(reason = ...)]`",
            ));
        }
        for attr in attrs {
            if attr.path().is_ident(ATTR_QUERY_COST) {
                let Ok(lit) = attr.parse_args::<syn::LitInt>() else {
                    self.errors.push(syn::Error::new_spanned(
                        attr,
                        "`#[query_cost(...)]` expects a query count, e.g. `#[query_cost(2)]`",
                    ));
                    return Some(Annotation::Cost(0));
                };
                return Some(match lit.base10_parse::<u32>() {
                    Ok(n) => Annotation::Cost(n),
                    Err(err) => {
                        self.errors.push(err);
                        Annotation::Cost(0)
                    }
                });
            }
            if attr.path().is_ident(ATTR_QUERY_EXEMPT) {
                // The hatch's whole value is that a reviewer can see why. A
                // reason-less or typo'd exemption is a silent hole, so it is an
                // error rather than an accepted default.
                if let Err(err) = parse_reason(attr) {
                    self.errors.push(err);
                }
                return Some(Annotation::Exempt);
            }
        }
        None
    }
}
