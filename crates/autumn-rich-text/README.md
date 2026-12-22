# autumn-rich-text

The allowlist renderer and sanitizer Autumn runs on **user-submitted** rich
text: posts, comments, wiki bodies, bios. Markdown goes through
`render_user_content_html`, which disables raw-HTML passthrough at the parser,
checks every link scheme, and runs the result through an
[ammonia](https://crates.io/crates/ammonia) allowlist. HTML that arrives as
HTML goes through `sanitize_user_html`, the same allowlist.

```rust
let html = autumn_rich_text::render_user_content_html("**hi** [x](javascript:alert(1))");
assert!(html.contains("<strong>hi</strong>"));
assert!(!html.contains("javascript:"));
```

Most apps never name this crate. autumn-web re-exports every item at
`autumn_web::markdown` behind its `markdown` feature, and adds
`markdown::render_user_content`, which returns a `maud::Markup`.
autumn-constela renders its `markdown` node kind through the same function.
Depend on this crate directly only where you need the sanitizer without the
web stack.

The guarantee and the allowlist are in the crate documentation and in
[docs/guide/rich-text.md](https://github.com/autumn-foundation/autumn/blob/trunk/docs/guide/rich-text.md).
