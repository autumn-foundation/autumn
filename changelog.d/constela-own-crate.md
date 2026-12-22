### Changed

- **constela:** the Constela engine is its own published crate,
  `autumn-constela`. autumn-web re-exports it as `autumn_web::constela` under
  the same `constela` feature, so every path, behaviour and diagnostic code
  is unchanged; the `constela.feature_required` message now names both
  crates' `markdown` features. The user-content Markdown sanitizer moved the
  same way into `autumn-rich-text`, re-exported at `autumn_web::markdown`;
  `markdown::render_user_content` and every other item keep their paths. A
  crate that needs Constela or the sanitizer without the web stack can depend
  on either crate alone. autumn-view's experimental `constela` feature now
  depends on autumn-constela, not autumn-web, and a test holds the
  workspace's dependency graph, dev-dependencies included, to a DAG (ADR
  0060, amendment 3).
