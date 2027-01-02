//! Route attribution: cfg-gated expression ends.

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::collections::HashMap;

use super::bindings::skip_expr;
use super::route_cfg::find_fn_body;

/// A `(line, column)` source position.
pub(super) type Pos = (usize, usize);

/// The end of the node that each outer `cfg` or `cfg_attr` attribute gates,
/// keyed by the position of its `#`.
pub(super) type Gates = HashMap<Pos, Pos>;

/// Read the gated nodes of a file from its `syn` AST.
///
/// The map is empty when `syn` cannot parse the file. Then the token reader
/// ([`skip_gated`]) finds each end. A macro body is read as statements or
/// as a list of expressions when it parses as one. Otherwise the token reader
/// reads it.
pub(super) fn gate_ends(stream: &TokenStream) -> Gates {
    let mut visitor = GateVisitor::default();
    if let Ok(file) = syn::parse2::<syn::File>(stream.clone()) {
        syn::visit::Visit::visit_file(&mut visitor, &file);
    }
    visitor.ends
}

/// The position of a span's start.
pub(super) fn start_of(span: proc_macro2::Span) -> Pos {
    let at = span.start();
    (at.line, at.column)
}

/// The end of the last token of `node`.
pub(super) fn end_of(node: &impl quote::ToTokens) -> Option<Pos> {
    let at = node.to_token_stream().into_iter().last()?.span().end();
    Some((at.line, at.column))
}

/// Collects [`Gates`] from a `syn` AST.
#[derive(Default)]
pub(super) struct GateVisitor {
    ends: Gates,
}

impl GateVisitor {
    /// Record the end of `node` for each `cfg` or `cfg_attr` in `attrs`. The
    /// visit goes outside in, so the largest node that starts at an
    /// attribute keeps it.
    fn gate(&mut self, attrs: &[syn::Attribute], node: &impl quote::ToTokens) {
        let mut end = None;
        for attr in attrs {
            let is_cfg = attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr");
            if !is_cfg || !matches!(attr.style, syn::AttrStyle::Outer) {
                continue;
            }
            let Some(node_end) = end.or_else(|| end_of(node)) else {
                return;
            };
            end = Some(node_end);
            self.ends
                .entry(start_of(attr.pound_token.spans[0]))
                .or_insert(node_end);
        }
    }
}

/// The outer attributes of a node with one of `variants`.
macro_rules! attrs_of {
    ($node:expr, $ty:ident, [$($variant:ident),* $(,)?]) => {
        match $node {
            $(syn::$ty::$variant(inner) => inner.attrs.as_slice(),)*
            _ => &[],
        }
    };
}

pub(super) const fn expr_attrs(expr: &syn::Expr) -> &[syn::Attribute] {
    attrs_of!(
        expr,
        Expr,
        [
            Array, Assign, Async, Await, Binary, Block, Break, Call, Cast, Closure, Const,
            Continue, Field, ForLoop, Group, If, Index, Infer, Let, Lit, Loop, Macro, Match,
            MethodCall, Paren, Path, Range, RawAddr, Reference, Repeat, Return, Struct, Try,
            TryBlock, Tuple, Unary, Unsafe, While, Yield,
        ]
    )
}

pub(super) const fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    attrs_of!(
        item,
        Item,
        [
            Const,
            Enum,
            ExternCrate,
            Fn,
            ForeignMod,
            Impl,
            Macro,
            Mod,
            Static,
            Struct,
            Trait,
            TraitAlias,
            Type,
            Union,
            Use,
        ]
    )
}

impl<'ast> syn::visit::Visit<'ast> for GateVisitor {
    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        // The statement holds its `;`, so it is the larger node.
        let attrs = match stmt {
            syn::Stmt::Local(local) => local.attrs.as_slice(),
            syn::Stmt::Item(item) => item_attrs(item),
            syn::Stmt::Expr(expr, _) => expr_attrs(expr),
            syn::Stmt::Macro(mac) => mac.attrs.as_slice(),
        };
        self.gate(attrs, stmt);
        syn::visit::visit_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        self.gate(expr_attrs(expr), expr);
        syn::visit::visit_expr(self, expr);
    }

    fn visit_item(&mut self, item: &'ast syn::Item) {
        self.gate(item_attrs(item), item);
        syn::visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        self.gate(attrs_of!(item, ImplItem, [Const, Fn, Type, Macro]), item);
        syn::visit::visit_impl_item(self, item);
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        self.gate(attrs_of!(item, TraitItem, [Const, Fn, Type, Macro]), item);
        syn::visit::visit_trait_item(self, item);
    }

    fn visit_foreign_item(&mut self, item: &'ast syn::ForeignItem) {
        self.gate(
            attrs_of!(item, ForeignItem, [Fn, Static, Type, Macro]),
            item,
        );
        syn::visit::visit_foreign_item(self, item);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.gate(&arm.attrs, arm);
        syn::visit::visit_arm(self, arm);
    }

    fn visit_field_value(&mut self, field: &'ast syn::FieldValue) {
        self.gate(&field.attrs, field);
        syn::visit::visit_field_value(self, field);
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        self.gate(&field.attrs, field);
        syn::visit::visit_field(self, field);
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        self.gate(&variant.attrs, variant);
        syn::visit::visit_variant(self, variant);
    }

    /// Read a macro body as Rust when it parses as Rust. An `html!` or
    /// `html_lazy!` body is markup, and a `macro_rules!` body holds templates,
    /// so neither is read.
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        use syn::parse::Parser as _;
        let name = mac.path.segments.last().map(|seg| seg.ident.to_string());
        if matches!(name.as_deref(), Some("html" | "html_lazy" | "macro_rules")) {
            return;
        }
        if let Ok(stmts) = syn::Block::parse_within.parse2(mac.tokens.clone()) {
            for stmt in &stmts {
                self.visit_stmt(stmt);
            }
        } else if let Ok(exprs) =
            syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated
                .parse2(mac.tokens.clone())
        {
            for expr in &exprs {
                self.visit_expr(expr);
            }
        }
    }
}

/// The index past the node that the attribute at `trees[i]` gates. `gates`
/// gives its end. Without an entry, [`skip_gated`] finds it.
pub(super) fn gated_end(trees: &[TokenTree], i: usize, gates: &Gates) -> usize {
    let Some(&end) = gates.get(&start_of(trees[i].span())) else {
        return skip_gated(trees, i + 2);
    };
    let from = (i + 2).min(trees.len());
    trees[from..]
        .iter()
        .position(|tree| start_of(tree.span()) >= end)
        .map_or(trees.len(), |at| from + at)
}

/// Skip the statement, match arm, field or item after an attribute, from
/// `start`.
///
/// - An `fn` item ends after its body.
/// - A match arm (a `=>` comes before any `;`) ends after its body: a block,
///   or an expression up to its `,`. Its pattern (`A | B`, `V { a } if …`)
///   does not matter.
/// - Anything else ends as [`skip_expr`] says.
pub(super) fn skip_gated(trees: &[TokenTree], start: usize) -> usize {
    let mut i = start;
    // Skip the other attributes and qualifiers of the item.
    while let Some(tree) = trees.get(i) {
        match tree {
            TokenTree::Punct(p) if p.as_char() == '#' => i += 2,
            TokenTree::Ident(id)
                if ["pub", "async", "const", "unsafe"]
                    .iter()
                    .any(|kw| id == kw) =>
            {
                i += 1;
            }
            // `pub(crate)`.
            TokenTree::Group(g) if g.delimiter() == Delimiter::Parenthesis && i > start => i += 1,
            _ => break,
        }
    }
    if matches!(trees.get(i), Some(TokenTree::Ident(id)) if *id == "fn") {
        return find_fn_body(trees, i + 1).map_or(trees.len(), |body| body + 1);
    }
    if let Some(arrow) = arm_arrow(trees, i) {
        let body = arrow + 2;
        // A block body ends the arm, unless a postfix expression goes on
        // past it (`{ rows }.into_iter()`, `{ x }?`).
        let block_ends_arm = matches!(trees.get(body), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace)
            && !matches!(trees.get(body + 1), Some(TokenTree::Punct(p)) if p.as_char() == '.' || p.as_char() == '?');
        if block_ends_arm {
            let end = body + 1;
            return end
                + usize::from(
                    matches!(trees.get(end), Some(TokenTree::Punct(p)) if p.as_char() == ','),
                );
        }
        return skip_expr(trees, body, false);
    }
    // A `<` opens generics after these keywords; elsewhere it can be a `<`
    // comparison.
    let has_generics = matches!(trees.get(i), Some(TokenTree::Ident(id))
        if ["let", "impl", "struct", "enum", "union", "trait", "type"].iter().any(|kw| id == kw));
    skip_expr(trees, i, has_generics)
}

/// The index of the `=>` of a match arm that starts at `trees[start]`: the
/// first `=>` at this level before any `;`. A statement or a field has none.
pub(super) fn arm_arrow(trees: &[TokenTree], start: usize) -> Option<usize> {
    for at in start..trees.len() {
        let TokenTree::Punct(p) = &trees[at] else {
            continue;
        };
        match p.as_char() {
            ';' => return None,
            '=' if p.spacing() == proc_macro2::Spacing::Joint
                && matches!(trees.get(at + 1), Some(TokenTree::Punct(q)) if q.as_char() == '>') =>
            {
                return Some(at);
            }
            _ => {}
        }
    }
    None
}
