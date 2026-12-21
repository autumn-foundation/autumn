//! Route attribution: route and fn declarations.

use proc_macro2::{Delimiter, TokenTree};
use std::collections::BTreeSet;

use super::bindings::{collect_bindings, collect_idents};
use super::calls::collect_calls;
use super::gates::Gates;
use super::route_cfg::{cfg_if_at, find_fn_body, inner_cfg_is_off, read_attr, skip_unindexed_item};

// ── Route attribution ──────────────────────────────────────────────────────
//
// Routes come from attribute macros on handlers (`#[get("/settings")] async fn
// settings()`): index every `fn`, record the free functions each one calls, then
// walk out from each handler to the markup it reaches.
//
// A call resolves only when its name is defined exactly once in the scope it can
// see (helpers at the top of the caller's body, then free items); guessing could
// key a defect to a route that never renders it. Method calls are not resolved.
// Attribution is a lower bound: an unattributed finding is still a finding.

/// Route declared by an attribute macro on a handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RouteDecl {
    pub(super) method: &'static str,
    /// Path as written in the attribute; mount-time prefixes are not resolved.
    pub(super) path: String,
}

/// A function declaration and the call edges leaving it.
#[derive(Debug)]
pub(super) struct FnDecl {
    pub(super) name: String,
    pub(super) file: String,
    /// `(line, column)` of the `fn` keyword and of the body's closing brace.
    pub(super) start: (usize, usize),
    pub(super) end: (usize, usize),
    /// Names of free functions called in the body, unresolved.
    pub(super) calls: BTreeSet<String>,
    /// Route attributes on this function, if any.
    pub(super) routes: Vec<RouteDecl>,
    /// Whether a bare `name()` anywhere can reach this function. A nested item
    /// is visible only inside its enclosing block (see `owner`), and an
    /// associated function is reached through a receiver or a type-qualified
    /// path, which this scan does not resolve. So neither is a free target.
    pub(super) callable: bool,
    /// The function whose body declares this one at its top level. A bare call
    /// in that body (or in a sibling it declares) can reach this one.
    pub(super) owner: Option<usize>,
    /// The outermost function whose body holds this one, at any depth.
    pub(super) top: Option<usize>,
}

/// `(line, column)` of the first and the last token of a range.
pub(super) type Span = ((usize, usize), (usize, usize));

/// The span of `trees[from..to]`.
pub(super) fn span_of(trees: &[TokenTree], from: usize, to: usize) -> Span {
    let start = trees[from].span().start();
    let end = trees[to.max(from + 1) - 1].span().end();
    ((start.line, start.column), (end.line, end.column))
}

impl FnDecl {
    /// A range that is not in the build: an item or a statement under a `cfg`
    /// that is off. It holds no calls and no routes, and no call reaches it,
    /// so markup inside it has no route.
    pub(super) fn excluded(file: &str, (start, end): Span) -> Self {
        Self {
            name: String::new(),
            file: file.to_owned(),
            start,
            end,
            calls: BTreeSet::new(),
            routes: Vec::new(),
            callable: false,
            owner: None,
            top: None,
        }
    }
}

/// Route attribute macros that serve markup. `#[static_get]` is one of them —
/// it pre-renders a page, so an alt-less image in it is as broken as in any
/// other. `#[ws]` is not: a WebSocket upgrade serves no document.
pub(super) const ROUTE_ATTRS: [(&str, &str); 6] = [
    ("get", "GET"),
    ("post", "POST"),
    ("put", "PUT"),
    ("patch", "PATCH"),
    ("delete", "DELETE"),
    ("static_get", "GET"),
];

/// Rust keywords that can precede a parenthesized group without being a call.
/// Keywords whose condition can hold a block.
pub(super) const CONDITION_KEYWORDS: [&str; 3] = ["if", "while", "match"];

/// Keywords that lead a block inside a condition (`if unsafe { c() } { … }`).
pub(super) const BLOCK_KEYWORDS: [&str; 4] = ["unsafe", "const", "async", "loop"];

pub(super) const CALL_KEYWORDS: [&str; 6] = ["if", "while", "match", "return", "for", "in"];

/// Item keywords whose following identifier is a declaration, not a call.
pub(super) const DECL_KEYWORDS: [&str; 6] = ["fn", "struct", "enum", "union", "trait", "mod"];

/// Index every function in `trees`, recording its span, call edges, and any
/// route attributes, appending to `out`.
///
/// `#[cfg(test)]` items are skipped wholesale, mirroring the scanner: test
/// scaffolding is neither a route nor a rendering path, and indexing it would
/// only create name collisions that suppress real attribution.
pub(super) fn collect_fns(
    trees: &[TokenTree],
    file: &str,
    features: Option<&BTreeSet<String>>,
    gates: &Gates,
    out: &mut Vec<FnDecl>,
) {
    let level = Level {
        file,
        features,
        gates,
        callable: true,
        owner: None,
        top: None,
    };
    collect_fns_in(trees, &level, out);
}

/// Where [`collect_fns_in`] is in the token tree.
#[derive(Clone, Copy)]
pub(super) struct Level<'a> {
    file: &'a str,
    features: Option<&'a BTreeSet<String>>,
    /// Where each gated node ends.
    gates: &'a Gates,
    /// Whether items at this level are reachable by a bare name. Free items in
    /// a module are; items inside a function body or an `impl`/`trait` block
    /// are not.
    callable: bool,
    /// The function whose body is this level, if this is the top of a body.
    owner: Option<usize>,
    /// The outermost function whose body holds this level.
    top: Option<usize>,
}

/// [`collect_fns`] at one level of the token tree.
pub(super) fn collect_fns_in(trees: &[TokenTree], level: &Level<'_>, out: &mut Vec<FnDecl>) {
    let Level {
        file,
        features,
        gates,
        callable,
        ..
    } = *level;
    // A `#![cfg(…)]` that is off takes out the file or the module.
    if inner_cfg_is_off(trees, features) {
        out.push(FnDecl::excluded(file, span_of(trees, 0, trees.len())));
        return;
    }
    let mut pending: Vec<RouteDecl> = Vec::new();
    // Set when an `impl`/`trait` head is seen, so its block is descended as
    // associated items.
    let mut assoc_block = false;
    let mut i = 0;
    while i < trees.len() {
        if let Some(branches) = cfg_if_at(trees, i, features) {
            for (block, off) in branches {
                if off {
                    out.push(FnDecl::excluded(file, group_span(&block)));
                } else {
                    let inner: Vec<TokenTree> = block.stream().into_iter().collect();
                    collect_fns_in(&inner, level, out);
                }
            }
            pending.clear();
            i += 3;
            continue;
        }
        if let Some(next) = skip_unindexed_item(trees, i, features, gates) {
            out.push(FnDecl::excluded(file, span_of(trees, i, next)));
            i = next;
            pending.clear();
            continue;
        }
        if let Some((route, next)) = read_attr(trees, i) {
            pending.extend(route);
            i = next;
            continue;
        }
        if let TokenTree::Ident(ident) = &trees[i] {
            if *ident == "fn"
                && matches!(trees.get(i + 1), Some(TokenTree::Ident(_)))
                && let Some(body_at) = find_fn_body(trees, i + 2)
                && matches!(&trees[body_at], TokenTree::Group(_))
            {
                index_fn(trees, i, body_at, level, std::mem::take(&mut pending), out);
                i = body_at + 1;
                continue;
            }
            // An attribute binds to the next item. If that item is not a
            // function, the route attributes seen so far are not ours.
            if matches!(ident.to_string().as_str(), "impl" | "trait") {
                assoc_block = true;
            }
            if !matches!(
                ident.to_string().as_str(),
                "pub" | "async" | "unsafe" | "extern"
            ) {
                pending.clear();
            }
        }
        match &trees[i] {
            // A brace group reached here closes an item that was not a
            // function (an `extern "C" { … }` block, a `struct` body), so a
            // route attribute seen before it was not ours.
            TokenTree::Group(group) => {
                let brace = group.delimiter() == Delimiter::Brace;
                if brace {
                    pending.clear();
                }
                let inner: Vec<TokenTree> = group.stream().into_iter().collect();
                let nested = Level {
                    callable: callable && !(brace && assoc_block),
                    owner: None,
                    ..*level
                };
                collect_fns_in(&inner, &nested, out);
                if brace {
                    assoc_block = false;
                }
            }
            // Likewise a literal: `extern "C"` leads with one.
            TokenTree::Literal(_) => pending.clear(),
            _ => {}
        }
        i += 1;
    }
}

/// Index the function `fn NAME … { … }` at `trees[at]`, with its body at
/// `trees[body_at]`, and the functions in its body. `routes` are its route
/// attributes.
pub(super) fn index_fn(
    trees: &[TokenTree],
    at: usize,
    body_at: usize,
    level: &Level<'_>,
    routes: Vec<RouteDecl>,
    out: &mut Vec<FnDecl>,
) {
    let (TokenTree::Ident(name), TokenTree::Group(body)) = (&trees[at + 1], &trees[body_at]) else {
        return;
    };
    let inner: Vec<TokenTree> = body.stream().into_iter().collect();
    // A `#![cfg(…)]` in the body that is off takes out the function.
    if inner_cfg_is_off(&inner, level.features) {
        out.push(FnDecl::excluded(
            level.file,
            span_of(trees, at, body_at + 1),
        ));
        return;
    }
    let (calls, excluded) = fn_calls(&trees[at + 2..body_at], &inner, level.features, level.gates);
    let start = trees[at].span().start();
    let end = body.span().end();
    out.push(FnDecl {
        name: name.to_string(),
        file: level.file.to_owned(),
        start: (start.line, start.column),
        end: (end.line, end.column),
        calls,
        routes,
        callable: level.callable,
        owner: level.owner,
        top: level.top,
    });
    let index = out.len() - 1;
    out.extend(
        excluded
            .into_iter()
            .map(|span| FnDecl::excluded(level.file, span)),
    );
    let body = Level {
        callable: false,
        owner: Some(index),
        top: level.top.or(Some(index)),
        ..*level
    };
    collect_fns_in(&inner, &body, out);
}

/// The call edges of a function, and the ranges of its body that a `cfg`
/// takes out of the build. `head` is the tokens between the name and the
/// body; `body` is the body.
pub(super) fn fn_calls(
    head: &[TokenTree],
    body: &[TokenTree],
    features: Option<&BTreeSet<String>>,
    gates: &Gates,
) -> (BTreeSet<String>, Vec<Span>) {
    let mut calls = BTreeSet::new();
    let mut excluded = Vec::new();
    collect_calls(body, features, gates, &mut calls, &mut excluded);
    // A name bound in this function — a parameter, a local, a closure
    // argument — shadows any free function that shares it, so calling it does
    // not reach that function.
    let mut bound = BTreeSet::new();
    // The parameter list is the first parenthesized group after the name; a
    // return type or a `where` clause can sit between it and the body.
    if let Some(params) = head.iter().find_map(|tree| match tree {
        TokenTree::Group(g) if g.delimiter() == Delimiter::Parenthesis => Some(g),
        _ => None,
    }) {
        collect_idents(&params.stream().into_iter().collect::<Vec<_>>(), &mut bound);
    }
    collect_bindings(body, &mut bound);
    calls.retain(|call| !bound.contains(call));
    (calls, excluded)
}

/// The span of a group, delimiters included.
pub(super) fn group_span(group: &proc_macro2::Group) -> Span {
    let (start, end) = (group.span().start(), group.span().end());
    ((start.line, start.column), (end.line, end.column))
}
