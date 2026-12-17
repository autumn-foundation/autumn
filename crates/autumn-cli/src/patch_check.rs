//! `autumn check patch`: find `Patch<T>` fields that lose their state.
//!
//! A hand-written struct with a `Patch<T>` field needs two serde attributes:
//!
//! - `default`, when the struct derives `Deserialize`. Without it, serde reads
//!   an omitted field as `null`, so it decodes as `Patch::Clear`, not
//!   `Patch::Unchanged`.
//! - `skip_serializing_if`, when the struct derives `Serialize`. Without it,
//!   `Unchanged` writes `null`, and `null` decodes as `Patch::Clear`.
//!
//! `#[patch_input]` adds both. The check reads the syntax only, so it does not
//! see a type alias of `Patch<T>`.

use std::path::{Path, PathBuf};

use autumn_macros_support::patch::{SerdeParts, is_patch_type};
use syn::visit::Visit;

/// What is wrong with one `Patch<T>` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// The struct derives `Deserialize` and the field has no `default`.
    NoDefault,
    /// The struct derives `Serialize` and the field has no serialize skip.
    NullOnSerialize,
}

impl Problem {
    const fn message(self) -> &'static str {
        match self {
            Self::NoDefault => "no `#[serde(default)]`: an omitted field decodes as `Clear`",
            Self::NullOnSerialize => {
                "no `skip_serializing_if`: `Unchanged` writes null and comes back as `Clear`"
            }
        }
    }
}

/// One `Patch<T>` field with a problem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// The file, relative to the scan root.
    pub path: PathBuf,
    /// The 1-based line of the field.
    pub line: usize,
    /// `Struct.field`.
    pub field: String,
    pub problem: Problem,
}

/// The result of a scan.
#[derive(Debug, Default)]
pub struct Report {
    pub findings: Vec<Finding>,
    pub files_scanned: usize,
    /// Files that do not parse as Rust. The check skips them.
    pub unparsed: Vec<PathBuf>,
}

/// Finds the problems in one source file. Returns `None` when `src` does not
/// parse.
#[must_use]
pub fn scan_source(path: &Path, src: &str) -> Option<Vec<Finding>> {
    let file = syn::parse_file(src).ok()?;
    let mut visitor = StructVisitor {
        path,
        findings: Vec::new(),
    };
    visitor.visit_file(&file);
    Some(visitor.findings)
}

/// Scans every `.rs` file under `root`. It skips hidden directories,
/// `target`, `node_modules` and `dist`.
#[must_use]
pub fn scan_tree(root: &Path) -> Report {
    let mut report = Report::default();
    for file in rust_files(root) {
        let Ok(src) = std::fs::read_to_string(&file) else {
            continue;
        };
        let relative = file.strip_prefix(root).unwrap_or(&file).to_path_buf();
        report.files_scanned += 1;
        match scan_source(&relative, &src) {
            Some(found) => report.findings.extend(found),
            None => report.unparsed.push(relative),
        }
    }
    report
}

/// Scans `root`, prints the report and returns the exit code: 0 when no
/// field has a problem, 1 otherwise.
#[must_use]
pub fn run(root: &Path) -> i32 {
    let report = scan_tree(root);
    print!("{}", render(&report));
    i32::from(!report.findings.is_empty())
}

/// The text report.
#[must_use]
pub fn render(report: &Report) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    for f in &report.findings {
        let _ = writeln!(
            out,
            "{}:{}: {}: {}",
            f.path.display(),
            f.line,
            f.field,
            f.problem.message()
        );
    }
    for path in &report.unparsed {
        let _ = writeln!(out, "skipped {}: does not parse", path.display());
    }
    if report.findings.is_empty() {
        let _ = writeln!(
            out,
            "patch check passed: {} file(s), no unsafe `Patch<T>` field",
            report.files_scanned
        );
    } else {
        let _ = writeln!(
            out,
            "patch check failed: {} problem(s). Add `#[autumn_web::patch_input]` to each struct.",
            report.findings.len()
        );
    }
    out
}

struct StructVisitor<'a> {
    path: &'a Path,
    findings: Vec<Finding>,
}

impl<'ast> Visit<'ast> for StructVisitor<'_> {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        self.check_struct(item);
        syn::visit::visit_item_struct(self, item);
    }
}

impl StructVisitor<'_> {
    fn check_struct(&mut self, item: &syn::ItemStruct) {
        // A tuple struct is positional on the wire, so it cannot omit a field.
        let syn::Fields::Named(fields) = &item.fields else {
            return;
        };
        if has_attr_named(&item.attrs, "patch_input") {
            return;
        }
        let decodes = derives(&item.attrs, "Deserialize");
        let encodes = derives(&item.attrs, "Serialize");
        let container_default = SerdeParts::read(&item.attrs).default;
        for field in fields.named.iter().filter(|f| is_patch_type(&f.ty)) {
            let Some(ident) = &field.ident else {
                continue;
            };
            let parts = SerdeParts::read(&field.attrs);
            let mut report = |problem| {
                self.findings.push(Finding {
                    path: self.path.to_path_buf(),
                    line: ident.span().start().line,
                    field: format!("{}.{ident}", item.ident),
                    problem,
                });
            };
            if decodes && !parts.default && !container_default {
                report(Problem::NoDefault);
            }
            if encodes && !parts.skip_serializing {
                report(Problem::NullOnSerialize);
            }
        }
    }
}

/// Returns `true` when an attribute path ends in `name`, as in `#[patch_input]`
/// or `#[autumn_web::patch_input]`.
fn has_attr_named(attrs: &[syn::Attribute], name: &str) -> bool {
    attrs
        .iter()
        .any(|a| a.path().segments.last().is_some_and(|s| s.ident == name))
}

/// Returns `true` when a `derive` (also one inside `cfg_attr`) names `trait_name`.
fn derives(attrs: &[syn::Attribute], trait_name: &str) -> bool {
    attrs
        .iter()
        .filter(|a| a.path().is_ident("derive") || a.path().is_ident("cfg_attr"))
        .any(|a| {
            let syn::Meta::List(list) = &a.meta else {
                return false;
            };
            tokens_name(list.tokens.clone(), trait_name)
        })
}

fn tokens_name(tokens: proc_macro2::TokenStream, name: &str) -> bool {
    tokens.into_iter().any(|tt| match tt {
        proc_macro2::TokenTree::Ident(ident) => ident == name,
        proc_macro2::TokenTree::Group(group) => tokens_name(group.stream(), name),
        _ => false,
    })
}

fn skip_dir(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "target" | "node_modules" | "dist")
}

fn rust_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if !path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(skip_dir)
                {
                    stack.push(path);
                }
            } else if kind.is_file() && path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problems(src: &str) -> Vec<(String, Problem)> {
        scan_source(Path::new("src/lib.rs"), src)
            .expect("source parses")
            .into_iter()
            .map(|f| (f.field, f.problem))
            .collect()
    }

    #[test]
    fn deserialize_without_default_is_found() {
        let found = problems(
            "#[derive(Deserialize)]\nstruct Edit {\n    title: Patch<String>,\n    tag: String,\n}\n",
        );
        assert_eq!(found, vec![("Edit.title".to_owned(), Problem::NoDefault)]);
    }

    #[test]
    fn serialize_without_skip_is_found() {
        let found = problems(
            "#[derive(Serialize, serde::Deserialize)]\nstruct Edit {\n    #[serde(default)]\n    title: hooks::Patch<String>,\n}\n",
        );
        assert_eq!(
            found,
            vec![("Edit.title".to_owned(), Problem::NullOnSerialize)]
        );
    }

    #[test]
    fn complete_fields_and_patch_input_pass() {
        let src = r#"
            #[derive(Serialize, Deserialize)]
            struct Done {
                #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
                title: Patch<String>,
            }
            #[autumn_web::patch_input]
            #[derive(Serialize, Deserialize)]
            struct Marked { title: Patch<String> }
            #[derive(Deserialize)]
            #[serde(default)]
            struct ContainerDefault { title: Patch<String> }
            struct NoSerde { title: Patch<String> }
            #[derive(Deserialize)]
            struct Tuple(Patch<String>);
        "#;
        assert_eq!(problems(src), vec![]);
    }

    #[test]
    fn nested_and_cfg_attr_structs_are_found() {
        let src = r#"
            mod api {
                fn handler() {
                    #[cfg_attr(feature = "serde", derive(Deserialize))]
                    struct Inner { a: Patch<u8> }
                }
            }
        "#;
        assert_eq!(
            problems(src),
            vec![("Inner.a".to_owned(), Problem::NoDefault)]
        );
    }

    #[test]
    fn finding_carries_the_field_line() {
        let found = scan_source(
            Path::new("src/lib.rs"),
            "#[derive(Deserialize)]\nstruct Edit {\n    tag: String,\n    title: Patch<String>,\n}\n",
        )
        .expect("parses");
        assert_eq!(found[0].line, 4);
    }

    #[test]
    fn tree_scan_reports_and_skips() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).expect("mkdir");
        std::fs::create_dir_all(dir.path().join("target")).expect("mkdir");
        std::fs::write(
            src.join("api.rs"),
            "#[derive(Deserialize)] struct Edit { title: Patch<String> }",
        )
        .expect("write");
        std::fs::write(src.join("broken.rs"), "struct {").expect("write");
        std::fs::write(
            dir.path().join("target").join("gen.rs"),
            "#[derive(Deserialize)] struct Gen { a: Patch<u8> }",
        )
        .expect("write");

        let report = scan_tree(dir.path());
        assert_eq!(report.files_scanned, 2);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].path, Path::new("src").join("api.rs"));
        assert_eq!(report.unparsed, vec![Path::new("src").join("broken.rs")]);
        let text = render(&report);
        assert!(
            text.contains("Edit.title: no `#[serde(default)]`"),
            "{text}"
        );
        assert!(text.contains("skipped src"), "{text}");
        assert!(text.contains("patch check failed: 1 problem(s)"), "{text}");
    }

    #[test]
    fn clean_tree_passes() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("lib.rs"), "struct A;").expect("write");
        let report = scan_tree(dir.path());
        assert!(report.findings.is_empty());
        assert!(render(&report).contains("patch check passed: 1 file(s)"));
    }
}
