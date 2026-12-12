//! Analyzer: bindings.

use syn::visit::Visit;
use syn::{Block, Expr, ExprMethodCall, Pat, Type};

use super::analyzer::Analyzer;
use super::env::{Binding, Kind};
use super::helpers::{
    block_tail, is_handle_builder, is_handle_constructor, macro_exprs, member_name, pair_parts,
    path_ident, pattern_variant, peel_parens, place_root, wrapper_root,
};
use super::shape::{result_sides, type_inner_shape, type_shape};
use super::std_paths::{
    BORROW_MUT_METHODS, bound_names, branch_tails, constructor_type, field_of, place_base,
    ref_names, same_tokens, std_prefix, value_tails,
};
use super::surface::{HANDLE_ACCESSORS, HANDLE_TRANSITIONS, SCALAR_METHODS};
use super::types::{type_is_plain_std, type_kind};

impl Analyzer {
    // ── Bindings ─────────────────────────────────────────────────────

    /// Record what the declared type `ty` of `name` tells: its shape, the
    /// shape of its part (`Db` in `Option<Db>`), and each side of a `Result`
    /// (`Err(e)` on a `Result<Repo, Error>` is not a handle).
    fn record_type(&mut self, name: String, ty: &Type) {
        // A type that names an item of the body may not be the std type:
        // only its kind, which only raises, is kept.
        let trusted = !self.type_is_shadowed(ty);
        let shape = if trusted { type_shape(ty) } else { None };
        self.env.set_shape(&name, shape);
        let mut binding = self.env.binding(&name);
        binding.inner = if trusted { type_inner_shape(ty) } else { None };
        if let Some(sides) = result_sides(ty).filter(|_| trusted) {
            binding.parts = Some(sides);
        }
        binding.declared = Some(Box::new(Binding {
            kind: type_kind(ty),
            parts: binding.parts.clone(),
            shape,
            inner: binding.inner,
            ..Binding::of(Kind::Plain)
        }));
        self.env.declare(name, binding);
    }

    /// Bind `pat`, declared as `ty`, to a value that holds `kind`. A tuple
    /// pattern pairs each part with its own type: in `let (db, n): (Db,
    /// i64)`, `n` is plain.
    pub(super) fn bind_typed(&mut self, pat: &Pat, ty: &Type, kind: Kind) {
        if let (Pat::Tuple(p), Type::Tuple(t)) = (pat, ty)
            && p.elems.len() == t.elems.len()
            && !p.elems.iter().any(|e| matches!(e, Pat::Rest(_)))
        {
            for (part, part_ty) in p.elems.iter().zip(&t.elems) {
                self.bind_typed(part, part_ty, kind.element());
            }
            return;
        }
        // rustc checks the annotation. A type made only of standard and
        // primitive types cannot hold a handle.
        if type_is_plain_std(ty) && !self.type_is_shadowed(ty) {
            self.bind_pat(pat, Kind::Plain);
            if let Pat::Ident(id) = pat {
                self.env.set_shape(&id.ident.to_string(), type_shape(ty));
            }
            return;
        }
        self.bind_pat(pat, kind.max(type_kind(ty)));
        if let Pat::Ident(id) = pat {
            self.record_type(id.ident.to_string(), ty);
        }
    }

    /// Bind the names in `pat` to the parts of a value that holds `kind`.
    pub(super) fn bind_pat(&mut self, pat: &Pat, kind: Kind) {
        match pat {
            Pat::Ident(p) => {
                self.env.declare(p.ident.to_string(), Binding::of(kind));
                if let Some((_, sub)) = &p.subpat {
                    self.bind_pat(sub, kind);
                }
            }
            // rustc checks the annotation. A type made only of standard and
            // primitive types cannot hold a handle.
            Pat::Type(p) => self.bind_typed(&p.pat, &p.ty, kind),
            Pat::Reference(p) => self.bind_pat(&p.pat, kind),
            Pat::Paren(p) => self.bind_pat(&p.pat, kind),
            Pat::Guard(p) => self.bind_pat(&p.pat, kind),
            Pat::Or(p) => {
                for case in &p.cases {
                    self.bind_pat(case, kind);
                }
            }
            Pat::Tuple(p) => {
                for elem in &p.elems {
                    self.bind_pat(elem, kind.element());
                }
            }
            Pat::Slice(p) => {
                for elem in &p.elems {
                    // `tail @ ..` binds a subslice, not one element.
                    let rest = matches!(elem, Pat::Ident(id)
                        if matches!(id.subpat.as_ref().map(|(_, p)| &**p), Some(Pat::Rest(_))));
                    self.bind_pat(elem, if rest { kind } else { kind.element() });
                }
            }
            Pat::TupleStruct(p) => {
                // A `Result` is a handle only when its `Ok` side is one, so
                // `Err(e)` on it binds the error. On a carrier, such as a
                // `Result<(), Db>`, `Err(e)` may be the handle. Only the std
                // `Err`: a handle type may have its own `Err` variant.
                let is_err = pattern_variant(pat, self.shadowed_at(pat))
                    .is_some_and(|(_, variant)| variant == "Err");
                let inner = if is_err && kind.is_handle() {
                    Kind::Plain
                } else {
                    kind.element()
                };
                for elem in &p.elems {
                    self.bind_pat(elem, inner);
                }
            }
            Pat::Struct(p) => {
                for field in &p.fields {
                    self.bind_pat(&field.pat, kind.element());
                }
            }
            _ => {}
        }
    }

    /// Bind `pat` to `init`. A tuple or slice pattern over a literal binds
    /// part by part: `let (conn, key) = (db, id);`. A name bound to a struct
    /// or tuple literal records what each part holds.
    pub(super) fn bind_init(&mut self, pat: &Pat, init: &Expr) {
        self.bind_init_parts(pat, init);
        // `let target: &mut Vec<Db> = &mut list;` is an alias, as without
        // the type.
        if let Pat::Type(typed) = pat
            && let Pat::Ident(id) = &*typed.pat
        {
            let name = id.ident.to_string();
            let targets = self.referents_of(init);
            self.add_referents(name.clone(), &targets);
            if !targets.is_empty() && self.borrows_whole(init) {
                let mut binding = self.env.binding(&name);
                binding.whole = true;
                self.env.declare(name, binding);
            }
        }
        // `let (left, _) = slots.split_at_mut(1);`: each name may borrow
        // into what the value borrows.
        let single = match pat {
            Pat::Type(t) => matches!(&*t.pat, Pat::Ident(_)),
            other => matches!(other, Pat::Ident(_)),
        };
        if !single {
            let targets = self.referents_of(init);
            if !targets.is_empty() {
                for name in bound_names(pat) {
                    self.add_referents(name, &targets);
                }
            }
        }
        // `let Holder(ref mut bucket) = holder;`: a store into `bucket` is a
        // store into `holder`. A cell writes through a shared `ref` too.
        let names = ref_names(pat);
        if names.is_empty() {
            return;
        }
        let borrow: Expr = syn::parse_quote!(&mut #init);
        let targets = self.referents_of(&borrow);
        for name in names {
            self.add_referents(name, &targets);
        }
    }

    /// Record that `name` may point to each of `targets`.
    pub(super) fn add_referents(&mut self, name: String, targets: &[String]) {
        if targets.is_empty() {
            return;
        }
        let mut binding = self.env.binding(&name);
        for target in targets {
            if !binding.referents.contains(target) {
                binding.referents.push(target.clone());
            }
        }
        binding.referents.sort();
        self.env.declare(name, binding);
    }

    fn bind_init_parts(&mut self, pat: &Pat, init: &Expr) {
        let pairs = match (pat, init) {
            (Pat::Tuple(p), Expr::Tuple(t)) => pair_parts(&p.elems, &t.elems),
            (Pat::Slice(p), Expr::Array(a)) => pair_parts(&p.elems, &a.elems),
            _ => None,
        };
        if let Some(pairs) = pairs {
            for (part, value) in pairs {
                self.bind_init(part, value);
            }
            return;
        }
        match (pat, init) {
            // `let Ctx { repos } = Ctx { repos: vec![repo] };`: field by field.
            (Pat::Struct(p), Expr::Struct(e)) => {
                let rest = self.value_of(init).element();
                for field in &p.fields {
                    let name = member_name(&field.member);
                    match e.fields.iter().find(|f| member_name(&f.member) == name) {
                        Some(value) => self.bind_init(&field.pat, &value.expr),
                        None => self.bind_pat(&field.pat, rest),
                    }
                }
            }
            // A struct pattern over a name with recorded parts.
            (Pat::Struct(p), _) if path_ident(init).is_some() => {
                let name = path_ident(init).unwrap_or_default();
                let rest = self.value_of(init).element();
                for field in &p.fields {
                    let kind = self
                        .env
                        .part(&name, &member_name(&field.member))
                        .unwrap_or(rest);
                    self.bind_pat(&field.pat, kind);
                }
            }
            // `Ok(x)` / `Err(e)` over a `Result` with recorded sides:
            // `result`, `&result`, `result.as_ref()`.
            (Pat::TupleStruct(p), _)
                if p.path
                    .segments
                    .last()
                    .is_some_and(|s| self.side_kind(init, &s.ident.to_string()).is_some()) =>
            {
                let side = p
                    .path
                    .segments
                    .last()
                    .map(|s| s.ident.to_string())
                    .unwrap_or_default();
                let kind = self.side_kind(init, &side).unwrap_or(Kind::Nested);
                for elem in &p.elems {
                    self.bind_pat(elem, kind);
                }
            }
            // A tuple pattern over a name with recorded parts, with no `..`.
            (Pat::Tuple(p), _)
                if path_ident(init).is_some()
                    && !p.elems.iter().any(|e| matches!(e, Pat::Rest(_))) =>
            {
                let name = path_ident(init).unwrap_or_default();
                let rest = self.value_of(init).element();
                for (i, elem) in p.elems.iter().enumerate() {
                    let kind = self.env.part(&name, &i.to_string()).unwrap_or(rest);
                    self.bind_pat(elem, kind);
                }
            }
            (Pat::Paren(p), _) => self.bind_init(&p.pat, init),
            (_, Expr::Paren(e)) => self.bind_init(pat, &e.expr),
            // `let ref mut alias = repos;` is `let alias = &mut repos;`, and
            // `let ref alias = cell;` is `let alias = &cell;`.
            (Pat::Ident(p), _) if p.subpat.is_none() && p.by_ref.is_some() => {
                let borrow: Expr = if p.mutability.is_some() {
                    syn::parse_quote!(&mut #init)
                } else {
                    syn::parse_quote!(&#init)
                };
                let binding = self.binding_of(&borrow);
                self.env.declare(p.ident.to_string(), binding);
            }
            // `Ok::<(), PgPostRepository>(())` is typed like a `let` with
            // `Result<(), PgPostRepository>`, and `Vec::<Db>::new()` like one
            // with `Vec<Db>`.
            (Pat::Ident(p), _) if p.subpat.is_none() && constructor_type(init).is_some() => {
                if let Some(ty) = constructor_type(init) {
                    let kind = self.value_of(init);
                    self.bind_typed(pat, &ty, kind);
                }
            }
            (Pat::Ident(p), _) if p.subpat.is_none() => {
                let binding = self.binding_of(init);
                self.env.declare(p.ident.to_string(), binding);
            }
            _ => {
                let kind = self.value_of(init);
                self.bind_pat(pat, kind);
                // `let h: Holder = Holder { inner: &repo };` keeps the parts
                // of the literal, unless the type proves it plain.
                if let Pat::Type(t) = pat
                    && let Pat::Ident(id) = &*t.pat
                    && id.subpat.is_none()
                {
                    let name = id.ident.to_string();
                    let mut binding = self.env.binding(&name);
                    if binding.kind != Kind::Plain && binding.parts.is_none() {
                        binding.parts = self.binding_of(init).parts;
                        self.env.declare(name, binding);
                    }
                }
            }
        }
    }

    /// What `init` holds, with its parts when it is a struct or tuple literal.
    fn binding_of(&self, init: &Expr) -> Binding {
        let kind = self.value_of(init);
        let parts = match init {
            Expr::Struct(st) if st.rest.is_none() => Some(
                st.fields
                    .iter()
                    .map(|f| (member_name(&f.member), self.value_of(&f.expr)))
                    .collect(),
            ),
            Expr::Tuple(t) => Some(
                t.elems
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (i.to_string(), self.value_of(e)))
                    .collect(),
            ),
            // `let alias = result;` or `result.as_ref()` keeps the recorded
            // parts.
            other => match self.sides_of(other) {
                Some((ok, err)) => Some(vec![("Ok".to_string(), ok), ("Err".to_string(), err)]),
                None => wrapper_root(other).and_then(|name| self.env.binding(&name).parts),
            },
        };
        Binding {
            kind,
            parts,
            shape: self.shape_of(init),
            referents: self.referents_of(init),
            container_result: self.is_container_result(init),
            whole: self.borrows_whole(init),
            future: self.is_known_future(init),
            pending_query: self.is_pending_query(init),
            output: self.output_of(init),
            inner: wrapper_root(init).and_then(|name| self.env.binding(&name).inner),
            declared: None,
        }
    }

    /// Is `e` a known future: a query or accessor on a handle
    /// (`repo.find_all()`, `ctx.conn()`), a call that is not a handle
    /// constructor, an `async` block, a macro, or a name bound to one?
    pub(super) fn is_known_future(&self, e: &Expr) -> bool {
        let e = peel_parens(e);
        match e {
            Expr::MethodCall(mc) => {
                let method = mc.method.to_string();
                self.chain_root_is_handle(e)
                    || HANDLE_ACCESSORS.contains(&method.as_str())
                    || HANDLE_TRANSITIONS.contains(&method.as_str())
            }
            // A constructor is not a future (`Some(&repo)`, `Arc::new(&repo)`).
            // A free function (`drop`) is not one either.
            Expr::Call(call) => {
                !(is_handle_constructor(call)
                    || self.is_container_constructor(call)
                    || self.is_smart_pointer_new(call)
                    || self.is_std_free_fn(call))
            }
            // A path that diverges gives no value.
            Expr::Async(_)
            | Expr::Macro(_)
            | Expr::Return(_)
            | Expr::Break(_)
            | Expr::Continue(_) => true,
            // A loop or labeled block gives its `break` values too. Unlike an
            // `if`, it cannot charge a builder on its own path, so a mix of
            // builders and other futures is not known.
            Expr::Loop(_)
            | Expr::Unsafe(_)
            | Expr::Block(syn::ExprBlock { label: Some(_), .. }) => {
                let tails = value_tails(e);
                let pending = tails.iter().filter(|t| self.is_pending_query(t)).count();
                (pending == 0 || pending == tails.len())
                    && tails.iter().all(|t| self.is_known_future(t))
            }
            Expr::If(_) | Expr::Match(_) | Expr::Block(_) => {
                branch_tails(e).is_some_and(|tails| tails.iter().all(|t| self.is_known_future(t)))
            }
            other => path_ident(other).is_some_and(|name| self.env.binding(&name).future),
        }
    }

    /// Is `e` a builder chain on a handle (`repo.scoped()`), or a name bound
    /// to one?
    pub(super) fn is_pending_query(&self, e: &Expr) -> bool {
        let e = peel_parens(e);
        match e {
            Expr::MethodCall(mc) => {
                is_handle_builder(&mc.method.to_string()) && self.chain_root_is_handle(e)
            }
            Expr::Loop(_)
            | Expr::Unsafe(_)
            | Expr::Block(syn::ExprBlock { label: Some(_), .. }) => {
                let tails = value_tails(e);
                !tails.is_empty() && tails.iter().all(|t| self.is_pending_query(t))
            }
            Expr::If(_) | Expr::Match(_) | Expr::Block(_) => {
                branch_tails(e).is_some_and(|tails| tails.iter().all(|t| self.is_pending_query(t)))
            }
            other => path_ident(other).is_some_and(|name| self.env.binding(&name).pending_query),
        }
    }

    /// What `.await` on `async { block }` gives.
    pub(super) fn async_output(&self, block: &Block) -> Kind {
        let mut probe = self.probe();
        let tail = probe.block_value(block);
        tail.max(probe.returned)
    }

    /// The names that `init` may point to when it is a borrow or a binding
    /// that holds one: `&mut repos`, `&mut *slot`, `slot`. A shared borrow
    /// counts too: a cell writes through it.
    pub(super) fn referents_of(&self, init: &Expr) -> Vec<String> {
        match init {
            Expr::Paren(p) => self.referents_of(&p.expr),
            Expr::Group(g) => self.referents_of(&g.expr),
            // `&cell`: `cell.get()` writes through a shared borrow.
            Expr::Reference(r) => self.place_referents(&r.expr),
            // `addr_of_mut!(slot)` and `addr_of!(cell)`, read like `&raw mut
            // slot`. Any macro of that name: a borrow only adds to what is
            // reported.
            Expr::Macro(m)
                if m.mac
                    .path
                    .segments
                    .last()
                    .is_some_and(|s| s.ident == "addr_of_mut" || s.ident == "addr_of") =>
            {
                m.mac
                    .parse_body::<Expr>()
                    .map(|place| self.place_referents(&place))
                    .unwrap_or_default()
            }
            // `async { &mut slot }.await`: what the block gives, by its tail
            // or a `return`, or any borrow made in it (a local may pass it
            // on).
            Expr::Async(a) => self.block_borrows(&a.block),
            // `try { &mut slot }`: the same, for the `Ok` value.
            Expr::TryBlock(t) => self.block_borrows(&t.block),
            // `move || alias`: what the body names or borrows.
            Expr::Closure(c) => self.closure_borrows(c),
            // `vec![&raw mut slot]`, or any macro whose body reads as
            // expressions: a borrow in it only adds to what is reported.
            Expr::Macro(m) => {
                let mut all: Vec<String> = macro_exprs(&m.mac)
                    .iter()
                    .flat_map(|e| self.referents_of(e))
                    .collect();
                all.sort();
                all.dedup();
                all
            }
            // `&raw mut slot`: a write through the pointer reaches `slot`.
            // `UnsafeCell::raw_get(&raw const cell)` writes through a const
            // pointer too.
            Expr::RawAddr(r) => self.place_referents(&r.expr),
            Expr::Path(_) => path_ident(init)
                .map(|name| self.env.binding(&name).referents)
                .unwrap_or_default(),
            Expr::Cast(c) => self.referents_of(&c.expr),
            // `*boxed` on a `Box<&mut slot>` moves out the borrow.
            Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => self.referents_of(&u.expr),
            // `pick(&mut slots)?`, `pick(&mut slots).await`.
            Expr::Try(t) => self.referents_of(&t.expr),
            Expr::Await(a) => self.referents_of(&a.base),
            // `refs.0`, `refs[i]`: a part may be any borrow of the whole.
            Expr::Field(f) => self.referents_of(&f.base),
            Expr::Index(i) => self.referents_of(&i.expr),
            // `(&mut left, 1)`, `[&mut left, &mut right]`, a range or a
            // repeat: a part may borrow.
            Expr::Tuple(_)
            | Expr::Array(_)
            | Expr::Struct(_)
            | Expr::Range(_)
            | Expr::Repeat(_) => {
                let parts: Vec<&Expr> = match init {
                    Expr::Tuple(t) => t.elems.iter().collect(),
                    Expr::Array(a) => a.elems.iter().collect(),
                    // `(&mut a)..(&mut b)`, `[&raw mut a; 2]`.
                    Expr::Range(r) => [&r.start, &r.end]
                        .into_iter()
                        .flatten()
                        .map(|e| &**e)
                        .collect(),
                    Expr::Repeat(r) => vec![&*r.expr],
                    // `Ctx { n: 1, ..base }` keeps what `base` borrows.
                    Expr::Struct(st) => st
                        .fields
                        .iter()
                        .map(|f| &f.expr)
                        .chain(st.rest.as_deref())
                        .collect(),
                    _ => Vec::new(),
                };
                let mut all: Vec<String> = parts
                    .into_iter()
                    .flat_map(|p| self.referents_of(p))
                    .collect();
                all.sort();
                all.dedup();
                all
            }
            // `pick(&mut left)`, `(|x| x)(&mut left)`, `Some(&mut left)`: the
            // result may borrow any place a `&mut` argument points to.
            Expr::Call(c) => {
                // `make()` on a closure that captures a borrow may give it.
                let mut all: Vec<String> = c
                    .args
                    .iter()
                    .chain(std::iter::once(&*c.func))
                    .flat_map(|a| self.referents_of(a))
                    .collect();
                all.sort();
                all.dedup();
                all
            }
            // `left.get_mut(0).unwrap()`, `left.as_mut()`: a part of the
            // receiver.
            Expr::MethodCall(mc) => {
                // `picker.pick(&mut left)`: like a call, the result may borrow
                // any place a `&mut` argument points to.
                let mut all: Vec<String> =
                    mc.args.iter().flat_map(|a| self.referents_of(a)).collect();
                all.extend(self.receiver_referents(mc));
                all.sort();
                all.dedup();
                all
            }
            // `if flag { &mut left } else { &mut right }`: every tail, and
            // every `break` value of a loop or labeled block.
            Expr::If(_) | Expr::Match(_) | Expr::Block(_) | Expr::Loop(_) | Expr::Unsafe(_) => {
                let mut all: Vec<String> = value_tails(init)
                    .into_iter()
                    .flat_map(|tail| self.referents_of(tail))
                    .collect();
                all.sort();
                all.dedup();
                all
            }
            _ => Vec::new(),
        }
    }

    /// Every name that a closure body may point to: through a name it
    /// captures, or a borrow it makes.
    fn closure_borrows(&self, c: &syn::ExprClosure) -> Vec<String> {
        struct Parts<'a>(Vec<&'a Expr>);
        impl<'a> Visit<'a> for Parts<'a> {
            fn visit_expr(&mut self, e: &'a Expr) {
                if matches!(
                    e,
                    Expr::Path(_)
                        | Expr::Reference(_)
                        | Expr::RawAddr(_)
                        | Expr::MethodCall(_)
                        | Expr::Macro(_)
                ) {
                    self.0.push(e);
                }
                syn::visit::visit_expr(self, e);
            }
        }
        let mut parts = Parts(Vec::new());
        parts.visit_expr(&c.body);
        let mut all: Vec<String> = parts
            .0
            .into_iter()
            .flat_map(|e| self.referents_of(e))
            .collect();
        all.sort();
        all.dedup();
        all
    }

    /// Every name that a `&mut`, a `&raw mut` or a `_mut` method in `block`
    /// may point to, with what its tail points to.
    fn block_borrows(&self, block: &Block) -> Vec<String> {
        struct Borrows<'a>(Vec<&'a Expr>);
        impl<'a> Visit<'a> for Borrows<'a> {
            fn visit_expr(&mut self, e: &'a Expr) {
                if matches!(
                    e,
                    Expr::Reference(_) | Expr::RawAddr(_) | Expr::MethodCall(_) | Expr::Macro(_)
                ) {
                    self.0.push(e);
                }
                syn::visit::visit_expr(self, e);
            }
        }
        let mut borrows = Borrows(Vec::new());
        borrows.visit_block(block);
        let mut all: Vec<String> = borrows
            .0
            .into_iter()
            .chain(block_tail(block))
            .flat_map(|e| self.referents_of(e))
            .collect();
        all.sort();
        all.dedup();
        all
    }

    /// The names that a `&mut` or `&raw mut` of `place` points to.
    fn place_referents(&self, place: &Expr) -> Vec<String> {
        // `&mut *slots.get_mut(0).unwrap()`: a reborrow of a temporary
        // borrows what the temporary borrows.
        let Some(root) = place_root(place) else {
            return self.referents_of(place_base(place));
        };
        let through = self.env.binding(&root).referents;
        if through.is_empty() {
            vec![root]
        } else {
            through
        }
    }

    /// What the result of `mc` may borrow through its receiver.
    fn receiver_referents(&self, mc: &ExprMethodCall) -> Vec<String> {
        let method = mc.method.to_string();
        if matches!(method.as_str(), "unwrap" | "expect") {
            self.referents_of(&mc.receiver)
        } else if method.starts_with("as_mut")
            || method.ends_with("_mut")
            || method.contains("_mut_")
            || BORROW_MUT_METHODS.contains(&method.as_str())
        {
            // `groups.entry(k).or_default()`: through the chain.
            if matches!(peel_parens(&mc.receiver), Expr::MethodCall(_)) {
                return self.referents_of(&mc.receiver);
            }
            // `(&mut slot).get_mut()`: what the borrow points to.
            place_root(&mc.receiver).map_or_else(
                || self.referents_of(&mc.receiver),
                |root| {
                    let through = self.env.binding(&root).referents;
                    if through.is_empty() {
                        vec![root]
                    } else {
                        through
                    }
                },
            )
        } else {
            // `slots.iter_mut().next()`, `it.next()`, `(&raw mut slot).cast()`:
            // a method on a borrow or a pointer may give a borrow into it.
            // `cell.get()`, `cell.as_ptr()`: a method on a place may give a
            // pointer into it.
            // A `String` or a scalar does not. A clone may share: an `Arc`,
            // or a `Vec` of them.
            let through = self.referents_of(&mc.receiver);
            let owned = method == "to_string" || SCALAR_METHODS.contains(&method.as_str());
            if through.is_empty() && !owned {
                place_root(&mc.receiver).into_iter().collect()
            } else {
                through
            }
        }
    }

    /// Does `init` borrow a whole name (`&mut slot`), or name a binding that
    /// does?
    fn borrows_whole(&self, init: &Expr) -> bool {
        match peel_parens(init) {
            Expr::Reference(r) if r.mutability.is_some() => path_ident(peel_parens(&r.expr))
                .is_some_and(|name| {
                    let binding = self.env.binding(&name);
                    binding.referents.is_empty() || binding.whole
                }),
            // `if flag { &mut left } else { &mut right }`: every tail does.
            other @ (Expr::If(_)
            | Expr::Match(_)
            | Expr::Block(_)
            | Expr::Unsafe(_)
            | Expr::Loop(_)) => {
                let tails = value_tails(other);
                !tails.is_empty() && tails.iter().all(|t| self.borrows_whole(t))
            }
            other => path_ident(other).is_some_and(|name| self.env.binding(&name).whole),
        }
    }

    /// `root` and every name it may point to through `&mut` bindings.
    pub(super) fn alias_targets(&self, root: String) -> Vec<String> {
        let mut targets = vec![root];
        let mut i = 0;
        while i < targets.len() && targets.len() < 32 {
            for next in self.env.binding(&targets[i]).referents {
                if !targets.contains(&next) {
                    targets.push(next);
                }
            }
            i += 1;
        }
        targets
    }

    /// `place = value`. A tuple or array place over a literal of the same
    /// shape assigns part by part.
    pub(super) fn assign(&mut self, place: &Expr, value: &Expr) {
        match (place, value) {
            (Expr::Tuple(p), Expr::Tuple(v)) if p.elems.len() == v.elems.len() => {
                for (part, value) in p.elems.iter().zip(&v.elems) {
                    self.assign(part, value);
                }
            }
            (Expr::Array(p), Expr::Array(v)) if p.elems.len() == v.elems.len() => {
                for (part, value) in p.elems.iter().zip(&v.elems) {
                    self.assign(part, value);
                }
            }
            (Expr::Paren(p), _) => self.assign(&p.expr, value),
            // `Ctx { repo: slot } = Ctx { repo: Some(repo) }`: field by field.
            // Against any other value, each place takes that field of it.
            (Expr::Struct(p), _) => {
                let literal = match peel_parens(value) {
                    Expr::Struct(v) if v.rest.is_none() && same_tokens(&p.path, &v.path) => Some(v),
                    _ => None,
                };
                for field in &p.fields {
                    let given = literal
                        .and_then(|v| v.fields.iter().find(|f| f.member == field.member))
                        .map(|f| f.expr.clone());
                    let part = given.unwrap_or_else(|| field_of(value, field.member.clone()));
                    self.assign(&field.expr, &part);
                }
            }
            // `Wrapper(slot, _) = w`: each place takes that field.
            (Expr::Call(p), _) => {
                let literal = match peel_parens(value) {
                    Expr::Call(v)
                        if v.args.len() == p.args.len() && same_tokens(&p.func, &v.func) =>
                    {
                        Some(v)
                    }
                    _ => None,
                };
                for (i, place) in p.args.iter().enumerate() {
                    let part = literal.map_or_else(
                        || field_of(value, syn::Member::Unnamed(syn::Index::from(i))),
                        |v| v.args[i].clone(),
                    );
                    self.assign(place, &part);
                }
            }
            // `*target = None;` through an alias of one whole place writes
            // that place. With more places, only one is written, so none
            // clears. An alias of a part (`&mut slot.0`) writes only the part.
            (Expr::Unary(u), _)
                if matches!(u.op, syn::UnOp::Deref(_))
                    && !self.is_opaque_value(value)
                    && path_ident(&u.expr).is_some_and(|alias| {
                        let binding = self.env.binding(&alias);
                        binding.whole && binding.referents.len() == 1
                    }) =>
            {
                let alias = path_ident(&u.expr).unwrap_or_default();
                let target = self.env.binding(&alias).referents.remove(0);
                let binding = self.binding_of(value);
                self.assign_name(target, binding, Some(value));
            }
            (Expr::Path(p), _) if p.path.get_ident().is_some() => {
                let binding = self.binding_of(value);
                if let Some(ident) = p.path.get_ident() {
                    self.assign_name(ident.to_string(), binding, Some(value));
                }
            }
            _ => {
                let kind = self.value_of(value);
                self.assign_kind(place, kind);
            }
        }
    }

    /// `name = …`. A declared type stays a floor: `repo = make();` on a
    /// `PgPostRepository` binding is still a handle.
    fn assign_name(&mut self, name: String, mut binding: Binding, value: Option<&Expr>) {
        let old = self.env.binding(&name);
        // An assignment keeps the name's type. When the new value is opaque
        // (`alias = make_repository();`), it may hold what the old one held.
        // A literal (`active = Vec::new();`) is known, so it clears.
        if binding.kind < old.kind && value.is_none_or(|v| self.is_opaque_value(v)) {
            binding.kind = old.kind;
            binding.parts = None;
            binding.shape = binding.shape.or(old.shape);
        }
        if let Some(declared) = old.declared {
            // A value that shows what it holds (`slot = None;`) clears. An
            // opaque one may hold anything its declared type holds.
            if value.is_none_or(|v| self.is_opaque_value(v)) {
                binding.kind = binding.kind.max(declared.kind);
                if declared.parts.is_some() {
                    binding.parts.clone_from(&declared.parts);
                }
            }
            binding.shape = declared.shape.or(binding.shape);
            binding.inner = declared.inner.or(binding.inner);
            binding.declared = Some(declared);
        }
        self.env.assign(name, binding);
    }

    /// Is `e` a value whose contents the analysis cannot see? Only a value
    /// whose syntax shows what it holds is known: a literal, `None`, a
    /// known constructor, `vec!`, or a tuple, array or struct literal, each
    /// of known values, or a closure. Anything else (a call, an operator, a
    /// name) has the place's type, so it may hold what the old value held.
    pub(super) fn is_opaque_value(&self, e: &Expr) -> bool {
        let known = |e: &Expr| !self.is_opaque_value(e);
        match peel_parens(e) {
            Expr::Lit(_) | Expr::Closure(_) => false,
            // `None`, `std::option::Option::None`.
            Expr::Path(p) => {
                !(p.qself.is_none()
                    && p.path.segments.last().is_some_and(|s| s.ident == "None")
                    && std_prefix(&p.path)
                    && !self.head_shadowed(p, &p.path))
            }
            Expr::Call(c) => {
                !((self.is_container_constructor(c)
                    || self.is_smart_pointer_new(c)
                    || is_handle_constructor(c)
                    || self.shape_of(e).is_some())
                    && c.args.iter().all(known))
            }
            Expr::Macro(m) => self
                .std_vec(&m.mac)
                .is_none_or(|elems| !elems.iter().all(known)),
            Expr::Tuple(t) => !t.elems.iter().all(known),
            Expr::Array(a) => !a.elems.iter().all(known),
            Expr::Struct(st) => st.rest.is_some() || !st.fields.iter().all(|f| known(&f.expr)),
            // A labeled block's `break` values count too (`'a: { break 'a
            // make(); }`).
            Expr::Loop(_) | Expr::Block(syn::ExprBlock { label: Some(_), .. }) => {
                !value_tails(e).iter().all(|t| known(t))
            }
            Expr::If(_) | Expr::Match(_) | Expr::Block(_) => {
                branch_tails(e).is_none_or(|tails| !tails.iter().all(|t| known(t)))
            }
            _ => true,
        }
    }

    fn assign_kind(&mut self, place: &Expr, kind: Kind) {
        match place {
            Expr::Path(p) => {
                if let Some(ident) = p.path.get_ident() {
                    self.assign_name(ident.to_string(), Binding::of(kind), None);
                }
            }
            Expr::Paren(p) => self.assign_kind(&p.expr, kind),
            Expr::Tuple(t) => {
                for part in &t.elems {
                    self.assign_kind(part, kind.element());
                }
            }
            Expr::Array(a) => {
                for part in &a.elems {
                    self.assign_kind(part, kind.element());
                }
            }
            // `deps.0 = repo`: store into that part. Through `slot = &mut
            // saved`, `slot.value = repo` stores into `saved.value` too.
            Expr::Field(f) if path_ident(&f.base).is_some() => {
                let member = member_name(&f.member);
                if let Some(base) = path_ident(&f.base) {
                    for name in self.alias_targets(base) {
                        self.env.assign_part(&name, &member, kind);
                    }
                }
            }
            // `a.b.c = repo`, `repos[0] = repo`, `*slot = repo`: the name at
            // the root now holds a handle somewhere inside it.
            _ => {
                if kind == Kind::Plain {
                    return;
                }
                // `*target = repo`: `target` holds it. Each place `target`
                // borrows whole holds it too. A place it borrows a part of
                // (`&mut repos[0]`) holds it inside.
                let alias = match place {
                    Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)) => {
                        path_ident(peel_parens(&u.expr))
                    }
                    _ => None,
                };
                if let Some(alias) = alias {
                    let owner = if self.env.binding(&alias).whole {
                        kind
                    } else {
                        Kind::Holder
                    };
                    for (i, name) in self.alias_targets(alias).into_iter().enumerate() {
                        self.raise_one(name, if i == 0 { kind } else { owner });
                    }
                } else if let Some(root) = place_root(place) {
                    self.raise(root, Kind::Holder);
                } else {
                    // `*slots.get_mut(0).unwrap() = …`,
                    // `ctxs.last_mut().unwrap().repo = …`: a place inside a
                    // temporary borrow. Each place it borrows holds the value
                    // one layer down.
                    for name in self.referents_of(place_base(place)) {
                        self.raise_one(name, Kind::Nested);
                    }
                }
            }
        }
    }
}
