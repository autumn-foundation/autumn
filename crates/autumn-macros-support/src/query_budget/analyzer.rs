//! The analyzer state.

use std::collections::HashMap;
use std::rc::Rc;
use syn::{Block, ItemFn};

use super::cost::Cost;
use super::env::{Env, ExitFrame, Kind, Target};
use super::std_paths::item_scopes;

// ── Analyzer ─────────────────────────────────────────────────────────

/// Walks a function body. It returns a [`Flow`], keeps an [`Env`] of what
/// each name holds, and keeps a ledger of every counted call site for the
/// diagnostic.
///
/// Every binding ends in [`Env::declare`] (`let`, a pattern, a parameter) or
/// [`Env::assign`] (`=`). Most scopes open and close in
/// [`Analyzer::scoped`]; an `if` opens its own, because its `if let` scope
/// covers only the condition and the then-branch. Every branch joins its
/// bindings, and every exit records its bindings where it lands.
///
/// [`Flow`]: super::cost::Flow
pub(super) struct Analyzer {
    pub(super) env: Env,
    pub(super) exits: Vec<ExitFrame>,
    /// Counted call sites, in source order, for the diagnostic.
    pub(super) ledger: Vec<String>,
    /// Errors raised by malformed `#[query_cost]` / `#[query_exempt]`.
    pub(super) errors: Vec<syn::Error>,
    /// What every `return` read so far gives. A closure probe reads it.
    pub(super) returned: Kind,
    /// The next closure body's parameters are connections: it is a
    /// transaction callback.
    pub(super) connection_params: bool,
    /// What the next closure body's parameters borrow into: the places the
    /// method's receiver borrows.
    pub(super) param_referents: Vec<String>,
    /// The same, one list per parameter: an invoked closure's parameter
    /// borrows what its own argument borrows.
    pub(super) param_referents_each: Vec<Vec<String>>,
    /// The kinds of the next closure's parameters, one per parameter: a
    /// fold's accumulator and element differ.
    pub(super) closure_params: Vec<Kind>,
    /// Names the handler body defines or imports (`macro_rules! vec`, `fn
    /// drop`, `use x::format`). A std name among them is not trusted.
    pub(super) shadowed: Rc<Vec<String>>,
    /// The names in scope at each node of the body, by address. A node the
    /// analysis builds itself is not in it, and reads `shadowed`.
    pub(super) scopes: Rc<HashMap<usize, Rc<Vec<String>>>>,
}

impl Analyzer {
    /// An analyzer with the handler's parameters bound.
    pub(super) fn new(input_fn: &ItemFn) -> Self {
        let mut analyzer = Self {
            env: Env::new(),
            exits: Vec::new(),
            ledger: Vec::new(),
            errors: Vec::new(),
            returned: Kind::Plain,
            connection_params: false,
            param_referents: Vec::new(),
            param_referents_each: Vec::new(),
            closure_params: Vec::new(),
            shadowed: Rc::new(Vec::new()),
            scopes: Rc::new(item_scopes(&input_fn.block)),
        };
        // The signature reads names from outside the body, so the body's
        // items do not shadow its types.
        for arg in &input_fn.sig.inputs {
            if let syn::FnArg::Typed(typed) = arg {
                analyzer.bind_typed(&typed.pat, &typed.ty, Kind::Plain);
            }
        }
        analyzer
    }

    /// The cost of the handler's body.
    pub(super) fn function_body(&mut self, block: &Block) -> Cost {
        self.framed(Target::Body, None, |s| s.block(block).total())
    }

    pub(super) fn count(&mut self, what: &str) -> Cost {
        self.ledger.push(format!("`{what}`"));
        Cost::Exact(1)
    }
}
