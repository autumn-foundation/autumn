//! Every route macro hides the type of its handler from axum.
//!
//! axum compiles its service stack once for each handler type. A macro that
//! passes a bare `async fn` to `axum::routing` brings that cost back for each
//! of its routes, and nothing else fails: the app only builds slower.

use std::path::{Path, PathBuf};

const METHODS: [&str; 7] = [
    "get",
    "post",
    "put",
    "delete",
    "patch",
    "connect",
    "#routing_fn",
];

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("the crate sources") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// The calls in `source` that give axum an interpolated handler directly.
fn bare_handlers(source: &str) -> Vec<String> {
    let dense: String = source.chars().filter(|c| !c.is_whitespace()).collect();
    METHODS
        .iter()
        .flat_map(|method| {
            [
                format!("axum::routing::{method}(#"),
                format!(").{method}(#"),
            ]
        })
        .filter(|call| dense.contains(call.as_str()))
        .collect()
}

#[test]
fn a_bare_handler_is_found() {
    let bare = "quote! { ::axum::routing::get(\n  #name).connect(#name) }";
    assert_eq!(bare_handlers(bare).len(), 2);
    assert!(bare_handlers("::axum::routing::get(one_handler(#name))").is_empty());
}

#[test]
fn every_route_macro_passes_one_handler_type() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    for name in ["autumn-macros", "autumn-macros-repository"] {
        rust_files(&crates.join(name).join("src"), &mut files);
    }
    let mut wrapped = 0;
    for file in files {
        let source = std::fs::read_to_string(&file).expect("a source file");
        wrapped += source.matches("__private::one_handler(").count();
        assert_eq!(
            bare_handlers(&source),
            Vec::<String>::new(),
            "{}: wrap the handler in `::autumn_web::__private::one_handler`",
            file.display()
        );
    }
    assert!(
        wrapped > 0,
        "the macros moved: update the crates of this test"
    );
}
