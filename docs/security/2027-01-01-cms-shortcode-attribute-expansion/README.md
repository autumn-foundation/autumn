# cms starter: shortcode expansion runs inside sanitized attribute values

- **Date:** 2027-01-01
- **Issue:** #4337
- **Class:** row 5 — a primitive weaker than its documented contract (stored XSS)
- **Surface:** `cms` starter content pipeline (`autumn new --starter cms`,
  mirrored at `examples/cms`). Shortcodes are a starter feature; `expand` does
  not exist in `crates/autumn-web/src`.

## Threat model

Against an app scaffolded from the `cms` starter that registers a shortcode
handler interpolating request-influenced data into an HTML attribute value —
exactly as the `add_shortcode`/`escape_html` docs describe as safe — an
attacker who is a Contributor or Author (EditPosts only) can store a post body
whose markdown link title or image `alt`/`title` carries that shortcode, and
have attacker-chosen attributes land on an element in every reader's browser,
including an Administrator's (stored XSS) — and the app author did nothing the
docs told them not to do.

## Mechanism

`render_content` ran `shortcodes::expand` over the whole sanitized HTML string.
`expand` has no notion of tag boundaries, so a shortcode kept by the sanitizer
inside an attribute value expanded there. A handler emits its own `"` around
its markup; expanded inside an attribute those quotes break out of it, and the
following tokens become attributes on the surrounding element. `escape_html`
(which escapes `& < > " '` but not space or `=`) does not prevent this: the
breakout is driven by the handler's structural quotes, and attacker tokens
without HTML metacharacters survive escaping and land in attribute context.

`trunk-failure.txt` shows the reproduction test failing on trunk-dev:
`title="<aside class="border-l-4">SENTINEL</aside>"` — the handler expanded
inside the `title` attribute. `after.txt` shows it passing after the fix.

## Caveat

The stock scaffold is not exploitable. Its only registered handlers are `note`
(fixed class; user `text` escaped, placed in element text content) and `year`
(no quotes); the `note` breakout injects only inert fixed class tokens. The
gap bites an app that adds an attribute-interpolating handler on the
documented guidance.

## Fix

`shortcodes::expand_in_text` expands only the text content of the sanitized
HTML, never inside `<…>`. `render_content` calls it in place of `expand`. The
sanitizer's output is well-formed (every `<` closed by a later `>`, no literal
`>` in an attribute value), so a tag-aware split is sufficient. Applied to both
the built-in starter and the pinned `examples/cms` copy.

## Verification

- `cargo test -p cms --lib` — 120 pass, including the new
  `shortcodes_do_not_expand_inside_a_sanitized_attribute` and the existing
  `content_pipeline_sanitizes_before_shortcodes_expand`.
- `cargo test -p autumn-cli --bins embedded_cms_matches_example_cms` — the
  starter and `examples/cms` stay byte-identical.
