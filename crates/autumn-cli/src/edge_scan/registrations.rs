//! Find the handlers that `edge_routes![...]` registers.

use std::collections::BTreeSet;

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use super::EdgeScan;
use super::attrs::{CfgPredicate, cfg_attr_injects_a_false_cfg};

/// Find every `edge_routes![...]` invocation in a token stream and record the
/// handler identifiers it registers, resolved against the module the
/// invocation itself is written in. `crate_root` is that same invocation's
/// own crate identity (see [`EdgeFn::crate_root`]), recorded alongside each
/// entry so [`is_registered`] can require it to match a function's own
/// crate before crediting a same-crate-relative reference.
///
/// Token-level rather than AST-level because the invocation is equally valid in
/// item position, inside a function body, or nested in another macro's group —
/// and because the registration list is a plain path list, so no parsing beyond
/// "last identifier of each comma-separated entry" is needed. `mod <name> {
/// ... }` nesting is tracked the same way, by direct token pattern rather than
/// `syn`, purely so a `self`/`super`-relative entry (`edge_routes![self::show]`)
/// resolves against the right module instead of comparing "self" or "super"
/// literally, which never matches a real module path (Codex review on #2739,
/// round 4, P2). An out-of-line `mod <name>;` has no group to recurse into
/// here; its own registrations are covered when that file is scanned on its
/// own, seeded from its file-derived module path instead (see
/// [`crate_context_from_file`]).
///
/// `default_features` lets an inline `mod`'s own `#[cfg(...)]` exclude its
/// registrations the same way [`scan_items`] already excludes its handlers:
/// without this, `#[cfg(feature = "premium")] mod wiring { edge_routes![show]; }`
/// still recorded `show` as registered with `premium` off, even though real
/// Rust strips the whole module (and its `edge_routes![]` call) out — a
/// capsule that genuinely serves nothing could then build and report `show`
/// as served (Codex review on #2739, round 15, P2).
///
/// [`EdgeFn::crate_root`]: super::EdgeFn::crate_root
/// [`is_registered`]: super::is_registered
/// [`crate_context_from_file`]: super::sources::crate_context_from_file
/// [`scan_items`]: super::sources::scan_items
pub(super) fn collect_registrations(
    stream: &TokenStream,
    crate_root: &str,
    module_path: &mut Vec<String>,
    default_features: &BTreeSet<String>,
    scan: &mut EdgeScan,
) {
    let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
    let mut index = 0;
    while index < trees.len() {
        if let Some(next_index) = skip_cfg_excluded_statement(&trees, index, default_features) {
            index = next_index;
            continue;
        }
        if let TokenTree::Ident(ident) = &trees[index]
            && ident == "mod"
            && let Some(TokenTree::Ident(name)) = trees.get(index + 1)
            && let Some(TokenTree::Group(group)) = trees.get(index + 2)
            && group.delimiter() == Delimiter::Brace
        {
            // A visibility (`pub`, `pub(crate)`, ...) can sit between the attribute and `mod`, so
            // look for the attribute before it.
            let attr_index = skip_back_over_fn_modifiers(&trees, index);
            if !preceding_cfg_excludes(&trees, attr_index, default_features) {
                module_path.push(name.to_string());
                collect_registrations(
                    &group.stream(),
                    crate_root,
                    module_path,
                    default_features,
                    scan,
                );
                module_path.pop();
            }
            index += 3;
            continue;
        }
        if let TokenTree::Ident(ident) = &trees[index]
            && ident == "impl"
            && let Some(body_index) = simple_impl_body_index(&trees, index)
        {
            // The catch-all `Group` branch below only sees a cfg attribute directly before the
            // group, but an `impl` body is always preceded by its type, so check the attribute
            // here.
            let attr_index = skip_back_over_fn_modifiers(&trees, index);
            if let TokenTree::Group(body) = &trees[body_index]
                && !preceding_cfg_excludes(&trees, attr_index, default_features)
            {
                collect_registrations(
                    &body.stream(),
                    crate_root,
                    module_path,
                    default_features,
                    scan,
                );
            }
            index = body_index + 1;
            continue;
        }
        if let TokenTree::Ident(ident) = &trees[index]
            && ident == "fn"
            && let Some(body_index) = simple_fn_body_index(&trees, index)
        {
            // A cfg'd-out function excludes its own `edge_routes![]` calls. Only shapes
            // `simple_fn_body_index` can bound are resolved; anything else falls through to the
            // ordinary walk rather than risk taking a later item's body as this function's.
            let attr_index = skip_back_over_fn_modifiers(&trees, index);
            if let TokenTree::Group(body) = &trees[body_index]
                && !preceding_cfg_excludes(&trees, attr_index, default_features)
            {
                collect_registrations(
                    &body.stream(),
                    crate_root,
                    module_path,
                    default_features,
                    scan,
                );
            }
            index = body_index + 1;
            continue;
        }
        match &trees[index] {
            TokenTree::Group(group) => {
                // A group directly after a `#[cfg(...)]` (a cfg'd block statement) honors that cfg.
                // A function body never lands here: its name and parameter list sit in between, so
                // the `fn` case above handles it.
                if !preceding_cfg_excludes(&trees, index, default_features) {
                    collect_registrations(
                        &group.stream(),
                        crate_root,
                        module_path,
                        default_features,
                        scan,
                    );
                }
            }
            TokenTree::Ident(ident) if ident == "edge_routes" => {
                let bang = matches!(
                    trees.get(index + 1),
                    Some(TokenTree::Punct(p)) if p.as_char() == '!'
                );
                if bang
                    && let Some(TokenTree::Group(group)) = trees.get(index + 2)
                    && group.delimiter() != Delimiter::None
                    // A cfg attribute directly on the `edge_routes![...]` statement excludes it
                    // too.
                    && !preceding_cfg_excludes(&trees, index, default_features)
                {
                    scan.registrations += 1;
                    for name in registered_idents(&group.stream()) {
                        for candidate in registration_candidates(&name, module_path) {
                            scan.registered.insert((crate_root.to_owned(), candidate));
                        }
                    }
                }
            }
            _ => {}
        }
        index += 1;
    }
}

/// Walk backward from `fn_index` (the `fn` keyword) over any of `pub`,
/// `pub(...)`, `async`, `const`, `unsafe`, and `extern`/`extern "ABI"` —
/// ordinary function modifiers — and return the index of whatever comes
/// before all of them. [`preceding_cfg_excludes`] is meant to be called at
/// that index, not at `fn_index` itself: `#[cfg(feature = "premium")] pub
/// async fn wire() { ... }` has `async`/`pub` between the attribute and
/// `fn`, and checking immediately before `fn` alone would see those
/// modifiers instead of the attribute and wrongly conclude nothing excludes
/// it (Codex review on #2739, round 18, P2).
pub(super) fn skip_back_over_fn_modifiers(trees: &[TokenTree], fn_index: usize) -> usize {
    let mut i = fn_index;
    while let Some(prev) = i.checked_sub(1) {
        match &trees[prev] {
            TokenTree::Ident(ident)
                if matches!(
                    ident.to_string().as_str(),
                    "pub" | "async" | "const" | "unsafe" | "extern"
                ) =>
            {
                i = prev;
            }
            // `pub(crate)` / `pub(super)` / `pub(in path)`: the parenthesized
            // group only belongs to a modifier if `pub` precedes it.
            TokenTree::Group(group) if group.delimiter() == Delimiter::Parenthesis => {
                if prev >= 1 && matches!(&trees[prev - 1], TokenTree::Ident(id) if id == "pub") {
                    i = prev - 1;
                } else {
                    break;
                }
            }
            // `extern "C"`: the ABI string only belongs to a modifier if
            // `extern` precedes it.
            TokenTree::Literal(_) => {
                if prev >= 1 && matches!(&trees[prev - 1], TokenTree::Ident(id) if id == "extern") {
                    i = prev - 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    i
}

/// Walk forward from `i` over one or more `#[...]` attributes, returning
/// whether any is a `cfg(...)` that resolves false and the index right
/// after the attribute run (unchanged if `trees[i]` is not `#` followed by a
/// bracket group).
pub(super) fn skip_leading_cfg_attrs(
    trees: &[TokenTree],
    mut i: usize,
    default_features: &BTreeSet<String>,
) -> (bool, usize) {
    let mut excluded = false;
    while let Some(TokenTree::Punct(hash)) = trees.get(i) {
        if hash.as_char() != '#' {
            break;
        }
        let Some(TokenTree::Group(bracket)) = trees.get(i + 1) else {
            break;
        };
        if bracket.delimiter() != Delimiter::Bracket {
            break;
        }
        if cfg_attribute_group_is_false(bracket, default_features) {
            excluded = true;
        }
        i += 2;
    }
    (excluded, i)
}

/// The forward mirror of [`skip_back_over_fn_modifiers`]: the index right
/// after any leading `pub`/`pub(...)`/`async`/`const`/`unsafe`/`extern
/// "ABI"` modifiers starting at `i`, in whatever combination those allow.
pub(super) fn skip_forward_over_item_modifiers(trees: &[TokenTree], mut i: usize) -> usize {
    loop {
        match trees.get(i) {
            Some(TokenTree::Ident(ident))
                if matches!(
                    ident.to_string().as_str(),
                    "pub" | "async" | "const" | "unsafe" | "extern"
                ) =>
            {
                i += 1;
            }
            Some(TokenTree::Group(group)) if group.delimiter() == Delimiter::Parenthesis => {
                if i >= 1 && matches!(&trees[i - 1], TokenTree::Ident(id) if id == "pub") {
                    i += 1;
                } else {
                    break;
                }
            }
            Some(TokenTree::Literal(_)) => {
                if i >= 1 && matches!(&trees[i - 1], TokenTree::Ident(id) if id == "extern") {
                    i += 1;
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    i
}

/// Whether the item starting at `i` — after any leading attributes have
/// already been skipped — is a `mod`/`fn`/`impl` (itself, or behind any
/// combination of [`skip_forward_over_item_modifiers`]'s modifiers). Those
/// three are each handled by their own dedicated logic above, which looks
/// BACKWARD from the keyword and already copes with modifiers in between;
/// the generic statement-level cfg suppression this guards must defer to
/// them rather than also claim the same statement.
pub(super) fn is_specially_handled_item(trees: &[TokenTree], i: usize) -> bool {
    matches!(
        trees.get(skip_forward_over_item_modifiers(trees, i)),
        Some(TokenTree::Ident(ident)) if matches!(ident.to_string().as_str(), "mod" | "fn" | "impl")
    )
}

/// If `trees[index]` begins one or more `#[...]` attributes that resolve to
/// an excluded `cfg(...)`, and the item they attach to is not one of the
/// specially-handled `mod`/`fn`/`impl` items ([`is_specially_handled_item`],
/// which already look backward for their own attribute) nor a bare `Group`
/// (the [`collect_registrations`] catch-all already covers that case),
/// returns the index just past the whole excluded statement — up to and
/// including its own top-level `;` — so the caller can skip it without
/// recursing into any group nested inside it. Returns `None` when no such
/// statement starts here, meaning the caller should fall through to its
/// normal per-token handling instead.
///
/// `#[cfg(feature = "premium")] routes.extend(edge_routes![show]);` is
/// exactly the shape this exists for: the macro invocation sits nested
/// inside an ordinary expression/let statement, not immediately adjacent to
/// the attribute, so [`collect_registrations`]'s `Group` catch-all — which
/// only ever checked whether ITS OWN position was immediately preceded by
/// the attribute — never saw it and recursed unconditionally, crediting a
/// registration real Rust strips out along with the rest of the statement
/// (Codex review on #2739, round 24, P2). A `;` nested inside one of the
/// statement's own groups belongs to a different token stream entirely and
/// is never visited at this level, so watching for a top-level one here
/// cannot run past this statement into the next.
pub(super) fn skip_cfg_excluded_statement(
    trees: &[TokenTree],
    index: usize,
    default_features: &BTreeSet<String>,
) -> Option<usize> {
    if !(matches!(&trees[index], TokenTree::Punct(p) if p.as_char() == '#')
        && matches!(trees.get(index + 1), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Bracket))
    {
        return None;
    }
    let (excluded, attrs_end) = skip_leading_cfg_attrs(trees, index, default_features);
    if !excluded || is_specially_handled_item(trees, attrs_end) {
        return None;
    }
    if matches!(trees.get(attrs_end), Some(TokenTree::Group(_))) {
        return Some(attrs_end + 1);
    }
    // Block-like statements (`if`/`match`/`while`/`loop`/`for`/`unsafe`, `const { .. }`, labeled
    // blocks) end without `;`. Scanning to the next `;` would run past the excluded block into the
    // next, still-active statement and drop its registration.
    if let Some(block_end) = statement_without_semicolon_end(trees, attrs_end) {
        return Some(block_end + 1);
    }
    // Otherwise scan to the statement's end. A cfg'd-out match arm (`#[cfg(..)] true =>
    // edge_routes![x],`) ends at a top-level comma: `collect_registrations` recurses into a match
    // body like any block. Other comma-bearing constructs (tuples, call arguments, literals) sit
    // inside their own group and are invisible at this level.
    //
    // Generic arguments (`Result<(), ()>`, `foo::<A, B>()`) also put commas at this level, since
    // `<`/`>` are plain puncts, so a comma ends the statement only at angle depth 0. Only the
    // `<`/`>` that `matched_angle_bracket_positions` pairs up change the depth: an unpaired
    // comparison (`#[cfg(false)] 0 => 1 < 2,`) would otherwise raise it for good and swallow every
    // following arm.
    let matched_angles = matched_angle_bracket_positions(trees, attrs_end);
    let mut i = attrs_end;
    let mut angle_depth: u32 = 0;
    while i < trees.len() {
        match &trees[i] {
            TokenTree::Punct(p) if p.as_char() == '-' => {
                let is_arrow =
                    matches!(trees.get(i + 1), Some(TokenTree::Punct(p2)) if p2.as_char() == '>');
                i += usize::from(is_arrow) + 1;
            }
            TokenTree::Punct(p) if p.as_char() == '<' && matched_angles.contains(&i) => {
                angle_depth += 1;
                i += 1;
            }
            TokenTree::Punct(p) if p.as_char() == '>' && matched_angles.contains(&i) => {
                angle_depth = angle_depth.saturating_sub(1);
                i += 1;
            }
            // A `;` ends the statement at any depth: inside `<...>` it can only appear in a
            // const-generic block (`Foo<{ let x = 1; x }>`), which is one opaque group here.
            TokenTree::Punct(p) if p.as_char() == ';' => {
                i += 1;
                break;
            }
            TokenTree::Punct(p) if p.as_char() == ',' => {
                i += 1;
                if angle_depth == 0 {
                    break;
                }
            }
            _ => i += 1,
        }
    }
    Some(i)
}

/// The set of token indices, within `trees[start..]`, that are one half of a
/// genuinely matched `<`/`>` pair — computed with the standard stack-based
/// bracket-matching algorithm (push each `<`, pop on `>`; a `>` with nothing
/// to pop, and any `<` left on the stack at the end, are both stray and
/// excluded), so an ordinary comparison/shift operator with no matching
/// partner anywhere ahead is never mistaken for one half of an open generic
/// argument list. `->` is skipped as the atomic two-token unit it is, the
/// same way every other generics-aware scan in this file treats it, so its
/// own `>` half is never treated as a stray closer.
///
/// A bare `=>` (a match arm's own fat arrow — the ONLY way this token can
/// appear here at all, since a NESTED match's own arms live inside its own
/// opaque body `Group`, invisible at this flat level) can NEVER legitimately
/// occur inside a real, still-open generic argument list — unlike `->`,
/// which a trait-bound return type can nest (`Foo<dyn Fn() -> u32>`), so
/// `->` is skipped as a unit without disturbing `stack`, but crossing a
/// `=>` clears every still-open entry on it outright. Without this, a
/// stray `<` opened in one excluded arm's own comparison could pair with
/// ANY later `>` reachable by simply scanning far enough forward — not just
/// a later arm's own fat arrow (round 46's first fix for that ONE specific
/// case), but an entirely unrelated real comparison several arms further
/// on (`#[cfg(false)] 0 => 1 < 2, _ => show().len() > 0,` — verified
/// directly via a real build that this compiles, with the second arm
/// remaining real, active code) — since nothing bounded the search to the
/// excluded arm's own extent. A `=>` is the one token that provably can
/// never appear inside a real generic here, so treating it as a hard reset
/// bounds the match to at most one arm's own tokens, exactly the scope this
/// function's own `start` parameter already bounds it to on the other side
/// (Codex review on #2739, round 47, P2).
pub(super) fn matched_angle_bracket_positions(
    trees: &[TokenTree],
    start: usize,
) -> BTreeSet<usize> {
    let mut matched = BTreeSet::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut i = start;
    while i < trees.len() {
        match trees.get(i) {
            Some(TokenTree::Punct(p))
                if p.as_char() == '-'
                    && matches!(trees.get(i + 1), Some(TokenTree::Punct(p2)) if p2.as_char() == '>') =>
            {
                i += 2;
                continue;
            }
            Some(TokenTree::Punct(p))
                if p.as_char() == '='
                    && matches!(trees.get(i + 1), Some(TokenTree::Punct(p2)) if p2.as_char() == '>') =>
            {
                stack.clear();
                i += 2;
                continue;
            }
            Some(TokenTree::Punct(p)) if p.as_char() == '<' => stack.push(i),
            Some(TokenTree::Punct(p)) if p.as_char() == '>' => {
                if let Some(open) = stack.pop() {
                    matched.insert(open);
                    matched.insert(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    matched
}

/// The end of a block-like control-flow statement (`if`/`match`/`while`/
/// `loop`/`for`/`unsafe`) starting right after its own keyword at `i` —
/// these never need, or allow, a trailing `;` to end the statement, unlike
/// everything else [`skip_cfg_excluded_statement`] assumes does.
///
/// Scans forward treating any token — including a whole `Group` — as an
/// opaque pass-through except the FIRST Brace-delimited one, which ends the
/// primary block. That is safe because Rust's grammar forbids a bare,
/// un-parenthesized struct-literal (or any other top-level `{`) in an
/// `if`/`while`/`for` condition or a `match` scrutinee, precisely to avoid
/// this exact ambiguity with the block that follows — so the first Brace
/// group reached here is unambiguously the real body, never part of the
/// condition. An `if`'s own `else`/`else if` chain, which shares the same
/// "no `;` needed" property, is folded in recursively; the other four
/// keywords have no such chain.
pub(super) fn control_flow_block_end(trees: &[TokenTree], mut i: usize) -> Option<usize> {
    let start = i;
    loop {
        match trees.get(i) {
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => {
                // A bare block can be the whole condition (`if { true } { .. }` compiles, with a
                // warning), so a brace right after `if`/`while`/`match` is the condition and the
                // body follows. `loop`/`unsafe` have no condition, and a `for` pattern never starts
                // with `{`.
                if i == start
                    && matches!(trees.get(start.wrapping_sub(1)), Some(TokenTree::Ident(id)) if matches!(id.to_string().as_str(), "if" | "while" | "match"))
                {
                    i += 1;
                    continue;
                }
                // A brace-delimited macro call in the condition (`match value!{} { .. }`) has its
                // argument group preceded by `!`. A body brace never is.
                if i > 0
                    && matches!(trees.get(i - 1), Some(TokenTree::Punct(p)) if p.as_char() == '!')
                {
                    i += 1;
                    continue;
                }
                // An `async { .. }` or `async move { .. }` block in the condition (`if async {
                // p().await }.await { .. }`). A body brace is never preceded by `async` or `async
                // move`.
                if i > 0 && matches!(trees.get(i - 1), Some(TokenTree::Ident(id)) if id == "async")
                {
                    i += 1;
                    continue;
                }
                if i > 1
                    && matches!(trees.get(i - 1), Some(TokenTree::Ident(id)) if id == "move")
                    && matches!(trees.get(i - 2), Some(TokenTree::Ident(id)) if id == "async")
                {
                    i += 1;
                    continue;
                }
                // Same for an inline `const { .. }` block in the condition (`if const { true } { ..
                // }`).
                if i > 0 && matches!(trees.get(i - 1), Some(TokenTree::Ident(id)) if id == "const")
                {
                    i += 1;
                    continue;
                }
                // Same for `unsafe { .. }` in the condition (`if unsafe { true } { .. }`). This
                // function is also called right after an outer `unsafe` statement, whose body brace
                // comes first, so only `i > start` (an enclosing `if`/`while`/`match` condition
                // came before) marks a condition block.
                if i > start
                    && matches!(trees.get(i - 1), Some(TokenTree::Ident(id)) if id == "unsafe")
                {
                    i += 1;
                    continue;
                }
                // A struct pattern has its own braces and may be unparenthesized (`if let Foo { x }
                // = v() { .. }`, `for Foo { x } in items { .. }`, `if let Foo { x } | Bar { x } =
                // v() { .. }`). A pattern's brace is followed by `=`, `in` or `|`; the body brace
                // never is.
                if matches!(trees.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '=')
                    || matches!(trees.get(i + 1), Some(TokenTree::Ident(id)) if id == "in")
                    || matches!(trees.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '|')
                {
                    i += 1;
                    continue;
                }
                break;
            }
            Some(_) => i += 1,
            None => return None,
        }
    }
    if matches!(trees.get(i + 1), Some(TokenTree::Ident(id)) if id == "else") {
        return match trees.get(i + 2) {
            Some(TokenTree::Ident(id)) if id == "if" => control_flow_block_end(trees, i + 3),
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => Some(i + 2),
            _ => Some(i),
        };
    }
    Some(i)
}

/// The end of a statement or item starting at `i` that this scan's generic
/// scan-to-`;` fallback cannot correctly bound on its own, or `None` when
/// `trees[i..]` doesn't start one of these shapes at all (the caller then
/// falls back to that generic scan).
///
/// Covers `if`/`match`/`while`/`loop`/`for`/`unsafe` (via
/// [`control_flow_block_end`]); a bare, anonymous `const { ... }` block
/// (stable since Rust 1.79, verified directly via a real build that it
/// compiles as a statement with no trailing `;` needed) — distinguished
/// from an ordinary `const NAME: TYPE = ...;` ITEM by checking whether the
/// very next token is a Brace group directly, since an item's own name
/// always intervenes and a block never has one; a labeled block or loop
/// (`'label: { ... }`, `'label: loop { ... }`, `'label: while ... { ... }`,
/// `'label: for ... in ... { ... }` — verified directly that a bare labeled
/// block also compiles as a semicolon-free statement), which shares the
/// exact same property as its unlabeled form and is folded in via the same
/// two helpers (Codex review on #2739, round 28, P2); a `struct`/`enum`/
/// `union`/`trait` item (possibly behind `pub`/`pub(...)`, skipped via
/// [`skip_forward_over_item_modifiers`]) via
/// [`braced_or_semicolon_item_end`] — unlike everything else handled here,
/// such an item does NOT always skip a trailing `;` (a tuple or unit
/// struct still needs one), but it's included in this same dispatch
/// because the naive scan-to-`;` fallback gets it wrong in the OTHER
/// direction: a struct/enum/union/trait with a braced body has no `;` to
/// find, so that fallback runs straight through it into the next,
/// unrelated, still-real statement (Codex review on #2739, round 30, P2);
/// and `macro_rules! name { ... }` — the identical brace-or-semicolon
/// ambiguity in a different spelling, verified directly via a real build:
/// the brace form (`macro_rules! name { ... }`) needs no trailing `;`, but
/// the parenthesized/bracketed forms (`macro_rules! name(...);`,
/// `macro_rules! name[...];`) do, so it reuses
/// [`braced_or_semicolon_item_end`] directly (starting right after
/// `macro_rules` itself — the `!` and the macro's own name are just more
/// pass-through tokens to that scan) rather than a dedicated helper (Codex
/// review on #2739, round 32, P2).
///
/// The index right after a simple path (`name`, `a::b::c`) starting at `i`,
/// where `trees[i]` is already known to be an `Ident` — used to look past a
/// macro invocation's qualifier (`crate::configure!`, `self::configure!`)
/// before checking for the `!` and brace-delimited group that follow.
/// Returns `i + 1` unchanged when no `::` continues the path.
pub(super) fn simple_path_end(trees: &[TokenTree], i: usize) -> usize {
    let mut end = i + 1;
    while matches!(trees.get(end), Some(TokenTree::Punct(p)) if p.as_char() == ':')
        && matches!(trees.get(end + 1), Some(TokenTree::Punct(p)) if p.as_char() == ':')
        && matches!(trees.get(end + 2), Some(TokenTree::Ident(_)))
    {
        end += 3;
    }
    end
}

pub(super) fn statement_without_semicolon_end(trees: &[TokenTree], i: usize) -> Option<usize> {
    if let Some(TokenTree::Ident(ident)) = trees.get(i) {
        match ident.to_string().as_str() {
            "if" | "match" | "while" | "loop" | "for" | "unsafe" => {
                return control_flow_block_end(trees, i + 1);
            }
            "const" => {
                return matches!(trees.get(i + 1), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace)
                    .then_some(i + 1);
            }
            "macro_rules" => {
                return braced_or_semicolon_item_end(trees, i + 1);
            }
            _ => {}
        }
        // Any other brace-delimited macro statement (`configure! { .. }`, also through a path such
        // as `crate::configure! { .. }`) takes no `;`. The keywords above are reserved, so they
        // never start a macro path.
        let path_end = simple_path_end(trees, i);
        if matches!(trees.get(path_end), Some(TokenTree::Punct(p)) if p.as_char() == '!')
            && matches!(trees.get(path_end + 1), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace)
        {
            return Some(path_end + 1);
        }
    }
    if matches!(trees.get(i), Some(TokenTree::Punct(p)) if p.as_char() == '\'')
        && matches!(trees.get(i + 1), Some(TokenTree::Ident(_)))
        && matches!(trees.get(i + 2), Some(TokenTree::Punct(p)) if p.as_char() == ':')
    {
        return match trees.get(i + 3) {
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace => Some(i + 3),
            Some(TokenTree::Ident(ident))
                if matches!(ident.to_string().as_str(), "loop" | "while" | "for") =>
            {
                control_flow_block_end(trees, i + 4)
            }
            _ => None,
        };
    }
    let item_start = skip_forward_over_item_modifiers(trees, i);
    if let Some(TokenTree::Ident(ident)) = trees.get(item_start)
        && matches!(
            ident.to_string().as_str(),
            "struct" | "enum" | "union" | "trait"
        )
    {
        return braced_or_semicolon_item_end(trees, item_start + 1);
    }
    // A foreign block (`extern "C" { .. }`, `extern { .. }`) or an `async { .. }` statement is just
    // a brace after its modifiers and takes no `;`. `unsafe extern "C" { .. }` already ends through
    // the `unsafe` branch above.
    if matches!(trees.get(item_start), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace)
    {
        return Some(item_start);
    }
    None
}

/// The end of a `struct`/`enum`/`union`/`trait` item's declaration starting
/// right after its own keyword at `i`. A struct/enum/union with a braced
/// body (`struct Foo { field: T }`), or a trait, ends at that brace with NO
/// trailing `;`; a tuple struct (`struct Foo(T);`) or unit struct (`struct
/// Foo;`) ends at a `;` instead — both shapes are handled here since the
/// caller cannot know which one it's looking at without scanning.
///
/// Tracks angle-bracket depth the same way [`simple_impl_body_index`] does
/// (a braced const-generic default in the item's own generics, or its
/// implementing type, isn't mistaken for its body) and skips a `->` arrow
/// as one atomic unit for the identical reason
/// [`simple_fn_body_index`]'s return-type loop does (a `where T: Fn() ->
/// U` clause on the item itself is scanned directly here; an associated
/// function's own arrow, inside the item's body, is never reached — the
/// body is nested inside the Brace group this loop simply returns at).
pub(super) fn braced_or_semicolon_item_end(trees: &[TokenTree], mut i: usize) -> Option<usize> {
    let mut angle_depth: i32 = 0;
    loop {
        match trees.get(i) {
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace && angle_depth == 0 => {
                return Some(i);
            }
            Some(TokenTree::Punct(p)) if p.as_char() == ';' && angle_depth == 0 => {
                return Some(i);
            }
            Some(TokenTree::Punct(p))
                if p.as_char() == '-'
                    && matches!(trees.get(i + 1), Some(TokenTree::Punct(p2)) if p2.as_char() == '>') =>
            {
                i += 2;
            }
            Some(TokenTree::Punct(p)) if p.as_char() == '<' => {
                angle_depth += 1;
                i += 1;
            }
            Some(TokenTree::Punct(p)) if p.as_char() == '>' => {
                angle_depth -= 1;
                if angle_depth < 0 {
                    return None;
                }
                i += 1;
            }
            Some(
                TokenTree::Ident(_)
                | TokenTree::Punct(_)
                | TokenTree::Literal(_)
                | TokenTree::Group(_),
            ) => {
                i += 1;
            }
            _ => return None,
        }
    }
}

/// For `[<generics>] <Type>` or `[<generics>] <Trait> for <Type> [where
/// ...]` starting right after the `impl` keyword at `trees[impl_index]`,
/// return the index of the body's brace group.
///
/// Scans forward token by token rather than parsing the shape explicitly —
/// real `impl` syntax never puts a brace group anywhere before its own body
/// (paths, bounds, and `where` clauses don't use one) — with one exception:
/// a braced const-generic default nested inside the generic parameter list
/// or the implementing type (`impl<const N: usize> Foo<{ N + 1 }>`), the
/// same ambiguity `simple_fn_body_index`'s return-type loop guards against.
/// Angle-bracket depth is tracked for exactly that reason: only a Brace
/// group seen at depth 0 is treated as the body.
pub(super) fn simple_impl_body_index(trees: &[TokenTree], impl_index: usize) -> Option<usize> {
    let mut i = impl_index + 1;
    let mut angle_depth: i32 = 0;
    loop {
        match trees.get(i) {
            Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace && angle_depth == 0 => {
                return Some(i);
            }
            // `->` is two puncts; its `>` is not a closing angle bracket.
            Some(TokenTree::Punct(p))
                if p.as_char() == '-'
                    && matches!(trees.get(i + 1), Some(TokenTree::Punct(p2)) if p2.as_char() == '>') =>
            {
                i += 2;
            }
            Some(TokenTree::Punct(p)) if p.as_char() == '<' => {
                angle_depth += 1;
                i += 1;
            }
            Some(TokenTree::Punct(p)) if p.as_char() == '>' => {
                angle_depth -= 1;
                if angle_depth < 0 {
                    return None;
                }
                i += 1;
            }
            Some(
                TokenTree::Ident(_)
                | TokenTree::Punct(_)
                | TokenTree::Literal(_)
                | TokenTree::Group(_),
            ) => {
                i += 1;
            }
            _ => return None,
        }
    }
}

/// For `fn <name>(<params>) [-> <plain return type>] { <body> }` starting at
/// `trees[fn_index]` (the `fn` keyword itself), return the index of the
/// body's brace group.
///
/// Deliberately narrow: the name must be a single identifier (no generics),
/// the parameter list must be one parenthesized group, and an optional
/// return type must be built only from idents/`::`/`<`/`>`/`&`/lifetimes/
/// literals with no delimited group of its own (so `Vec<EdgeRoute>` and
/// similar plain paths resolve, but a `where` clause, a const-generic
/// default, or any other shape does not). Returning `None` for anything
/// outside this shape is the safe choice: forward-scanning for "the next
/// brace group" without it risks finding a LATER, unrelated item's body
/// instead of this function's own (e.g. a body-less `fn foo();` followed by
/// `mod bar { ... }` — the naive scan would treat `bar`'s body as `foo`'s).
pub(super) fn simple_fn_body_index(trees: &[TokenTree], fn_index: usize) -> Option<usize> {
    let mut i = fn_index + 1;
    if !matches!(trees.get(i), Some(TokenTree::Ident(_))) {
        return None;
    }
    i += 1;
    // Tolerate a generic parameter list (`<T, U: Bound<V>>`) between the name and the parameters.
    if matches!(trees.get(i), Some(TokenTree::Punct(p)) if p.as_char() == '<') {
        let mut depth: i32 = 0;
        loop {
            match trees.get(i) {
                // `->` (as in `<T: Fn() -> U>`) is two puncts. Its `>` must not close an angle
                // bracket, or the loop ends early and a plain generic function returns `None`.
                Some(TokenTree::Punct(p))
                    if p.as_char() == '-'
                        && matches!(trees.get(i + 1), Some(TokenTree::Punct(p2)) if p2.as_char() == '>') =>
                {
                    i += 2;
                }
                Some(TokenTree::Punct(p)) if p.as_char() == '<' => {
                    depth += 1;
                    i += 1;
                }
                Some(TokenTree::Punct(p)) if p.as_char() == '>' => {
                    depth -= 1;
                    i += 1;
                    if depth == 0 {
                        break;
                    }
                }
                Some(
                    TokenTree::Ident(_)
                    | TokenTree::Punct(_)
                    | TokenTree::Literal(_)
                    | TokenTree::Group(_),
                ) => {
                    i += 1;
                }
                _ => return None,
            }
            if depth < 0 {
                return None;
            }
        }
    }
    if !matches!(trees.get(i), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis)
    {
        return None;
    }
    i += 1;
    if matches!(trees.get(i), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace) {
        return Some(i);
    }
    // A return type (`-> T`), a `where` clause, or both are a token run that ends at the body's
    // brace.
    let starts_return_type_or_where = matches!(trees.get(i), Some(TokenTree::Punct(p)) if p.as_char() == '-')
        && matches!(trees.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '>');
    let starts_where_only = matches!(trees.get(i), Some(TokenTree::Ident(id)) if id == "where");
    if starts_return_type_or_where || starts_where_only {
        if starts_return_type_or_where {
            i += 2;
        }
        // A braced const-generic argument (`fn wire() -> R<{ 1 + 2 }>`) is a brace group inside
        // `<...>`. Track angle depth so only a brace at depth 0 ends the loop.
        let mut angle_depth: i32 = 0;
        loop {
            match trees.get(i) {
                Some(TokenTree::Group(g))
                    if g.delimiter() == Delimiter::Brace && angle_depth == 0 =>
                {
                    return Some(i);
                }
                // `->` (as in `impl Fn() -> T`) is two puncts. Its `>` must not close an angle
                // bracket, or the `angle_depth < 0` guard returns `None`.
                Some(TokenTree::Punct(p))
                    if p.as_char() == '-'
                        && matches!(trees.get(i + 1), Some(TokenTree::Punct(p2)) if p2.as_char() == '>') =>
                {
                    i += 2;
                }
                Some(TokenTree::Punct(p)) if p.as_char() == '<' => {
                    angle_depth += 1;
                    i += 1;
                }
                Some(TokenTree::Punct(p)) if p.as_char() == '>' => {
                    angle_depth -= 1;
                    if angle_depth < 0 {
                        return None;
                    }
                    i += 1;
                }
                // A top-level `;` ends a bodyless declaration (`fn disabled() -> ();` in a trait).
                // Scanning past it would take a later item's brace as this function's body.
                Some(TokenTree::Punct(p)) if p.as_char() == ';' && angle_depth == 0 => {
                    return None;
                }
                // A non-brace group, or a brace inside `<...>`, belongs to the return type or
                // `where` clause: `-> ()`, `-> [T; N]`, `-> R<{ 1 + 2 }>`.
                Some(
                    TokenTree::Ident(_)
                    | TokenTree::Punct(_)
                    | TokenTree::Literal(_)
                    | TokenTree::Group(_),
                ) => i += 1,
                _ => return None,
            }
        }
    }
    None
}

/// Whether the tokens immediately preceding `trees[item_index]` form one or
/// more attributes (`#[...]`), at least one of which is a `#[cfg(...)]` that
/// [`eval_cfg_meta`]'s own predicate grammar resolves as definitely false —
/// the token-level counterpart [`collect_registrations`] needs since it
/// walks a raw `TokenStream`, never a `syn::Attribute` list.
///
/// [`eval_cfg_meta`]: super::attrs::eval_cfg_meta
pub(super) fn preceding_cfg_excludes(
    trees: &[TokenTree],
    item_index: usize,
    default_features: &BTreeSet<String>,
) -> bool {
    let mut i = item_index;
    while i >= 2 {
        let Some(TokenTree::Group(bracket)) = trees.get(i - 1) else {
            break;
        };
        if bracket.delimiter() != Delimiter::Bracket {
            break;
        }
        let Some(TokenTree::Punct(hash)) = trees.get(i - 2) else {
            break;
        };
        if hash.as_char() != '#' {
            break;
        }
        if cfg_attribute_group_is_false(bracket, default_features) {
            return true;
        }
        i -= 2;
    }
    false
}

/// Whether `group` — the bracketed contents of one `#[...]` attribute — is a
/// `cfg(...)` whose predicate resolves as definitely false, using the same
/// grammar and safe-direction fallback (unparseable stays *true*, i.e. not
/// excluded) as [`eval_cfg_meta`] — or an active `#[cfg_attr(condition,
/// cfg(inner), ...)]` whose injected `cfg(...)` resolves as definitely
/// false the same way [`cfg_attr_injects_a_false_cfg`] does at the
/// `syn::Attribute` level. Every other cfg-check in [`collect_registrations`]
/// (`mod` detection, the bare-`Group` catch-all, the statement-level
/// `edge_routes![]` check, [`skip_leading_cfg_attrs`]'s statement-skip
/// suppression) goes through [`preceding_cfg_excludes`] or
/// [`skip_leading_cfg_attrs`], both built on this one function — without
/// this, a `cfg_attr`-injected exclusion on an inline `mod` was invisible to
/// the TOKEN-level registration walk even after [`attr_cfg_excludes`] fixed
/// every AST-level one, so `#[cfg_attr(feature = "outer", cfg(feature =
/// "inner"))] mod premium { edge_routes![show]; }` with only `outer` on
/// still credited `show` as registered (Codex review on #2739, round 33,
/// P2).
///
/// [`eval_cfg_meta`]: super::attrs::eval_cfg_meta
/// [`attr_cfg_excludes`]: super::attrs::attr_cfg_excludes
pub(super) fn cfg_attribute_group_is_false(
    group: &proc_macro2::Group,
    default_features: &BTreeSet<String>,
) -> bool {
    let inner: Vec<TokenTree> = group.stream().into_iter().collect();
    let (Some(TokenTree::Ident(ident)), Some(TokenTree::Group(payload))) =
        (inner.first(), inner.get(1))
    else {
        return false;
    };
    if payload.delimiter() != Delimiter::Parenthesis {
        return false;
    }
    if ident == "cfg" {
        return syn::parse2::<CfgPredicate>(payload.stream())
            .is_ok_and(|pred| !pred.eval(default_features));
    }
    if ident == "cfg_attr" {
        return syn::parse2::<syn::Meta>(group.stream())
            .ok()
            .and_then(|meta| match meta {
                syn::Meta::List(list) if list.path.is_ident("cfg_attr") => Some(list),
                _ => None,
            })
            .is_some_and(|list| cfg_attr_injects_a_false_cfg(&list, default_features));
    }
    false
}

/// Resolve one registration entry against `module_path`, the module the
/// `edge_routes![...]` invocation is written in, returning every reading
/// worth trying — `is_registered` matches if any of them names the function.
///
/// Cargo's own path rules: a leading `self` names that module itself, so it
/// is dropped in favor of `module_path`; a leading `super` (repeatable) goes
/// up one level of `module_path` per occurrence. Either way, a resolution
/// that bottoms out at the crate root is written back out with an explicit
/// `crate` prefix (`super::show` from module `admin` becomes `crate::show`,
/// not bare `show`) so [`is_registered`]'s exact-equality match — not the
/// looser bare-entry rule — is what decides it. `self`/`super` are unambiguous,
/// so each resolves to exactly one candidate.
///
/// Anything else — `crate`, a crate-name-qualified path, a real module path,
/// a plain relative child-module reference, or no qualifier at all — is kept
/// as its own single candidate, unresolved. A plain qualified entry
/// (`v1::show`, no `self`/`super`/`crate`/crate-name prefix) is genuinely
/// ambiguous without full symbol resolution: real Rust would resolve it
/// against the invocation's local scope first, which can be a child module
/// of `module_path` — but trying that reading *in addition to* the as-written
/// one, tried once, produced a real false positive: with a genuine top-level
/// `v1::show` AND a nested `api::v1::show`, an entry `v1::show` written
/// inside `mod api` would then satisfy both, hiding a real "unregistered"
/// warning for whichever one Rust does not actually mean (Codex review on
/// #2739, round 6, P2, reverting round 5's attempt at this). Leaving it
/// unresolved keeps the scanner's documented safe direction: a relative
/// reference like this reports as an extra false-positive "unregistered"
/// warning instead.
///
/// [`is_registered`]: super::is_registered
pub(super) fn registration_candidates(entry: &str, module_path: &[String]) -> Vec<String> {
    // A leading `::` (`::my_crate::show`) means the same as `my_crate::show`. Left in place it
    // splits off an empty first segment that `is_registered` never matches.
    let entry = entry.strip_prefix("::").unwrap_or(entry);
    let segments: Vec<&str> = entry.split("::").collect();
    let (mut base, rest): (Vec<String>, &[&str]) = match segments.first().copied() {
        Some("self") => (module_path.to_vec(), &segments[1..]),
        Some("super") => {
            let mut base = module_path.to_vec();
            let mut rest: &[&str] = &segments;
            while rest.first().copied() == Some("super") {
                base.pop();
                rest = &rest[1..];
            }
            (base, rest)
        }
        _ => return vec![entry.to_owned()],
    };
    if base.is_empty() {
        base.push("crate".to_owned());
    }
    base.extend(rest.iter().map(|s| (*s).to_owned()));
    vec![base.join("::")]
}

/// Split a macro argument list on top-level commas and keep each entry's full
/// path text, so `handlers::greet, note,` yields `["handlers::greet",
/// "note"]`.
pub(super) fn registered_idents(stream: &TokenStream) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for tree in stream.clone() {
        match tree {
            TokenTree::Punct(p) if p.as_char() == ',' => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            TokenTree::Punct(p) if p.as_char() == ':' => current.push(':'),
            TokenTree::Ident(ident) => current.push_str(&ident.to_string()),
            _ => {}
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}
