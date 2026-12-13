//! Free syntax helpers.

use proc_macro2::{Span, TokenStream, TokenTree};
use syn::parse::ParseStream;
use syn::visit::Visit;
use syn::{Attribute, Block, Expr, ExprCall, ExprMethodCall, Pat, Stmt};

use super::attrs::DECLARE_HINT;
use super::cost::Cost;
use super::shape::Shape;
use super::std_paths::{bound_names, shadows};
use super::surface::{
    CONTAINER_CONSTRUCTORS, DB_ACCESSORS, HANDLE_ACCESSORS, HANDLE_BUILDERS, HANDLE_TYPES,
    SMART_POINTERS,
};
use super::types::tokens_mention_any;

// ── Free helpers ─────────────────────────────────────────────────────
//
// `agent_authority.rs` forked this module's handle tracking (see its module
// doc comment) and most of its similarly-named helpers have since diverged on
// purpose — it carries its own `Handle` enum where this module keeps a
// scoped `Env` of `Kind`s, and its `INERT_MACROS` deliberately excludes
// `vec!`/`format!` for a reason specific to that analyser (see its `mac()`).
//
// `expr_attrs`, `expr_attrs_mut`, `item_attrs_mut`, `immediately_invoked_closure`,
// `call_path_name`, `tokens_contain_await`, the
// `StripAnnotations`/`VisitMut` impl, and `EXECUTORS` (in `surface.rs`) *are* still
// byte-for-byte copies — they just enumerate `syn`'s own `Expr`/`Item`
// variants or do generic token-tree plumbing, owing nothing to either
// analyser's rules. Fix a bug in one of those and fix it in the other;
// `shared_helpers_match_query_budget` in `agent_authority.rs`'s test module
// fails the build if they drift.

pub(super) fn expr_attrs(expr: &Expr) -> &[Attribute] {
    match expr {
        Expr::Array(e) => &e.attrs,
        Expr::Assign(e) => &e.attrs,
        Expr::Async(e) => &e.attrs,
        Expr::Await(e) => &e.attrs,
        Expr::Binary(e) => &e.attrs,
        Expr::Block(e) => &e.attrs,
        Expr::Break(e) => &e.attrs,
        Expr::Call(e) => &e.attrs,
        Expr::Cast(e) => &e.attrs,
        Expr::Closure(e) => &e.attrs,
        Expr::Const(e) => &e.attrs,
        Expr::Continue(e) => &e.attrs,
        Expr::Field(e) => &e.attrs,
        Expr::ForLoop(e) => &e.attrs,
        Expr::Group(e) => &e.attrs,
        Expr::If(e) => &e.attrs,
        Expr::Index(e) => &e.attrs,
        Expr::Infer(e) => &e.attrs,
        Expr::Let(e) => &e.attrs,
        Expr::Lit(e) => &e.attrs,
        Expr::Loop(e) => &e.attrs,
        Expr::Macro(e) => &e.attrs,
        Expr::Match(e) => &e.attrs,
        Expr::MethodCall(e) => &e.attrs,
        Expr::Paren(e) => &e.attrs,
        Expr::Path(e) => &e.attrs,
        Expr::Range(e) => &e.attrs,
        Expr::RawAddr(e) => &e.attrs,
        Expr::Reference(e) => &e.attrs,
        Expr::Repeat(e) => &e.attrs,
        Expr::Return(e) => &e.attrs,
        Expr::Struct(e) => &e.attrs,
        Expr::Try(e) => &e.attrs,
        Expr::TryBlock(e) => &e.attrs,
        Expr::Tuple(e) => &e.attrs,
        Expr::Unary(e) => &e.attrs,
        Expr::Unsafe(e) => &e.attrs,
        Expr::While(e) => &e.attrs,
        Expr::Yield(e) => &e.attrs,
        _ => &[],
    }
}

/// The compile-time iteration count of `for _ in <iter>`, when there is one.
pub(super) fn const_bound(iter: &Expr) -> Option<u32> {
    match iter {
        Expr::Range(range) => {
            let start = range.start.as_deref().map_or(Some(0u32), int_literal)?;
            let end = int_literal(range.end.as_deref()?)?;
            let span = end.checked_sub(start)?;
            match range.limits {
                syn::RangeLimits::HalfOpen(_) => Some(span),
                syn::RangeLimits::Closed(_) => span.checked_add(1),
            }
        }
        Expr::Array(array) => u32::try_from(array.elems.len()).ok(),
        Expr::Reference(r) => const_bound(&r.expr),
        Expr::Paren(p) => const_bound(&p.expr),
        Expr::Group(g) => const_bound(&g.expr),
        // `[a, b, c].iter()`, `[a, b].into_iter()`, `(0..3).rev()` …
        Expr::MethodCall(mc)
            if matches!(
                mc.method.to_string().as_str(),
                "iter" | "into_iter" | "iter_mut" | "rev"
            ) =>
        {
            const_bound(&mc.receiver)
        }
        _ => None,
    }
}

pub(super) fn int_literal(expr: &Expr) -> Option<u32> {
    match expr {
        Expr::Lit(lit) => match &lit.lit {
            syn::Lit::Int(int) => int.base10_parse::<u32>().ok(),
            _ => None,
        },
        Expr::Paren(p) => int_literal(&p.expr),
        Expr::Group(g) => int_literal(&g.expr),
        _ => None,
    }
}

/// Count the associations named in a `Post::preload().author().tags()` spec.
/// Each one is a separate batched query.
pub(super) fn count_associations(spec: &Expr) -> u32 {
    match spec {
        Expr::MethodCall(mc) => {
            let nested: u32 = mc.args.iter().map(count_associations).sum();
            1 + nested + count_associations(&mc.receiver)
        }
        Expr::Closure(closure) => count_associations(&closure.body),
        Expr::Paren(p) => count_associations(&p.expr),
        Expr::Group(g) => count_associations(&g.expr),
        Expr::Reference(r) => count_associations(&r.expr),
        _ => 0,
    }
}

/// The closure of an immediately-invoked `(|| …)()` / `(|| async move …)()`.
pub(super) fn immediately_invoked_closure(func: &Expr) -> Option<&syn::ExprClosure> {
    match func {
        Expr::Closure(closure) => Some(closure),
        Expr::Paren(p) => immediately_invoked_closure(&p.expr),
        Expr::Group(g) => immediately_invoked_closure(&g.expr),
        _ => None,
    }
}

/// The attributes written before an expression statement. `syn` puts them
/// on the left operand of `=`, `+=`, a binary operator or `as`.
pub(super) fn stmt_expr_attrs(expr: &Expr) -> &[Attribute] {
    let own = expr_attrs(expr);
    if !own.is_empty() {
        return own;
    }
    match expr {
        Expr::Assign(a) => stmt_expr_attrs(&a.left),
        Expr::Binary(b) => stmt_expr_attrs(&b.left),
        Expr::Cast(c) => stmt_expr_attrs(&c.expr),
        _ => &[],
    }
}

/// What a `loop` or a labeled block gives: the block's tail, and the value
/// of each `break` that lands on it. Empty for any other expression.
pub(super) fn break_results(expr: &Expr) -> Vec<&Expr> {
    /// Collects the `break` values that land on one target.
    struct Breaks<'a> {
        label: Option<String>,
        /// An unlabeled `break` lands here: the target is a loop, and no
        /// inner loop is open.
        unlabeled: bool,
        values: Vec<&'a Expr>,
    }
    impl<'a> Visit<'a> for Breaks<'a> {
        fn visit_expr_break(&mut self, b: &'a syn::ExprBreak) {
            let lands = b.label.as_ref().map_or(self.unlabeled, |l| {
                self.label.as_deref() == Some(l.ident.to_string().as_str())
            });
            if lands && let Some(value) = &b.expr {
                self.values.push(value);
            }
            syn::visit::visit_expr_break(self, b);
        }
        fn visit_expr_loop(&mut self, l: &'a syn::ExprLoop) {
            let unlabeled = std::mem::replace(&mut self.unlabeled, false);
            syn::visit::visit_expr_loop(self, l);
            self.unlabeled = unlabeled;
        }
        fn visit_expr_while(&mut self, w: &'a syn::ExprWhile) {
            let unlabeled = std::mem::replace(&mut self.unlabeled, false);
            syn::visit::visit_expr_while(self, w);
            self.unlabeled = unlabeled;
        }
        fn visit_expr_for_loop(&mut self, f: &'a syn::ExprForLoop) {
            let unlabeled = std::mem::replace(&mut self.unlabeled, false);
            syn::visit::visit_expr_for_loop(self, f);
            self.unlabeled = unlabeled;
        }
        // A `break` cannot leave a closure, an async block or an item.
        fn visit_expr_closure(&mut self, _: &'a syn::ExprClosure) {}
        fn visit_expr_async(&mut self, _: &'a syn::ExprAsync) {}
        fn visit_item(&mut self, _: &'a syn::Item) {}
    }
    let (block, label, unlabeled) = match expr {
        Expr::Loop(l) => (&l.body, &l.label, true),
        Expr::Block(b) if b.label.is_some() => (&b.block, &b.label, false),
        _ => return Vec::new(),
    };
    let mut breaks = Breaks {
        label: label.as_ref().map(|l| l.name.ident.to_string()),
        unlabeled,
        values: Vec::new(),
    };
    breaks.visit_block(block);
    if !unlabeled {
        breaks.values.extend(block_tail(block));
    }
    breaks.values
}

/// The tail expression of a block, when the block has one.
/// True for a binary operator whose trait sets its own `Output`: its result
/// can be a future. A comparison gives a `bool`, and `&&`, `||` and the
/// compound assignments cannot give a value.
pub(super) const fn overloads_output(op: &syn::BinOp) -> bool {
    use syn::BinOp;
    matches!(
        op,
        BinOp::Add(_)
            | BinOp::Sub(_)
            | BinOp::Mul(_)
            | BinOp::Div(_)
            | BinOp::Rem(_)
            | BinOp::BitXor(_)
            | BinOp::BitAnd(_)
            | BinOp::BitOr(_)
            | BinOp::Shl(_)
            | BinOp::Shr(_)
    )
}

/// An operator handed the handle: its impl is opaque, like a helper's body.
pub(super) fn opaque_operator(span: Span, op: &impl quote::ToTokens) -> Cost {
    Cost::unbounded(
        span,
        format!(
            "the `{}` operator is handed the database handle, and what its impl does with \
             it is another function's business",
            op.to_token_stream()
        ),
        DECLARE_HINT,
    )
}

/// The receiver a method chain is rooted at, and its methods, innermost
/// first.
pub(super) fn chain_parts(outermost: &ExprMethodCall) -> (&Expr, Vec<&ExprMethodCall>) {
    let mut methods: Vec<&ExprMethodCall> = Vec::new();
    let mut current = outermost;
    let root = loop {
        methods.push(current);
        match &*current.receiver {
            Expr::MethodCall(inner) => current = inner,
            other => break other,
        }
    };
    methods.reverse();
    (root, methods)
}

pub(super) fn block_tail(block: &Block) -> Option<&Expr> {
    match block.stmts.last() {
        Some(Stmt::Expr(expr, None)) => Some(expr),
        _ => None,
    }
}

/// Pair each pattern with its element of a literal. `(a, .., z)` over
/// `(x, y, w)` pairs `a` with `x` and `z` with `w`. `None` when the shapes
/// do not match.
pub(super) fn pair_parts<'a, P, E>(
    pats: &'a syn::punctuated::Punctuated<Pat, P>,
    exprs: &'a syn::punctuated::Punctuated<Expr, E>,
) -> Option<Vec<(&'a Pat, &'a Expr)>> {
    let exprs: Vec<&Expr> = exprs.iter().collect();
    let rests = pats.iter().filter(|p| matches!(p, Pat::Rest(_))).count();
    let Some(at) = pats.iter().position(|p| matches!(p, Pat::Rest(_))) else {
        return (pats.len() == exprs.len()).then(|| pats.iter().zip(exprs).collect());
    };
    let tail = pats.len() - at - 1;
    if rests > 1 || at + tail > exprs.len() {
        return None;
    }
    let mut pairs: Vec<(&Pat, &Expr)> = pats.iter().take(at).zip(exprs.iter().copied()).collect();
    pairs.extend(
        pats.iter()
            .skip(at + 1)
            .zip(exprs[exprs.len() - tail..].iter().copied()),
    );
    Some(pairs)
}

/// The name of a struct field or tuple index: `repo`, `0`.
pub(super) fn member_name(member: &syn::Member) -> String {
    match member {
        syn::Member::Named(ident) => ident.to_string(),
        syn::Member::Unnamed(index) => index.index.to_string(),
    }
}

/// The name, when `expr` is a bare name.
pub(super) fn path_ident(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Path(p) => p.path.get_ident().map(ToString::to_string),
        Expr::Paren(p) => path_ident(&p.expr),
        _ => None,
    }
}

/// The name at the root of a place: `a` in `a.b.c`, `repos[0]` or `*a`.
pub(super) fn place_root(place: &Expr) -> Option<String> {
    match place {
        Expr::Field(f) => place_root(&f.base),
        Expr::Index(i) => place_root(&i.expr),
        Expr::Unary(u) => place_root(&u.expr),
        Expr::Paren(p) => place_root(&p.expr),
        other => path_ident(other),
    }
}

/// Is this call `Some(x)`, `Ok(x)` or `Err(x)`?
pub(super) fn is_container_constructor_path(call: &ExprCall) -> bool {
    let Expr::Path(path) = &*call.func else {
        return false;
    };
    let mut segments = path.path.segments.iter().rev();
    // `Some`, `Option::Some`, `std::result::Result::Ok`; not `Factory::Some`.
    segments
        .next()
        .is_some_and(|s| CONTAINER_CONSTRUCTORS.contains(&s.ident.to_string().as_str()))
        && segments.all(|s| {
            matches!(
                s.ident.to_string().as_str(),
                "std" | "core" | "option" | "result" | "Option" | "Result"
            )
        })
}

/// The argument counts of the method `method` of the standard container
/// `shape`. A call with another count is a trait method of that name:
/// `repos.push()`, or `repos.insert(id)` on a `Vec`.
pub(super) fn std_arities(shape: Shape, method: &str) -> &'static [usize] {
    let keyed = matches!(shape, Shape::Map | Shape::SortedMap);
    let sequence = matches!(
        shape,
        Shape::Vec | Shape::Deque | Shape::Slice | Shape::Array
    );
    match method {
        // `Vec::insert(i, x)`, `HashMap::insert(k, v)`; `HashSet::insert(x)`.
        "insert" if sequence || keyed => &[2],
        // `Vec::drain(range)`; `HashMap::drain()`.
        "drain" if sequence => &[1],
        // `Iterator::take(n)`; `Option::take()`.
        "take" if matches!(shape, Shape::Iter | Shape::IterRef) => &[1],
        "fold" | "try_fold" | "map_or" | "map_or_else" | "swap" | "resize" | "resize_with" => &[2],
        "insert"
        | "all"
        | "any"
        | "and_then"
        | "append"
        | "chain"
        | "chunks"
        | "contains"
        | "contains_key"
        | "expect"
        | "expect_err"
        | "filter"
        | "filter_map"
        | "find"
        | "find_map"
        | "flat_map"
        | "for_each"
        | "get"
        | "get_mut"
        | "get_or_insert"
        | "get_or_insert_with"
        | "inspect"
        | "inspect_err"
        | "is_err_and"
        | "is_none_or"
        | "is_ok_and"
        | "is_some_and"
        | "map"
        | "map_err"
        | "max_by"
        | "max_by_key"
        | "min_by"
        | "min_by_key"
        | "nth"
        | "ok_or"
        | "ok_or_else"
        | "or"
        | "or_else"
        | "position"
        | "push"
        | "push_back"
        | "push_front"
        | "reduce"
        | "remove"
        | "replace"
        | "reserve"
        | "retain"
        | "skip"
        | "skip_while"
        | "split_off"
        | "sort_by"
        | "sort_by_key"
        | "sort_unstable_by"
        | "sort_unstable_by_key"
        | "step_by"
        | "swap_remove"
        | "take_if"
        | "take_while"
        | "then"
        | "then_some"
        | "truncate"
        | "try_for_each"
        | "unwrap_or"
        | "unwrap_or_else"
        | "windows"
        | "xor"
        | "zip" => &[1],
        _ => &[0],
    }
}

/// Does this call build a value of a handle type: `PgPostRepository(pool)`
/// or `PgPostRepository::new(pool)`?
pub(super) fn is_handle_constructor(call: &ExprCall) -> bool {
    let Expr::Path(path) = &*call.func else {
        return false;
    };
    let mut segments = path.path.segments.iter().rev();
    match segments.next() {
        Some(last) if last.ident == "new" => segments
            .next()
            .is_some_and(|s| name_is_handle_part(&s.ident.to_string())),
        Some(last) => name_is_handle_part(&last.ident.to_string()),
        None => false,
    }
}

/// An exact handle name or a `*Repository`. The bare `*Db` suffix is left
/// out, because row structs (`PostDb`) use it too.
pub(super) fn name_is_handle_part(name: &str) -> bool {
    HANDLE_TYPES.contains(&name) || name.ends_with("Repository")
}

/// Does this path name a handle type: `PgPostRepository`, `Db`?
pub(super) fn names_handle_type(path: &syn::Path) -> bool {
    path.segments
        .last()
        .is_some_and(|s| segment_names_handle(&s.ident.to_string()))
}

/// Is `name` a handle type name, by the exact list or the name suffix?
pub(super) fn segment_names_handle(name: &str) -> bool {
    HANDLE_TYPES.contains(&name) || name.ends_with("Db") || name.ends_with("Repository")
}

/// The elements of a `vec![a, b]` or `vec![a; n]` body.
pub(super) fn vec_elems(mac: &syn::Macro) -> Option<Vec<Expr>> {
    if mac.path.segments.last().is_none_or(|s| s.ident != "vec") {
        return None;
    }
    let list =
        mac.parse_body_with(syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated);
    if let Ok(list) = list {
        return Some(list.into_iter().collect());
    }
    mac.parse_body_with(|input: ParseStream| {
        let elem: Expr = input.parse()?;
        let _: syn::Token![;] = input.parse()?;
        let len: Expr = input.parse()?;
        Ok(vec![elem, len])
    })
    .ok()
}

/// The expressions of a macro body that reads as a comma list or as
/// `elem; len`. Empty when it does not parse.
pub(super) fn macro_exprs(mac: &syn::Macro) -> Vec<Expr> {
    let list =
        mac.parse_body_with(syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated);
    if let Ok(list) = list {
        return list.into_iter().collect();
    }
    mac.parse_body_with(|input: ParseStream| {
        let elem: Expr = input.parse()?;
        let _: syn::Token![;] = input.parse()?;
        let _: Expr = input.parse()?;
        Ok(vec![elem])
    })
    .unwrap_or_default()
}

/// Is this call `Box::new(x)`, `Arc::new(x)` or `Rc::new(x)`?
pub(super) fn is_smart_pointer_new_path(call: &ExprCall) -> bool {
    let Expr::Path(path) = &*call.func else {
        return false;
    };
    let mut segments = path.path.segments.iter().rev();
    segments.next().is_some_and(|s| s.ident == "new")
        && segments
            .next()
            .is_some_and(|s| SMART_POINTERS.contains(&s.ident.to_string().as_str()))
}

/// Does this token stream contain an `await` — the marker that something in it
/// actually runs a future, and so could be a query?
pub(super) fn tokens_contain_await(tokens: &TokenStream) -> bool {
    tokens.clone().into_iter().any(|tt| match tt {
        TokenTree::Ident(ident) => ident == "await",
        TokenTree::Group(group) => tokens_contain_await(&group.stream()),
        _ => false,
    })
}

/// Do these tokens open a function definition? Used to decide whether a parse
/// failure is "you put this on a non-function" or "your function body has a
/// syntax error rustc will explain better than we can".
pub(super) fn tokens_look_like_fn(tokens: &TokenStream) -> bool {
    tokens.clone().into_iter().any(|tt| match tt {
        TokenTree::Ident(ident) => ident == "fn",
        _ => false,
    })
}

/// Require `#[query_exempt(reason = "…")]` to actually carry a reason.
pub(super) fn parse_reason(attr: &Attribute) -> syn::Result<String> {
    let reason: syn::MetaNameValue = attr.parse_args().map_err(|_| {
        syn::Error::new_spanned(
            attr,
            "`#[query_exempt(...)]` needs the reason it is safe, e.g. \
             `#[query_exempt(reason = \"reads the warm cache only\")]`",
        )
    })?;
    if !reason.path.is_ident("reason") {
        return Err(syn::Error::new_spanned(
            &reason.path,
            "the only `#[query_exempt(...)]` key is `reason`",
        ));
    }
    match &reason.value {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(text),
            ..
        }) if !text.value().trim().is_empty() => Ok(text.value()),
        other => Err(syn::Error::new_spanned(
            other,
            "`#[query_exempt(reason = ...)]` takes a non-empty string explaining why the call \
             site issues no query",
        )),
    }
}

/// Is this a chain method that refines a later query rather than issuing one?
pub(super) fn is_handle_builder(method: &str) -> bool {
    HANDLE_BUILDERS.contains(&method)
}

/// Does this struct field name conventionally hold a database handle?
pub(super) fn member_is_db_accessor(member: &syn::Member) -> bool {
    match member {
        syn::Member::Named(ident) => DB_ACCESSORS.contains(&ident.to_string().as_str()),
        syn::Member::Unnamed(_) => false,
    }
}

pub(super) fn member_is_handle_accessor(member: &syn::Member) -> bool {
    match member {
        syn::Member::Named(ident) => HANDLE_ACCESSORS.contains(&ident.to_string().as_str()),
        syn::Member::Unnamed(_) => false,
    }
}

pub(super) fn call_path_name(call: &ExprCall) -> Option<String> {
    match &*call.func {
        Expr::Path(path) => path.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

/// Is `op` a compound assignment: `+=`, `-=`, `|=`, …?
pub(super) const fn is_compound_assign(op: &syn::BinOp) -> bool {
    matches!(
        op,
        syn::BinOp::AddAssign(_)
            | syn::BinOp::SubAssign(_)
            | syn::BinOp::MulAssign(_)
            | syn::BinOp::DivAssign(_)
            | syn::BinOp::RemAssign(_)
            | syn::BinOp::BitXorAssign(_)
            | syn::BinOp::BitAndAssign(_)
            | syn::BinOp::BitOrAssign(_)
            | syn::BinOp::ShlAssign(_)
            | syn::BinOp::ShrAssign(_)
    )
}

/// Does `pat` match every value: `_`, or a lowercase binding?
pub(super) fn pattern_always_matches(pat: &Pat) -> bool {
    match pat {
        Pat::Wild(_) => true,
        // A bare name may be a constant (`const foo: u8 = 1;`). Only `ref`
        // or `mut` makes it a binding for certain.
        Pat::Ident(id) => id.subpat.is_none() && (id.by_ref.is_some() || id.mutability.is_some()),
        Pat::Paren(p) => pattern_always_matches(&p.pat),
        Pat::Type(p) => pattern_always_matches(&p.pat),
        _ => false,
    }
}

/// The name under a wrapper value: `result`, `&result`, `result.as_ref()`,
/// `maybe.as_mut()`.
pub(super) fn wrapper_root(e: &Expr) -> Option<String> {
    match peel_refs(e) {
        Expr::MethodCall(mc) if matches!(mc.method.to_string().as_str(), "as_ref" | "as_mut") => {
            wrapper_root(&mc.receiver)
        }
        other => path_ident(other),
    }
}

/// `e` without the parentheses and groups around it.
pub(super) fn peel_parens(e: &Expr) -> &Expr {
    match e {
        Expr::Paren(p) => peel_parens(&p.expr),
        Expr::Group(g) => peel_parens(&g.expr),
        other => other,
    }
}

/// `e` without the `&`, `&mut` and parentheses around it.
pub(super) fn peel_refs(e: &Expr) -> &Expr {
    match e {
        Expr::Reference(r) => peel_refs(&r.expr),
        Expr::Paren(p) => peel_refs(&p.expr),
        Expr::Group(g) => peel_refs(&g.expr),
        other => other,
    }
}

/// The names that the patterns `pats` bind.
pub(super) fn pattern_names<'a>(pats: impl Iterator<Item = &'a Pat>) -> Vec<String> {
    struct Names(Vec<String>);
    impl<'a> Visit<'a> for Names {
        fn visit_pat_ident(&mut self, p: &'a syn::PatIdent) {
            self.0.push(p.ident.to_string());
            syn::visit::visit_pat_ident(self, p);
        }
    }
    let mut names = Names(Vec::new());
    for pat in pats {
        names.visit_pat(pat);
    }
    names.0
}

/// Finds a tracked name that a closure body reads from outside: a local
/// `let`, a match arm, a `for` pattern or a nested closure parameter
/// shadows the outer name. An `if let` binding does not shadow, so the
/// result can over-count. A macro is read as tokens.
pub(super) struct FreeNames<'t> {
    pub(super) scopes: Vec<Vec<String>>,
    pub(super) tracked: &'t dyn Fn(&str) -> bool,
    pub(super) found: bool,
}

impl FreeNames<'_> {
    fn is_free(&self, name: &str) -> bool {
        !self
            .scopes
            .iter()
            .any(|scope| scope.iter().any(|n| n == name))
            && (self.tracked)(name)
    }

    fn scoped(&mut self, names: Vec<String>, body: impl FnOnce(&mut Self)) {
        self.scopes.push(names);
        body(self);
        self.scopes.pop();
    }
}

impl<'a> Visit<'a> for FreeNames<'_> {
    fn visit_expr_path(&mut self, p: &'a syn::ExprPath) {
        if p.qself.is_none()
            && let Some(name) = p.path.get_ident()
        {
            self.found |= self.is_free(&name.to_string());
        }
    }
    fn visit_macro(&mut self, m: &'a syn::Macro) {
        self.found |= tokens_mention_any(&m.tokens, &|name| self.is_free(name));
    }
    fn visit_block(&mut self, b: &'a Block) {
        self.scoped(Vec::new(), |s| syn::visit::visit_block(s, b));
    }
    // The initializer reads the outer name. The pattern shadows it after.
    fn visit_local(&mut self, l: &'a syn::Local) {
        if let Some(init) = &l.init {
            self.visit_expr(&init.expr);
            if let Some((_, diverge)) = &init.diverge {
                self.visit_expr(diverge);
            }
        }
        let names = bound_names(&l.pat);
        if let Some(scope) = self.scopes.last_mut() {
            scope.extend(names);
        }
    }
    // A guard is part of the arm pattern, and it sees the arm's names.
    fn visit_arm(&mut self, a: &'a syn::Arm) {
        self.scoped(bound_names(&a.pat), |s| {
            s.visit_pat(&a.pat);
            s.visit_expr(&a.body);
        });
    }
    fn visit_expr_for_loop(&mut self, f: &'a syn::ExprForLoop) {
        self.visit_expr(&f.expr);
        self.scoped(bound_names(&f.pat), |s| s.visit_block(&f.body));
    }
    fn visit_expr_closure(&mut self, c: &'a syn::ExprClosure) {
        let names = c.inputs.iter().flat_map(bound_names).collect();
        self.scoped(names, |s| s.visit_expr(&c.body));
    }
}

/// The most that the guards one value can run may cost. A value runs the
/// guard of every earlier arm whose pattern it matches. A guard with no
/// variant key (`_`, a binding, a constant, a user variant) may always
/// run. Of the guards on the std variants (`Some(_)`, `None`) or on
/// literals, a value runs those of one variant or value only.
pub(super) fn guard_prefix<'a>(
    guards: impl Iterator<Item = (&'a Pat, &'a Cost)>,
    shadowed: &[String],
) -> Cost {
    let mut keyless = Cost::ZERO;
    let mut variants: Vec<((String, String), Cost)> = Vec::new();
    for (pat, cost) in guards {
        match pattern_key(pat, shadowed) {
            None => keyless = keyless.then(cost.clone()),
            Some(key) => match variants.iter_mut().find(|(k, _)| *k == key) {
                Some((_, sum)) => *sum = sum.clone().then(cost.clone()),
                None => variants.push((key, cost.clone())),
            },
        }
    }
    let mut owners: Vec<(String, Cost)> = Vec::new();
    for ((owner, _), cost) in variants {
        match owners.iter_mut().find(|(o, _)| *o == owner) {
            Some((_, worst)) => *worst = worst.clone().or_worst(cost),
            None => owners.push((owner, cost)),
        }
    }
    owners
        .into_iter()
        .fold(keyless, |sum, (_, cost)| sum.then(cost))
}

/// The `(owner, variant)` a pattern names, for grouping guards: a variant
/// pattern, or a literal under the owner `literal`. `None` for any other
/// pattern, which may match any value.
pub(super) fn pattern_key(pat: &Pat, shadowed: &[String]) -> Option<(String, String)> {
    match pat {
        Pat::Paren(p) => pattern_key(&p.pat, shadowed),
        Pat::Lit(l) => literal_value(&l.lit).map(|v| ("literal".to_string(), v)),
        other => rooted_variant(other, shadowed),
    }
}

/// Can no value match both `a` and `b`? Only when they name different std
/// variants (`Some(_)` and `None`) or are different literals. A constant
/// (`A`, `Foo::MAX`) or a user variant path (`m::A`) may name the same
/// value as another, so it is never disjoint.
pub(super) fn patterns_disjoint(a: &Pat, b: &Pat, shadowed: &[String]) -> bool {
    match (a, b) {
        (Pat::Paren(p), _) => patterns_disjoint(&p.pat, b, shadowed),
        (_, Pat::Paren(p)) => patterns_disjoint(a, &p.pat, shadowed),
        (Pat::Or(o), _) => o
            .cases
            .iter()
            .all(|case| patterns_disjoint(case, b, shadowed)),
        (_, Pat::Or(o)) => o
            .cases
            .iter()
            .all(|case| patterns_disjoint(a, case, shadowed)),
        (Pat::Lit(x), Pat::Lit(y)) => {
            matches!((literal_value(&x.lit), literal_value(&y.lit)), (Some(x), Some(y)) if x != y)
        }
        // Two owner paths may name one re-exported enum, so only variants
        // of one written owner are disjoint.
        _ => matches!(
            (rooted_variant(a, shadowed), rooted_variant(b, shadowed)),
            (Some((owner_a, a)), Some((owner_b, b))) if owner_a == owner_b && a != b
        ),
    }
}

/// The value of a literal pattern, tagged with its kind. `0x1` and `1`
/// agree. `None` for a float.
pub(super) fn literal_value(lit: &syn::Lit) -> Option<String> {
    match lit {
        syn::Lit::Int(i) => Some(format!("int {}", i.base10_digits())),
        syn::Lit::Str(v) => Some(format!("str {}", v.value())),
        syn::Lit::Char(v) => Some(format!("char {}", v.value())),
        syn::Lit::Byte(v) => Some(format!("byte {}", v.value())),
        syn::Lit::Bool(v) => Some(format!("bool {}", v.value)),
        _ => None,
    }
}

/// The std variant a pattern names under a `std` or `core` path:
/// `std::option::Option::Some(_)`. A bare `Some` or `Option::Some` may be
/// a module-level alias of one user variant (`use E::V as Some;`), which
/// the macro cannot see.
pub(super) fn rooted_variant(pat: &Pat, shadowed: &[String]) -> Option<(String, String)> {
    let path = match pat {
        Pat::TupleStruct(p) => &p.path,
        Pat::Struct(p) => &p.path,
        Pat::Path(p) => &p.path,
        _ => return None,
    };
    let rooted = path
        .segments
        .first()
        .is_some_and(|s| s.ident == "std" || s.ident == "core");
    if rooted {
        pattern_variant(pat, shadowed)
    } else {
        None
    }
}

/// The variant a pattern names, as `(owner, variant)`: a std `Some`,
/// `None`, `Ok` or `Err`. Any other path may be a constant or a re-export
/// of another variant.
pub(super) fn pattern_variant(pat: &Pat, shadowed: &[String]) -> Option<(String, String)> {
    const STD: &[&str] = &["Some", "None", "Ok", "Err"];
    let path = match pat {
        Pat::TupleStruct(p) => &p.path,
        Pat::Struct(p) => &p.path,
        Pat::Path(p) => &p.path,
        Pat::Ident(p)
            if p.ident == "None"
                && p.subpat.is_none()
                && p.by_ref.is_none()
                && !shadows(shadowed, "None") =>
        {
            return Some(("std".to_string(), "None".to_string()));
        }
        _ => return None,
    };
    let mut segments = path.segments.iter().rev();
    let name = segments.next()?.ident.to_string();
    let owner: Vec<String> = segments.rev().map(|s| s.ident.to_string()).collect();
    let std_owner = owner.iter().all(|s| {
        matches!(
            s.as_str(),
            "std" | "core" | "option" | "result" | "Option" | "Result"
        )
    });
    // An item in the body may give a std spelling to a user variant:
    // `use E::V as Some;`, `enum Option { .. }`.
    if shadows(shadowed, owner.first().unwrap_or(&name)) {
        return None;
    }
    // A module may re-export one variant under two names (`m::A`, `m::B`),
    // so only the std variants are known to differ.
    (STD.contains(&name.as_str()) && std_owner).then(|| ("std".to_string(), name))
}
