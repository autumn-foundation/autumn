# autumn-constela

Parse, validate, evaluate and server-render
[Constela](https://github.com/yuuichieguchi/constela) documents: the
constrained JSON UI language a language model can write without ever being
handed a code path. A document has no expression that calls a function, no
attribute that holds script and no way to spell `eval`, and this crate checks
all of it before anything renders: allowlisted tags, attributes and URL
schemes, escaped text, prefixed element ids and bounded work and memory.

```rust
use autumn_constela::{ConstelaError, Document, Limits, RenderContext};

fn greet() -> Result<String, ConstelaError> {
    let source = r#"{
      "version": "1.0",
      "state": { "greeting": { "type": "string", "initial": "Hello!" } },
      "actions": [],
      "view": { "kind": "text", "value": { "expr": "state", "name": "greeting" } }
    }"#;
    let document = Document::parse(source, &Limits::default())?;
    let ctx = RenderContext { state: document.initial_state(), ..RenderContext::default() };
    Ok(document.render(&ctx)?.body.into_string())
}
```

## Where it sits

- **Autumn apps** reach it as `autumn_web::constela`: autumn-web re-exports
  this crate behind its `constela` feature, and maps a `ConstelaError` to a
  `422` in a handler. See
  [docs/guide/constela.md](https://github.com/autumn-foundation/autumn/blob/trunk/docs/guide/constela.md).
- **A native, headless or tooling crate** depends on this crate directly, and
  never on the web stack. autumn-view's `constela` feature does this.
- The `markdown` feature turns on the `markdown` node kind, rendered through
  [autumn-rich-text](https://crates.io/crates/autumn-rich-text)'s user-content sanitizer. Without it
  a document with a `markdown` node fails validation with
  `constela.feature_required`. autumn-web's `markdown` feature turns it on.

This crate depends on neither autumn-web nor autumn-view, in any dependency
table. `tests/boundary.rs` holds that.
