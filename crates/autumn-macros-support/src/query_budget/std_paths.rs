//! Standard library paths, scopes and names.

use std::collections::HashMap;
use std::rc::Rc;
use syn::visit::Visit;
use syn::{Block, Expr, ExprCall, ItemFn, Pat, Stmt, Type};

use super::helpers::{block_tail, peel_parens};
use super::shape::type_infers;
use super::surface::CARRIER_TYPES;

/// Methods that give a `&mut` into their receiver without a `_mut` or
/// `as_mut` name: `map.entry(k).or_default()`, `slot.get_or_insert_with(f)`,
/// `deque.make_contiguous()`.
pub(super) const BORROW_MUT_METHODS: &[&str] = &[
    "entry",
    "insert",
    "make_contiguous",
    "get_or_insert_default",
    "leak",
    // A `Mutex` or `RwLock` guard writes into its lock.
    "lock",
    "try_lock",
    "blocking_lock",
    "write",
    "try_write",
    "blocking_write",
    "or_default",
    "or_insert",
    "or_insert_with",
    "or_insert_with_key",
    "get_or_insert",
    "get_or_insert_with",
    "insert_entry",
];

/// Module names on a path to a std item: `std::collections::HashMap`,
/// `std::mem::drop`, `alloc::vec!`.
pub(super) const STD_PATH: &[&str] = &[
    "std",
    "core",
    "alloc",
    "collections",
    "vec",
    "vec_deque",
    "hash_map",
    "hash_set",
    "btree_map",
    "btree_set",
    "binary_heap",
    "linked_list",
    "option",
    "result",
    "Option",
    "Result",
    "sync",
    "rc",
    "boxed",
    "mem",
    "indexmap",
    "map",
    "set",
];

/// Is every segment of `path` before the last a std module? A bare name
/// is std unless the handler body defines it.
pub(super) fn std_prefix(path: &syn::Path) -> bool {
    let n = path.segments.len().saturating_sub(1);
    // `vec::Vec` may name a module-level alias: only `std`, `core` or
    // `alloc` roots a std path.
    if n > 0 && !std_rooted(path) {
        return false;
    }
    path.segments
        .iter()
        .take(n)
        .all(|s| STD_PATH.contains(&s.ident.to_string().as_str()))
}

/// Does `path` start with `std`, `core` or `alloc`?
pub(super) fn std_rooted(path: &syn::Path) -> bool {
    path.segments
        .first()
        .is_some_and(|s| s.ident == "std" || s.ident == "core" || s.ident == "alloc")
}

/// Is every segment of `path` before its last two a std module? The
/// owner of `std::collections::HashMap::new` is std; that of
/// `custom::Vec::new` is not.
pub(super) fn std_owner(path: &syn::Path) -> bool {
    let n = path.segments.len().saturating_sub(2);
    if n > 0 && !std_rooted(path) {
        return false;
    }
    path.segments
        .iter()
        .take(n)
        .all(|s| STD_PATH.contains(&s.ident.to_string().as_str()))
}

/// The names in scope at each call, macro, type and pattern of `body`, by
/// address: the items of each block around it.
pub(super) fn item_scopes(body: &Block) -> HashMap<usize, Rc<Vec<String>>> {
    struct Scopes {
        stack: Vec<Rc<Vec<String>>>,
        map: HashMap<usize, Rc<Vec<String>>>,
    }
    impl Scopes {
        fn record<T>(&mut self, node: &T) {
            if let Some(top) = self.stack.last() {
                self.map
                    .insert(std::ptr::from_ref(node).addr(), Rc::clone(top));
            }
        }
    }
    impl<'a> Visit<'a> for Scopes {
        fn visit_block(&mut self, b: &'a Block) {
            let own = block_items(b);
            let scope = match self.stack.last() {
                Some(top) if own.is_empty() => Rc::clone(top),
                top => Rc::new(
                    top.map(|t| t.to_vec())
                        .unwrap_or_default()
                        .into_iter()
                        .chain(own)
                        .collect(),
                ),
            };
            self.stack.push(scope);
            syn::visit::visit_block(self, b);
            self.stack.pop();
        }
        fn visit_expr_call(&mut self, c: &'a ExprCall) {
            self.record(c);
            syn::visit::visit_expr_call(self, c);
        }
        fn visit_macro(&mut self, m: &'a syn::Macro) {
            self.record(m);
            syn::visit::visit_macro(self, m);
        }
        fn visit_type(&mut self, t: &'a Type) {
            self.record(t);
            syn::visit::visit_type(self, t);
        }
        fn visit_pat(&mut self, p: &'a Pat) {
            self.record(p);
            syn::visit::visit_pat(self, p);
        }
    }
    let mut scopes = Scopes {
        stack: Vec::new(),
        map: HashMap::new(),
    };
    scopes.visit_block(body);
    scopes.map
}

/// The names that the items of `block` itself define or import.
pub(super) fn block_items(block: &Block) -> Vec<String> {
    block
        .stmts
        .iter()
        .filter(|stmt| matches!(stmt, Stmt::Item(_)))
        .flat_map(|stmt| item_names(|v| v.visit_stmt(stmt)))
        .collect()
}

/// The names that the items `visit` reaches define or import:
/// `macro_rules! vec`, `fn drop`, `struct Vec`, `use x::format as fmt`
/// (`fmt`). A glob import gives `*`.
pub(super) fn item_names(visit: impl FnOnce(&mut dyn for<'a> Visit<'a>)) -> Vec<String> {
    struct Names(Vec<String>);
    impl<'a> Visit<'a> for Names {
        fn visit_item_macro(&mut self, m: &'a syn::ItemMacro) {
            if let Some(ident) = &m.ident {
                self.0.push(ident.to_string());
            }
        }
        fn visit_item_fn(&mut self, f: &'a ItemFn) {
            self.0.push(f.sig.ident.to_string());
        }
        fn visit_item_struct(&mut self, s: &'a syn::ItemStruct) {
            self.0.push(s.ident.to_string());
        }
        fn visit_item_enum(&mut self, e: &'a syn::ItemEnum) {
            self.0.push(e.ident.to_string());
        }
        fn visit_item_union(&mut self, u: &'a syn::ItemUnion) {
            self.0.push(u.ident.to_string());
        }
        fn visit_item_trait(&mut self, t: &'a syn::ItemTrait) {
            self.0.push(t.ident.to_string());
        }
        fn visit_item_const(&mut self, c: &'a syn::ItemConst) {
            self.0.push(c.ident.to_string());
        }
        fn visit_item_static(&mut self, st: &'a syn::ItemStatic) {
            self.0.push(st.ident.to_string());
        }
        fn visit_item_mod(&mut self, m: &'a syn::ItemMod) {
            self.0.push(m.ident.to_string());
        }
        fn visit_item_extern_crate(&mut self, c: &'a syn::ItemExternCrate) {
            let name = c.rename.as_ref().map_or(&c.ident, |(_, rename)| rename);
            self.0.push(name.to_string());
        }
        fn visit_item_type(&mut self, t: &'a syn::ItemType) {
            self.0.push(t.ident.to_string());
        }
        fn visit_use_name(&mut self, u: &'a syn::UseName) {
            self.0.push(u.ident.to_string());
        }
        fn visit_use_rename(&mut self, u: &'a syn::UseRename) {
            self.0.push(u.rename.to_string());
        }
        // A glob import may define any name.
        fn visit_use_glob(&mut self, _: &'a syn::UseGlob) {
            self.0.push("*".to_string());
        }
    }
    let mut names = Names(Vec::new());
    visit(&mut names);
    names.0
}

/// Does an item in scope define or import `name`?
pub(super) fn shadows(shadowed: &[String], name: &str) -> bool {
    shadowed.iter().any(|n| n == name || n == "*")
}

/// The value a place is inside: `x` for `*x`, `x.field`, `x[i]`.
pub(super) fn place_base(place: &Expr) -> &Expr {
    match place {
        Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => place_base(&u.expr),
        Expr::Field(f) => place_base(&f.base),
        Expr::Index(i) => place_base(&i.expr),
        Expr::Paren(p) => place_base(&p.expr),
        other => other,
    }
}

/// `value.member`, built as a node so that no operator in `value` binds
/// the member instead.
pub(super) fn field_of(value: &Expr, member: syn::Member) -> Expr {
    Expr::Field(syn::ExprField {
        attrs: Vec::new(),
        base: Box::new(value.clone()),
        dot_token: syn::token::Dot::default(),
        member,
    })
}

/// Do `a` and `b` have the same tokens?
pub(super) fn same_tokens(a: &impl quote::ToTokens, b: &impl quote::ToTokens) -> bool {
    a.to_token_stream().to_string() == b.to_token_stream().to_string()
}

/// The names a pattern binds by `ref` or `ref mut`.
pub(super) fn ref_names(pat: &Pat) -> Vec<String> {
    struct Names(Vec<String>);
    impl<'a> Visit<'a> for Names {
        fn visit_pat_ident(&mut self, p: &'a syn::PatIdent) {
            if p.by_ref.is_some() {
                self.0.push(p.ident.to_string());
            }
            syn::visit::visit_pat_ident(self, p);
        }
        fn visit_expr(&mut self, _: &'a Expr) {}
    }
    let mut names = Names(Vec::new());
    names.visit_pat(pat);
    names.0
}

/// The type a turbofish gives a std constructor: `Result<T, E>` for
/// `Ok::<T, E>(x)`, `Option<T>` for `Some::<T>(x)` and `None::<T>`, and
/// `Vec<T>` for `Vec::<T>::new()`. `None` when a type is left to inference
/// (`_`).
pub(super) fn constructor_type(e: &Expr) -> Option<Type> {
    let (path, called) = match peel_parens(e) {
        Expr::Call(call) => match &*call.func {
            Expr::Path(p) => (&p.path, true),
            _ => return None,
        },
        Expr::Path(p) => (&p.path, false),
        _ => return None,
    };
    let mut segments = path.segments.iter().rev();
    let last = segments.next()?;
    let owner = segments.next();
    let args = [Some(last), owner]
        .into_iter()
        .flatten()
        .find_map(|s| match &s.arguments {
            syn::PathArguments::AngleBracketed(a) => Some(a),
            _ => None,
        })?;
    let types: Vec<&Type> = args
        .args
        .iter()
        .filter_map(|a| match a {
            syn::GenericArgument::Type(t) => Some(t),
            _ => None,
        })
        .collect();
    let infers = types.iter().any(|ty| type_infers(ty));
    if infers {
        return None;
    }
    let name = last.ident.to_string();
    match (name.as_str(), called, types.as_slice()) {
        ("Some", true, [t]) | ("None", false, [t]) => Some(syn::parse_quote!(Option<#t>)),
        ("Ok" | "Err", true, [t, e]) => Some(syn::parse_quote!(Result<#t, #e>)),
        ("new" | "with_capacity" | "default" | "from" | "from_iter", true, [_, ..]) => {
            let owner = owner?;
            // `custom::Vec::<T>::new()` is a user type.
            if !std_owner(path) {
                return None;
            }
            let collection = &owner.ident;
            CARRIER_TYPES
                .contains(&collection.to_string().as_str())
                .then(|| syn::parse_quote!(#collection<#(#types),*>))
        }
        _ => None,
    }
}

/// The values an `if`, `match`, block or loop can give: [`branch_tails`],
/// and every `break` value that leaves a loop or a labeled block.
pub(super) fn value_tails(e: &Expr) -> Vec<&Expr> {
    match peel_parens(e) {
        Expr::Unsafe(u) => block_tail(&u.block).into_iter().collect(),
        Expr::Loop(l) => break_values(&l.body, l.label.as_ref(), true),
        Expr::Block(b) => {
            let mut tails: Vec<&Expr> = block_tail(&b.block).into_iter().collect();
            if b.label.is_some() {
                tails.extend(break_values(&b.block, b.label.as_ref(), false));
            }
            tails
        }
        other => branch_tails(other).unwrap_or_default(),
    }
}

/// The values of the `break`s in `body` that leave its loop (`unlabeled`)
/// or the frame with `label`. A `break` in a closure or `async` block
/// cannot leave it.
pub(super) fn break_values<'a>(
    body: &'a Block,
    label: Option<&syn::Label>,
    unlabeled: bool,
) -> Vec<&'a Expr> {
    struct Breaks<'a> {
        label: Option<String>,
        unlabeled: bool,
        nested: usize,
        found: Vec<&'a Expr>,
    }
    impl Breaks<'_> {
        fn nested_loop(&mut self, f: impl FnOnce(&mut Self)) {
            self.nested += 1;
            f(self);
            self.nested -= 1;
        }
    }
    impl<'a> Visit<'a> for Breaks<'a> {
        fn visit_expr_break(&mut self, b: &'a syn::ExprBreak) {
            let hits = match &b.label {
                Some(l) => self.label.as_deref() == Some(l.ident.to_string().as_str()),
                None => self.unlabeled && self.nested == 0,
            };
            if hits && let Some(value) = &b.expr {
                self.found.push(value);
            }
            syn::visit::visit_expr_break(self, b);
        }
        fn visit_expr_loop(&mut self, l: &'a syn::ExprLoop) {
            self.nested_loop(|s| syn::visit::visit_expr_loop(s, l));
        }
        fn visit_expr_while(&mut self, w: &'a syn::ExprWhile) {
            self.nested_loop(|s| syn::visit::visit_expr_while(s, w));
        }
        fn visit_expr_for_loop(&mut self, f: &'a syn::ExprForLoop) {
            self.nested_loop(|s| syn::visit::visit_expr_for_loop(s, f));
        }
        fn visit_expr_closure(&mut self, _: &'a syn::ExprClosure) {}
        fn visit_expr_async(&mut self, _: &'a syn::ExprAsync) {}
        fn visit_item(&mut self, _: &'a syn::Item) {}
    }
    let mut breaks = Breaks {
        label: label.map(|l| l.name.ident.to_string()),
        unlabeled,
        nested: 0,
        found: Vec::new(),
    };
    breaks.visit_block(body);
    breaks.found
}

/// The values an `if`, `match` or block can give: each branch tail. `None`
/// when one has no tail (an `if` with no `else`, a block that ends in a
/// statement).
pub(super) fn branch_tails(e: &Expr) -> Option<Vec<&Expr>> {
    match peel_parens(e) {
        Expr::If(i) => {
            let (_, els) = i.else_branch.as_ref()?;
            let mut tails = vec![block_tail(&i.then_branch)?];
            tails.extend(branch_tails(els)?);
            Some(tails)
        }
        Expr::Match(m) => Some(m.arms.iter().map(|arm| &*arm.body).collect()),
        Expr::Block(b) => Some(vec![block_tail(&b.block)?]),
        _ => None,
    }
}

/// The names a pattern binds. Unlike `pattern_names`, it does not read
/// the expressions in a pattern (a guard), so a closure parameter in a
/// guard does not shadow an outer name.
pub(super) fn bound_names(pat: &Pat) -> Vec<String> {
    struct Names(Vec<String>);
    impl<'a> Visit<'a> for Names {
        fn visit_pat_ident(&mut self, p: &'a syn::PatIdent) {
            self.0.push(p.ident.to_string());
            syn::visit::visit_pat_ident(self, p);
        }
        fn visit_expr(&mut self, _: &'a Expr) {}
    }
    let mut names = Names(Vec::new());
    names.visit_pat(pat);
    names.0
}
