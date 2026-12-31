//! autumn-web's side of Constela: the `autumn_web::constela` re-export, the
//! `422` a `ConstelaError` becomes in a handler, and the `markdown` feature
//! reaching the engine's `markdown` node kind.
//!
//! The engine and its adversarial corpus live in the autumn-constela crate
//! (`crates/autumn-constela/tests/corpus.rs`). These tests prove only that an
//! app on autumn-web reaches the same engine through the same paths.

use autumn_web::constela::{ConstelaError, Document, Limits, RenderContext, codes};
use autumn_web::error::AutumnError;

/// Parse and render a document against its own initial state.
fn render(source: &str) -> String {
    let document = Document::parse(source, &Limits::default()).expect("a valid document");
    let ctx = RenderContext {
        state: document.initial_state(),
        ..RenderContext::default()
    };
    document
        .render(&ctx)
        .expect("renders")
        .body
        .clone()
        .into_string()
}

/// A document whose view is `view`.
fn view(view: &str) -> String {
    format!(r#"{{"version":"1.0","state":{{}},"actions":[],"view":{view}}}"#)
}

#[test]
fn a_constela_error_becomes_a_422_not_a_500() {
    let err = Document::parse("{", &Limits::default()).expect_err("bad json");
    let autumn: AutumnError = err.into();
    assert_eq!(autumn.status(), http::StatusCode::UNPROCESSABLE_ENTITY);
}

#[test]
fn the_reexport_parses_validates_and_renders() {
    let rendered = render(&view(
        r#"{"kind":"element","tag":"p","props":{"class":{"expr":"lit","value":"greeting"}},"children":[{"kind":"text","value":{"expr":"lit","value":"<hi>"}}]}"#,
    ));
    assert_eq!(rendered, r#"<p class="greeting">&lt;hi&gt;</p>"#);

    let err = Document::parse(
        &view(r#"{"kind":"element","tag":"script"}"#),
        &Limits::default(),
    )
    .expect_err("script is not an allowed tag");
    assert!(matches!(err, ConstelaError::Invalid(_)), "{err}");
    assert_eq!(err.diagnostics()[0].code, codes::TAG_NOT_ALLOWED);
}

/// autumn-web's `markdown` feature forwards `autumn-constela?/markdown`, so
/// the `markdown` node kind renders through the user-content sanitizer.
#[cfg(feature = "markdown")]
#[test]
fn the_markdown_feature_turns_on_the_markdown_node() {
    let rendered = render(&view(
        r##"{"kind":"markdown","content":{"expr":"lit","value":"# Title\n\n**bold** <script>alert(1)</script>"}}"##,
    ));
    assert!(
        rendered.contains("<h1") && rendered.contains("Title"),
        "{rendered}"
    );
    assert!(rendered.contains("<strong>bold</strong>"), "{rendered}");
    assert!(!rendered.contains("<script"), "{rendered}");
}
