//! Find the tables that GDPR `anonymize` registrations name.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::error::ScrubError;

// ─── GDPR anonymize registrations ───────────────────────────────────────────

/// Extract the tables registered with the GDPR anonymize strategy from one Rust
/// source file.
///
/// The registry is built at runtime (`GdprRegistry::new().register(...)`) so it
/// is not readable without booting the app; the registrations themselves are
/// plain calls, and reading them with `syn` keeps the scrub usable against a
/// dump without a compiled binary. A call whose argument is not a string literal
/// is **refused**, never skipped — an unreadable registration must not look like
/// an absent one.
///
/// # Errors
///
/// Returns [`ScrubError::SourceScan`] if the source is not valid Rust, or
/// [`ScrubError::UnresolvableAnonymize`] for a non-literal table name.
#[cfg(test)]
pub(super) fn extract_anonymize_tables(src: &str) -> Result<BTreeSet<String>, ScrubError> {
    scan_anonymize_source(src)
}

/// Collect the production anonymize registrations in one source file.
pub(super) fn scan_anonymize_source(src: &str) -> Result<BTreeSet<String>, ScrubError> {
    use syn::visit::Visit as _;

    let file = syn::parse_file(src).map_err(|e| ScrubError::SourceScan {
        detail: e.to_string(),
    })?;
    if !crate::schema::parse::production_enabled(&file.attrs) {
        return Ok(BTreeSet::new());
    }
    let mut scan = AnonymizeScan::default();
    scan.visit_file(&file);
    if let Some(detail) = scan.unresolved.into_iter().next() {
        return Err(ScrubError::UnresolvableAnonymize { detail });
    }
    Ok(scan.tables)
}

/// `syn` visitor collecting `ModelRegistration::anonymize("<table>")` calls
/// outside `cfg`-disabled syntax.
#[derive(Default)]
pub(super) struct AnonymizeScan {
    tables: BTreeSet<String>,
    unresolved: Vec<String>,
}

impl<'ast> syn::visit::Visit<'ast> for AnonymizeScan {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let attrs: &[syn::Attribute] = crate::schema::parse::item_attrs(item);
        if crate::schema::parse::production_enabled(attrs) {
            syn::visit::visit_item(self, item);
        }
    }

    fn visit_trait_item(&mut self, item: &'ast syn::TraitItem) {
        let attrs: &[syn::Attribute] = crate::schema::parse::trait_item_attrs(item);
        if crate::schema::parse::production_enabled(attrs) {
            syn::visit::visit_trait_item(self, item);
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        let attrs: &[syn::Attribute] = crate::schema::parse::impl_item_attrs(item);
        if crate::schema::parse::production_enabled(attrs) {
            syn::visit::visit_impl_item(self, item);
        }
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        let attrs: &[syn::Attribute] = crate::schema::parse::expr_attrs(expr);
        if crate::schema::parse::production_enabled(attrs) {
            syn::visit::visit_expr(self, expr);
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if crate::schema::parse::production_enabled(&arm.attrs) {
            syn::visit::visit_arm(self, arm);
        }
    }

    fn visit_stmt_macro(&mut self, stmt: &'ast syn::StmtMacro) {
        if crate::schema::parse::production_enabled(&stmt.attrs) {
            syn::visit::visit_stmt_macro(self, stmt);
        }
    }

    fn visit_foreign_item(&mut self, item: &'ast syn::ForeignItem) {
        if crate::schema::parse::production_enabled(crate::schema::parse::foreign_item_attrs(item))
        {
            syn::visit::visit_foreign_item(self, item);
        }
    }

    fn visit_pat(&mut self, pat: &'ast syn::Pat) {
        if crate::schema::parse::production_enabled(crate::schema::parse::pat_attrs(pat)) {
            syn::visit::visit_pat(self, pat);
        }
    }

    fn visit_generic_param(&mut self, param: &'ast syn::GenericParam) {
        if crate::schema::parse::production_enabled(crate::schema::parse::generic_param_attrs(
            param,
        )) {
            syn::visit::visit_generic_param(self, param);
        }
    }

    fn visit_fn_arg(&mut self, arg: &'ast syn::FnArg) {
        if crate::schema::parse::production_enabled(crate::schema::parse::fn_arg_attrs(arg)) {
            syn::visit::visit_fn_arg(self, arg);
        }
    }

    fn visit_field(&mut self, field: &'ast syn::Field) {
        if crate::schema::parse::production_enabled(&field.attrs) {
            syn::visit::visit_field(self, field);
        }
    }

    fn visit_variant(&mut self, variant: &'ast syn::Variant) {
        if crate::schema::parse::production_enabled(&variant.attrs) {
            syn::visit::visit_variant(self, variant);
        }
    }

    fn visit_field_value(&mut self, field: &'ast syn::FieldValue) {
        if crate::schema::parse::production_enabled(&field.attrs) {
            syn::visit::visit_field_value(self, field);
        }
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if crate::schema::parse::production_enabled(&local.attrs) {
            syn::visit::visit_local(self, local);
        }
    }

    fn visit_expr_call(&mut self, node: &'ast syn::ExprCall) {
        if !crate::schema::parse::production_enabled(&node.attrs) {
            return;
        }
        if let syn::Expr::Path(path) = &*node.func {
            let segments = &path.path.segments;
            let is_anonymize = segments.len() >= 2
                && segments[segments.len() - 1].ident == "anonymize"
                && segments[segments.len() - 2].ident == "ModelRegistration";
            if is_anonymize {
                match node.args.first() {
                    Some(syn::Expr::Lit(syn::ExprLit {
                        lit: syn::Lit::Str(table),
                        ..
                    })) => {
                        self.tables.insert(table.value());
                    }
                    _ => self.unresolved.push(quote::quote!(#node).to_string()),
                }
            }
        }
        syn::visit::visit_expr_call(self, node);
    }
}

/// Scan every production `.rs` file under `root` (recursively) for anonymize
/// registrations. A file reached only through a `#[cfg(test)] mod x;` is test
/// code and is skipped with everything below it.
pub(super) fn scan_anonymize_tables(root: &Path) -> Result<BTreeSet<String>, ScrubError> {
    if !root.is_dir() {
        return Ok(BTreeSet::new());
    }
    let io_err = |path: &Path, e: &dyn std::fmt::Display| ScrubError::SourceScan {
        detail: format!("{}: {e}", path.display()),
    };
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| io_err(&dir, &e))? {
            let entry = entry.map_err(|e| io_err(&dir, &e))?;
            let path = entry.path();
            let file_type = entry.file_type().map_err(|e| io_err(&path, &e))?;
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();

    let mut scanned = Vec::with_capacity(files.len());
    let mut sources = Vec::with_capacity(files.len());
    for path in files {
        let src = std::fs::read_to_string(&path).map_err(|e| io_err(&path, &e))?;
        scanned.push((path.clone(), scan_anonymize_source(&src)));
        sources.push((path, src));
    }
    let disabled = crate::schema::parse::disabled_module_paths(&sources);

    let mut out = BTreeSet::new();
    for (path, result) in scanned {
        if disabled.excludes(&path) {
            continue;
        }
        match result {
            Ok(tables) => out.extend(tables),
            Err(ScrubError::SourceScan { detail }) => {
                return Err(ScrubError::SourceScan {
                    detail: format!("{}: {detail}", path.display()),
                });
            }
            Err(ScrubError::UnresolvableAnonymize { detail }) => {
                return Err(ScrubError::UnresolvableAnonymize {
                    detail: format!("{} — {detail}", path.display()),
                });
            }
            Err(other) => return Err(other),
        }
    }
    Ok(out)
}

/// Read the `#[encrypted]` column set from every production source file under
/// `src/`, the tree the GDPR scanner walks too. A model may live anywhere; a
/// column the scan missed would keep its ciphertext or take plaintext.
/// Degrades to an empty map when the project has no `src/` at all.
pub(super) fn encrypted_columns(
    project_root: &Path,
) -> Result<BTreeMap<String, BTreeMap<String, bool>>, ScrubError> {
    let src = project_root.join("src");
    if !src.is_dir() {
        return Ok(BTreeMap::new());
    }
    crate::schema::parse::parse_encrypted_columns_path(&src).map_err(|e| ScrubError::SourceScan {
        detail: e.to_string(),
    })
}
