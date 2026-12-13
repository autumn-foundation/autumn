//! Find commit points in a hooked write body and invalidate after each.

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::Ident;

/// The transaction helpers a generated write commits through.
pub(super) const COMMIT_HELPERS: [&str; 3] = [
    "scoped_transaction",
    "scoped_immediate_transaction",
    "maybe_immediate_transaction",
];

/// `helper(..).await` for one of [`COMMIT_HELPERS`].
pub(super) fn is_commit(expr: &syn::Expr) -> bool {
    let syn::Expr::Await(awaited) = expr else {
        return false;
    };
    let syn::Expr::Call(call) = &*awaited.base else {
        return false;
    };
    matches!(&*call.func, syn::Expr::Path(func)
        if func.path.segments.last().is_some_and(|seg| COMMIT_HELPERS.iter().any(|h| seg.ident == h)))
}

/// `self.hooks.after_create(..)` or `self.hooks.after_update(..)`.
pub(super) fn is_after_hook(expr: &syn::Expr) -> bool {
    let syn::Expr::MethodCall(call) = expr else {
        return false;
    };
    if call.method != "after_create" && call.method != "after_update" {
        return false;
    }
    matches!(&*call.receiver, syn::Expr::Field(field)
        if matches!(&field.member, syn::Member::Named(name) if name == "hooks")
            && matches!(&*field.base, syn::Expr::Path(base) if base.path.is_ident("self")))
}

/// Ties the invalidation guard to the commits and hooks in one write body.
///
/// After each commit it calls `committed()`. Before each `after_*` hook it
/// awaits `flush()`. Thus the hook, and every other reader, sees the committed
/// row while the hook runs. A commit or hook inside a closure or an
/// `async move` block cannot reach the guard. Then `unreachable` is set, and
/// the write invalidates again at its end.
#[derive(Default)]
pub(super) struct CommitPoints {
    pub(super) hooks: usize,
    pub(super) commits: usize,
    pub(super) unreachable: bool,
}

impl CommitPoints {
    fn contains_site(expr: &syn::Expr) -> bool {
        struct Find(bool);
        impl<'ast> syn::visit::Visit<'ast> for Find {
            fn visit_expr(&mut self, expr: &'ast syn::Expr) {
                if is_commit(expr) || is_after_hook(expr) {
                    self.0 = true;
                } else {
                    syn::visit::visit_expr(self, expr);
                }
            }
        }
        let mut find = Find(false);
        syn::visit::Visit::visit_expr(&mut find, expr);
        find.0
    }
}

impl syn::visit_mut::VisitMut for CommitPoints {
    fn visit_expr_mut(&mut self, expr: &mut syn::Expr) {
        let detached = matches!(expr, syn::Expr::Closure(_))
            || matches!(expr, syn::Expr::Async(block) if block.capture.is_some());
        if detached {
            self.unreachable |= Self::contains_site(expr);
        } else if is_commit(expr) {
            let commit = expr.clone();
            *expr = syn::parse_quote! {{
                let __autumn_committed = #commit;
                __autumn_invalidation.committed();
                __autumn_committed
            }};
            self.commits += 1;
        } else if is_after_hook(expr) {
            let hook = expr.clone();
            *expr = syn::parse_quote! {
                async {
                    let _ = __autumn_invalidation.flush().await;
                    #hook.await
                }
            };
            self.hooks += 1;
        } else {
            syn::visit_mut::visit_expr_mut(self, expr);
        }
    }
}

/// Make each write method of `pg_name` invalidate the declared cached reads
/// after it commits (#3056).
///
/// A generated write runs and commits its own transactions inside the method
/// body. [`CommitPoints`] marks each commit and invalidates before each
/// `after_*` hook. The end of the body invalidates a commit that no hook
/// followed. The end runs on `Ok` and on `Err`: a write can commit and then
/// fail in an `after_*` hook.
/// A guard also runs it on a panic or a cancelled request. A reader that read
/// the old row before the commit cannot put it back: the invalidation bumps
/// the namespace epoch, and the reader's fenced insert then skips.
///
/// This function wraps the parsed output, not each body generator. Thus a new
/// write path cannot skip the wrap. Each name in `writes` must be found, or
/// this is a compile error. Names in `also` are wrapped when they exist.
pub(super) fn invalidate_after_each_write(
    expanded: TokenStream,
    pg_name: &Ident,
    writes: &[String],
    also: &[String],
) -> TokenStream {
    let mut file: syn::File = match syn::parse2(expanded) {
        Ok(file) => file,
        Err(err) => return err.to_compile_error(),
    };
    let mut wrapped: Vec<String> = Vec::new();
    for item in &mut file.items {
        let syn::Item::Impl(item_impl) = item else {
            continue;
        };
        let is_pg = matches!(&*item_impl.self_ty, syn::Type::Path(ty) if ty.path.is_ident(pg_name));
        if !is_pg {
            continue;
        }
        for impl_item in &mut item_impl.items {
            let syn::ImplItem::Fn(method) = impl_item else {
                continue;
            };
            let name = method.sig.ident.to_string();
            let is_write = writes.contains(&name) || also.contains(&name);
            if !is_write || method.sig.asyncness.is_none() {
                continue;
            }
            let output = match &method.sig.output {
                syn::ReturnType::Type(_, ty) => quote! { #ty },
                syn::ReturnType::Default => quote! { () },
            };
            let mut points = CommitPoints::default();
            syn::visit_mut::VisitMut::visit_block_mut(&mut points, &mut method.block);
            // With hooks but no tracked commit, a commit after a flush is not
            // seen. Then invalidate again at the end.
            let unsure = points.unreachable || (points.hooks > 0 && points.commits == 0);
            let end_unsure = if unsure {
                quote! { __autumn_invalidation.committed(); }
            } else {
                quote! {}
            };
            let body = &method.block;
            // A `find_or_create_by_*` that found the row, or a retention sweep
            // that deleted nothing, wrote nothing. A failed sweep can still
            // have committed earlier batches, so it invalidates.
            let finish = if name == "__autumn_retention_sweep" {
                quote! {
                    if ::core::matches!(&__autumn_write_result, ::core::result::Result::Ok(report) if report.rows_swept == 0) {
                        __autumn_invalidation.disarm();
                    } else {
                        let _ = __autumn_invalidation.run().await;
                    }
                }
            } else if name.starts_with("find_or_create_by_") {
                quote! {
                    if ::core::matches!(&__autumn_write_result, ::core::result::Result::Ok((_, false))) {
                        __autumn_invalidation.disarm();
                    } else {
                        let _ = __autumn_invalidation.run().await;
                    }
                }
            } else {
                quote! { let _ = __autumn_invalidation.run().await; }
            };
            method.block = syn::parse_quote! {{
                #[allow(unused_mut)]
                let mut __autumn_invalidation = ::autumn_web::cache::coherence::InvalidateAfterWrite::new(
                    #pg_name::__autumn_invalidate_after_commit,
                );
                let __autumn_write_result: #output = async #body.await;
                #end_unsure
                #finish
                __autumn_write_result
            }};
            wrapped.push(name);
        }
    }
    let missed: Vec<&String> = writes.iter().filter(|w| !wrapped.contains(w)).collect();
    let mut out = file.into_token_stream();
    if !missed.is_empty() {
        let message = format!(
            "autumn internal error: write method(s) {missed:?} were not found as async methods \
             of `{pg_name}`, so they would not invalidate the declared cached reads after commit"
        );
        out.extend(quote! { ::core::compile_error!(#message); });
    }
    out
}
