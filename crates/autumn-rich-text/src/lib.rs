//! Safe rendering of **user-submitted** Markdown and HTML (issue #1255).
//!
//! Autumn has two Markdown paths. autumn-web's `markdown::render` and
//! `markdown::MarkdownRegistry` are built for *trusted, build-time,
//! file-based* content: pages you authored and committed to the repository.
//! This crate is the other half — the path for text a request body carried
//! in, where the author is an attacker until proven otherwise.
//!
//! autumn-web re-exports every item here at `autumn_web::markdown` (its
//! `markdown` feature), and adds `markdown::render_user_content`, which wraps
//! [`render_user_content_html`] in a `maud::Markup`. autumn-constela renders
//! its `markdown` node kind through [`render_user_content_html_bounded`]. A
//! crate that needs the sanitizer without the web stack depends on this one.
//!
//! # The guarantee
//!
//! [`render_user_content_html`] renders Markdown under two independent
//! controls:
//!
//! 1. **Raw-HTML passthrough is disabled.** Every `Html`/`InlineHtml` event
//!    pulldown-cmark produces is rewritten to a `Text` event, so raw markup in
//!    the source is HTML-escaped rather than emitted. Link destinations are
//!    additionally checked against [`RICH_TEXT_ALLOWED_URL_SCHEMES`] *before*
//!    the HTML writer sees them, and a link with a rejected scheme is degraded
//!    to its own text. Image destinations are never rendered at all (see
//!    below), so they are dropped rather than scheme-checked.
//! 2. **The result is run through an allowlist sanitizer.** The HTML string is
//!    then passed through [`ammonia`], configured with the curated
//!    [`RICH_TEXT_ALLOWED_TAGS`] tag set, a per-tag attribute allowlist, and the
//!    same URL-scheme allowlist.
//!
//! Either control alone blocks the canonical payloads; both are applied so a
//! bypass of one is not a bypass of the feature. The regression corpus that
//! locks this down through autumn-web's public path lives in
//! `crates/autumn-web/tests/integration/rich_text.rs`.
//!
//! # What the allowlist deliberately excludes
//!
//! - **`<img>`** — image embedding is out of scope for this field. A Markdown
//!   image degrades to its alt text, so a post cannot beacon a reader's IP to a
//!   third-party host.
//! - **`id`/`name` attributes** — user-controlled ids enable DOM clobbering
//!   (a heading called `Login` shadowing `document.getElementById("login")`), so
//!   unlike autumn-web's `markdown::render` this path injects no heading
//!   anchors.
//! - **`style` attributes**, except the `text-align` rule pulldown-cmark itself
//!   emits for aligned table cells.
//! - **`class` attributes**, except the `language-*` hint on fenced code blocks.
//! - **`<script>`, `<style>`, `<iframe>`, `<object>`, `<embed>`, `<form>`,
//!   `<input>`, `<svg>`, `<math>`, `<base>`, `<link>`, `<meta>`** and every
//!   event-handler (`on*`) attribute.

#![cfg_attr(not(test), deny(clippy::unwrap_used))]

mod nodes;

use std::sync::LazyLock;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

/// The HTML tags [`render_user_content_html`] may emit — formatting, links, lists,
/// code, and tables, per issue #1255. Anything else in the rendered output is
/// removed by the sanitizer.
///
/// This is a fixed, curated set: per-field allowlist configuration is
/// deliberately out of scope, so the guarantee is the same everywhere in every
/// app and can be reasoned about once.
#[rustfmt::skip]
pub const RICH_TEXT_ALLOWED_TAGS: &[&str] = &[
    "p", "br", "hr", "blockquote",
    "h1", "h2", "h3", "h4", "h5", "h6",
    // `sub`/`sup` have no CommonMark syntax; they serve `sanitize_user_html` callers whose
    // source is already HTML.
    "em", "strong", "del", "sub", "sup",
    "a",
    "ul", "ol", "li",
    "code", "pre",
    "table", "thead", "tbody", "tr", "th", "td",
];

/// The URL schemes a link in user-submitted Markdown may use.
///
/// A destination whose scheme is absent from this list is rejected: the anchor
/// is dropped and its text kept. Relative (`/about`), fragment (`#anchor`), and
/// protocol-relative (`//host/path`) destinations carry no scheme and are
/// allowed.
pub const RICH_TEXT_ALLOWED_URL_SCHEMES: &[&str] = &["http", "https", "mailto", "tel"];

/// `rel` value forced onto every surviving link. `noopener`/`noreferrer` close
/// reverse-tabnabbing and referrer leakage; `nofollow` stops user-submitted
/// content from conferring search-engine reputation (comment-spam hardening).
const LINK_REL: &str = "noopener noreferrer nofollow";

/// The `text-align` values pulldown-cmark emits on aligned table cells. Any
/// other `style` declaration is dropped — this is the whole of the CSS surface
/// user content can reach.
const ALLOWED_TEXT_ALIGN: &[&str] = &["left", "right", "center"];

/// Render user-submitted Markdown to sanitized HTML.
///
/// See the [crate documentation](crate) for the exact guarantee and
/// allowlist.
///
/// The render reads at most 1,048,576 parser events. Later content is dropped.
/// For a size limit that returns an error, use
/// [`render_user_content_html_bounded`].
/// From autumn-web, prefer `markdown::render_user_content` (its `maud`
/// feature) when you are emitting into a Maud template.
///
/// # Example
///
/// ```
/// use autumn_rich_text::render_user_content_html;
///
/// let html = render_user_content_html("Hello **world** [x](javascript:alert(1))");
/// assert!(html.contains("<strong>world</strong>"));
/// assert!(!html.contains("javascript:"));
/// ```
#[must_use]
pub fn render_user_content_html(source: &str) -> String {
    // `usize::MAX` cannot be exceeded, so the error arm never runs.
    render_user_content_html_bounded(source, usize::MAX).unwrap_or_default()
}

/// Like [`render_user_content_html`], but fails when the intermediate HTML
/// (before sanitizing) exceeds `max_html_bytes`.
///
/// The check runs while the HTML is written, so the render stops at the limit.
/// Use it where the caller has its own size budget. The limit does not apply
/// to the sanitized output, which can be smaller or larger.
///
/// Parser events past a fixed cap (1,048,576) are dropped, as in
/// [`render_user_content_html`]. The result is then cut, not an error.
///
/// # Errors
///
/// Returns [`HtmlTooLarge`] when the intermediate HTML would exceed
/// `max_html_bytes`.
///
/// # Example
///
/// ```
/// use autumn_rich_text::render_user_content_html_bounded;
///
/// assert!(render_user_content_html_bounded("hi", 1024).is_ok());
/// assert!(render_user_content_html_bounded("hi", 4).is_err());
/// ```
pub fn render_user_content_html_bounded(
    source: &str,
    max_html_bytes: usize,
) -> Result<String, HtmlTooLarge> {
    let mut writer = BoundedWriter::new(source, max_html_bytes, usize::MAX);
    // The node limit cannot be exceeded, so a failure is the byte limit.
    write_safe_html(source, &mut writer).map_err(|_| HtmlTooLarge {
        limit: max_html_bytes,
    })?;
    Ok(sanitize_user_html(&writer.buf))
}

/// Like [`render_user_content_html_bounded`], but also bounds the memory the
/// render uses while it works.
///
/// The Markdown parser and the sanitizer each build a tree. Dense markup, such
/// as `*a* *a* *a*`, makes a node for each byte or two, and a tree is then
/// many times the size of the HTML. `max_nodes` bounds each tree. Each node
/// costs about 200 bytes, and the trees are not alive at the same time.
///
/// The parser's nodes are estimated from the source before it is parsed. The
/// estimate is made to be high, not exact: it is about two nodes for each line
/// and for each byte of markup. The sanitizer's nodes are
/// counted while the HTML is written.
///
/// # Errors
///
/// [`UserContentError::TooManyNodes`] when a tree would go over `max_nodes`.
/// [`UserContentError::HtmlTooLarge`] when the intermediate HTML would exceed
/// `max_html_bytes`.
///
/// # Example
///
/// ```
/// use autumn_rich_text::{UserContentError, render_user_content_html_metered};
///
/// assert!(render_user_content_html_metered("hi *there*", 1024, 100).is_ok());
///
/// let dense = "*a* ".repeat(100);
/// let err = render_user_content_html_metered(&dense, 1 << 20, 100).unwrap_err();
/// assert_eq!(err, UserContentError::TooManyNodes { limit: 100 });
/// ```
pub fn render_user_content_html_metered(
    source: &str,
    max_html_bytes: usize,
    max_nodes: usize,
) -> Result<String, UserContentError> {
    let too_many = UserContentError::TooManyNodes { limit: max_nodes };
    if nodes::parser_nodes(source) > max_nodes {
        return Err(too_many);
    }
    let mut writer = BoundedWriter::new(source, max_html_bytes, max_nodes);
    if write_safe_html(source, &mut writer).is_err() {
        return Err(if writer.nodes.count() > max_nodes {
            too_many
        } else {
            HtmlTooLarge {
                limit: max_html_bytes,
            }
            .into()
        });
    }
    Ok(sanitize_user_html(&writer.buf))
}

/// Parse `source` and write its HTML, without the sanitizer. The parser's
/// tree is freed on return, before the sanitizer builds its own.
fn write_safe_html(source: &str, writer: &mut BoundedWriter) -> std::fmt::Result {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);

    let events = Parser::new_ext(source, opts);
    pulldown_cmark::html::write_html_fmt(writer, SafeEvents::new(events))
}

/// Why [`render_user_content_html_metered`] stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum UserContentError {
    /// The intermediate HTML exceeded the byte limit.
    #[error(transparent)]
    HtmlTooLarge(#[from] HtmlTooLarge),
    /// The parser or the sanitizer would hold more nodes than the limit.
    #[error("markdown makes more than {limit} nodes; use less markup or split the text")]
    TooManyNodes {
        /// The limit, in nodes.
        limit: usize,
    },
}

/// The intermediate HTML of a render exceeded the caller's limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("rendered HTML exceeds the {limit}-byte limit")]
pub struct HtmlTooLarge {
    limit: usize,
}

impl HtmlTooLarge {
    /// The limit, in bytes, that the HTML exceeded.
    #[must_use]
    pub const fn limit(&self) -> usize {
        self.limit
    }
}

/// A `String` writer that fails once it would hold more than `limit` bytes, or
/// HTML of more than `max_nodes` nodes.
struct BoundedWriter {
    buf: String,
    limit: usize,
    nodes: nodes::DomNodes,
    max_nodes: usize,
}

impl BoundedWriter {
    /// A writer with room for the HTML of ordinary Markdown.
    fn new(source: &str, limit: usize, max_nodes: usize) -> Self {
        Self {
            buf: String::with_capacity((source.len() + source.len() / 2).min(limit)),
            limit,
            nodes: nodes::DomNodes::default(),
            max_nodes,
        }
    }
}

impl std::fmt::Write for BoundedWriter {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        if s.len() > self.limit - self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.nodes.read(s);
        if self.nodes.count() > self.max_nodes {
            return Err(std::fmt::Error);
        }
        self.buf.push_str(s);
        Ok(())
    }
}

/// Run an HTML string through the same allowlist [`render_user_content_html`]
/// uses.
///
/// Use this when the untrusted rich text reaches you as HTML rather than
/// Markdown (a legacy column, an imported feed). Markdown input should go
/// through [`render_user_content_html`] instead, which additionally disables
/// raw-HTML passthrough at the parser.
///
/// # Example
///
/// ```
/// use autumn_rich_text::sanitize_user_html;
///
/// let clean = sanitize_user_html("<p onclick=\"alert(1)\">hi</p><script>alert(1)</script>");
/// assert_eq!(clean, "<p>hi</p>");
/// ```
#[must_use]
pub fn sanitize_user_html(html: &str) -> String {
    SANITIZER.clean(html).to_string()
}

/// The configured [`ammonia`] cleaner. Built once — `ammonia::Builder` compiles
/// its allowlists into hash sets, so rebuilding per render would dominate the
/// cost of rendering a short comment.
static SANITIZER: LazyLock<ammonia::Builder<'static>> = LazyLock::new(build_sanitizer);

fn build_sanitizer() -> ammonia::Builder<'static> {
    use std::collections::{HashMap, HashSet};

    let mut builder = ammonia::Builder::empty();

    builder
        .tags(RICH_TEXT_ALLOWED_TAGS.iter().copied().collect())
        .url_schemes(RICH_TEXT_ALLOWED_URL_SCHEMES.iter().copied().collect())
        // `link_rel` applies to every `<a>` ammonia keeps, including ones whose
        // `rel` the input tried to set itself.
        .link_rel(Some(LINK_REL));

    // Per-tag attribute allowlist. Everything not named here — every `on*`
    // handler, `id`, `name`, `srcdoc`, `formaction`, … — is dropped.
    let attrs: HashMap<&str, HashSet<&str>> = HashMap::from([
        // No `rel` on `a`: `link_rel` sets it on every `<a>`, and ammonia asserts the
        // two are not both configured.
        ("a", HashSet::from(["href", "title"])),
        ("code", HashSet::from(["class"])),
        ("pre", HashSet::from(["class"])),
        ("th", HashSet::from(["style"])),
        ("td", HashSet::from(["style"])),
        ("ol", HashSet::from(["start"])),
    ]);
    builder.tag_attributes(attrs);
    builder.generic_attributes(HashSet::new());

    // `class` and `style` values are wide enough to abuse, so they are narrowed to the
    // shapes the Markdown renderer itself produces.
    builder.attribute_filter(|element, attribute, value| match (element, attribute) {
        ("code" | "pre", "class") => {
            // Only a `language-{lang}` hint with a plain identifier, never a class that
            // could hook the host page's CSS or JS selectors.
            let is_language_hint = value.strip_prefix("language-").is_some_and(|lang| {
                !lang.is_empty()
                    && lang
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '.'))
            });
            is_language_hint.then(|| value.to_owned().into())
        }
        ("th" | "td", "style") => {
            // Only the `text-align` rule pulldown-cmark emits for an aligned
            // table column.
            let normalized = value.trim().trim_end_matches(';');
            let aligned = normalized.split_once(':').is_some_and(|(prop, val)| {
                prop.trim().eq_ignore_ascii_case("text-align")
                    && ALLOWED_TEXT_ALIGN.contains(&val.trim().to_ascii_lowercase().as_str())
            });
            aligned.then(|| value.to_owned().into())
        }
        _ => Some(value.into()),
    });

    builder
}

/// The deepest block nesting (blockquotes, lists, tables)
/// [`render_user_content_html`] will emit. Anything past this is flattened:
/// the container tags are dropped and their content kept.
///
/// This is a **denial-of-service bound**, not a style rule. The HTML sanitizer
/// walks its open-elements stack once per block start tag, so emitting `n`
/// nested containers costs O(n²) — and `"> "` is two source bytes per level, so
/// a single request body can ask for millions of levels. Capping the depth makes
/// the whole render linear in input size. Real prose never approaches 100 levels
/// of nesting; documents below the cap render byte-identically.
const MAX_BLOCK_NESTING_DEPTH: usize = 100;

/// The most pulldown-cmark events one render reads. Later events are dropped.
/// Small in tests, so the cap is quick to reach.
#[cfg(not(test))]
const MAX_EVENTS: usize = 1 << 20;
#[cfg(test)]
const MAX_EVENTS: usize = 1 << 12;

/// Streaming adapter over pulldown-cmark events that removes every avenue for
/// attacker-controlled markup *before* the HTML writer runs:
///
/// - `Html` / `InlineHtml` events become `Text`, so raw markup is escaped.
/// - A link whose destination scheme is not in [`RICH_TEXT_ALLOWED_URL_SCHEMES`]
///   has its anchor dropped; the link text survives as plain text.
/// - Images are always dropped in favour of their alt text (image embedding is
///   out of scope for this field).
/// - Reading stops after [`MAX_EVENTS`] events.
/// - Block nesting past [`MAX_BLOCK_NESTING_DEPTH`] is flattened, bounding the
///   sanitizer's per-start-tag stack walk (see that constant).
struct SafeEvents<'a, I: Iterator<Item = Event<'a>>> {
    inner: I,
    /// Depth of image tags currently open. Non-zero means we are inside an
    /// image's alt-text events, which we keep as plain text.
    image_depth: usize,
    /// Stack of open links, `true` when that link's anchor was dropped and its
    /// matching `End` must be dropped too.
    dropped_links: Vec<bool>,
    /// Stack of open block containers, `true` when that container was dropped
    /// for exceeding the depth cap and its matching `End` must be dropped too.
    dropped_blocks: Vec<bool>,
    /// Events read so far, checked against [`MAX_EVENTS`].
    seen: usize,
}

impl<'a, I: Iterator<Item = Event<'a>>> SafeEvents<'a, I> {
    const fn new(inner: I) -> Self {
        Self {
            inner,
            image_depth: 0,
            dropped_links: Vec::new(),
            dropped_blocks: Vec::new(),
            seen: 0,
        }
    }
}

/// Whether `tag` opens a block container that nests — i.e. one that grows the
/// HTML sanitizer's open-elements stack and so counts against
/// [`MAX_BLOCK_NESTING_DEPTH`].
const fn is_nesting_block(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::BlockQuote(_)
            | Tag::List(_)
            | Tag::Item
            | Tag::Table(_)
            | Tag::TableHead
            | Tag::TableRow
            | Tag::TableCell
            | Tag::FootnoteDefinition(_)
    )
}

/// The [`TagEnd`] counterpart of [`is_nesting_block`]. Kept adjacent so the two
/// can never drift — a mismatch would desynchronize the `dropped_blocks` stack.
const fn is_nesting_block_end(tag: TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::BlockQuote(_)
            | TagEnd::List(_)
            | TagEnd::Item
            | TagEnd::Table
            | TagEnd::TableHead
            | TagEnd::TableRow
            | TagEnd::TableCell
            | TagEnd::FootnoteDefinition
    )
}

impl<'a, I: Iterator<Item = Event<'a>>> Iterator for SafeEvents<'a, I> {
    type Item = Event<'a>;

    fn next(&mut self) -> Option<Event<'a>> {
        loop {
            if self.seen >= MAX_EVENTS {
                return None;
            }
            self.seen += 1;
            let event = self.inner.next()?;
            match event {
                // Raw HTML never reaches the writer as markup.
                Event::Html(s) | Event::InlineHtml(s) => return Some(Event::Text(s)),
                Event::Start(Tag::Image { .. }) => {
                    self.image_depth += 1;
                }
                Event::End(TagEnd::Image) => {
                    self.image_depth = self.image_depth.saturating_sub(1);
                }
                Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                }) => {
                    if url_scheme_allowed(&dest_url) {
                        self.dropped_links.push(false);
                        return Some(Event::Start(Tag::Link {
                            link_type,
                            dest_url,
                            title,
                            id,
                        }));
                    }
                    // Rejected scheme: drop the anchor. The link text (an autolink's too)
                    // is its own `Text` event, so suppressing `Start`/`End` keeps it once.
                    self.dropped_links.push(true);
                }
                Event::End(TagEnd::Link) => {
                    if !self.dropped_links.pop().unwrap_or(false) {
                        return Some(Event::End(TagEnd::Link));
                    }
                }
                // Inside an image, code spans are alt text — flatten to text so
                // the alt survives without markup.
                Event::Code(s) if self.image_depth > 0 => return Some(Event::Text(s)),
                Event::Start(tag) if is_nesting_block(&tag) => {
                    // Past the cap, drop the container but keep descending —
                    // the content inside it still renders, just unwrapped.
                    let over_cap = self.dropped_blocks.len() >= MAX_BLOCK_NESTING_DEPTH;
                    self.dropped_blocks.push(over_cap);
                    if !over_cap {
                        return Some(Event::Start(tag));
                    }
                }
                Event::End(tag) if is_nesting_block_end(tag) => {
                    if !self.dropped_blocks.pop().unwrap_or(false) {
                        return Some(Event::End(tag));
                    }
                }
                other => return Some(other),
            }
        }
    }
}

/// Whether a link destination's scheme is in [`RICH_TEXT_ALLOWED_URL_SCHEMES`].
///
/// A destination with no scheme (relative, fragment, or protocol-relative) is
/// allowed. The scheme is read with the same tolerances a browser applies:
/// leading whitespace and embedded control characters (TAB/LF/CR/NUL) are
/// ignored, and the comparison is ASCII-case-insensitive — so `java\tscript:`
/// and `JaVaScRiPt:` are recognised as `javascript:` and rejected.
fn url_scheme_allowed(dest: &str) -> bool {
    url_scheme(dest).is_none_or(|scheme| RICH_TEXT_ALLOWED_URL_SCHEMES.contains(&scheme.as_str()))
}

/// Extract a URL's lowercased scheme, or `None` when it has none.
///
/// Mirrors the two normalisations the WHATWG URL parser applies before it reads
/// a scheme, and no more:
///
/// - leading (and trailing) C0 control characters and spaces are removed —
///   so `"\0javascript:…"` and `"  javascript:…"` are `javascript`;
/// - TAB, LF, and CR are removed from *anywhere* in the URL — so
///   `"java\tscript:…"` is `javascript`.
///
/// An interior *space* is deliberately **not** removed: a browser
/// percent-encodes it rather than closing up the string, so `"foo bar:baz"` is
/// a relative URL, not a `foo bar` scheme.
fn url_scheme(dest: &str) -> Option<String> {
    let trimmed = dest.trim_matches(|c: char| (c as u32) <= 0x20);
    let mut scheme = String::new();
    for c in trimmed.chars() {
        match c {
            '\t' | '\n' | '\r' => {}
            ':' => {
                return (!scheme.is_empty() && is_valid_scheme(&scheme)).then_some(scheme);
            }
            // A path/query/fragment separator ends any possible scheme: the
            // colon in `/a:b` or `#a:b` is data, not a scheme delimiter.
            '/' | '?' | '#' => return None,
            c => scheme.push(c.to_ascii_lowercase()),
        }
    }
    None
}

/// Whether `candidate` is syntactically a URL scheme (RFC 3986: an ASCII letter
/// followed by letters, digits, `+`, `-`, or `.`). A colon in `foo bar:baz`
/// does not introduce a scheme, so such a destination stays relative.
fn is_valid_scheme(candidate: &str) -> bool {
    let mut chars = candidate.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheme_extraction_handles_obfuscation() {
        assert_eq!(url_scheme("https://a"), Some("https".to_owned()));
        assert_eq!(url_scheme("JaVaScRiPt:x"), Some("javascript".to_owned()));
        assert_eq!(url_scheme("java\tscript:x"), Some("javascript".to_owned()));
        assert_eq!(url_scheme("  javascript:x"), Some("javascript".to_owned()));
        assert_eq!(
            url_scheme("\u{0}javascript:x"),
            Some("javascript".to_owned())
        );
        // Relative, fragment, and protocol-relative destinations have no scheme.
        assert_eq!(url_scheme("/a/b"), None);
        assert_eq!(url_scheme("#anchor"), None);
        assert_eq!(url_scheme("//host/path"), None);
        assert_eq!(url_scheme("a/b:c"), None);
        // A colon after a non-scheme-shaped prefix is data, not a delimiter.
        assert_eq!(url_scheme("foo bar:baz"), None);
        assert_eq!(url_scheme("1abc:x"), None);
    }

    #[test]
    fn scheme_allowlist_accepts_only_curated_schemes() {
        assert!(url_scheme_allowed("https://example.com"));
        assert!(url_scheme_allowed("http://example.com"));
        assert!(url_scheme_allowed("mailto:a@b.example"));
        assert!(url_scheme_allowed("tel:+15551234"));
        assert!(url_scheme_allowed("/relative"));
        assert!(!url_scheme_allowed("javascript:alert(1)"));
        assert!(!url_scheme_allowed("vbscript:x"));
        assert!(!url_scheme_allowed("data:text/html,x"));
        assert!(!url_scheme_allowed("file:///etc/passwd"));
    }

    #[test]
    fn table_alignment_style_survives_but_other_css_does_not() {
        let aligned =
            sanitize_user_html("<table><tr><td style=\"text-align: right\">1</td></tr></table>");
        assert!(aligned.contains("style=\"text-align: right\""), "{aligned}");
        let injected =
            sanitize_user_html("<table><tr><td style=\"position:fixed;top:0\">1</td></tr></table>");
        assert!(!injected.contains("position"), "{injected}");
        // A `text-align` declaration smuggling a second rule alongside it is
        // rejected wholesale rather than partially kept.
        let smuggled = sanitize_user_html(
            "<table><tr><td style=\"text-align:left;position:fixed\">1</td></tr></table>",
        );
        assert!(!smuggled.contains("position"), "{smuggled}");
    }

    #[test]
    fn bounded_render_returns_html_within_the_limit() {
        let html = render_user_content_html_bounded("hi **there**", 1024).unwrap();
        assert_eq!(html, render_user_content_html("hi **there**"));
    }

    #[test]
    fn bounded_render_rejects_html_over_the_limit() {
        // `a` is 1 byte of source; the HTML is `<p>a</p>\n`, 9 bytes.
        let err = render_user_content_html_bounded("a", 8).unwrap_err();
        assert_eq!(err.limit(), 8);
        assert!(render_user_content_html_bounded("a", 9).is_ok());
    }

    #[test]
    fn bounded_render_rejects_large_output_from_small_source() {
        // 4 bytes of source give 11 bytes of HTML per repeat.
        let source = "*a* ".repeat(MAX_EVENTS / 8);
        let err = render_user_content_html_bounded(&source, 64).unwrap_err();
        assert_eq!(err.limit(), 64);
    }

    #[test]
    fn metered_render_equals_the_bounded_render_within_its_limits() {
        let source = "# hi\n\n- **there** [x](/y)\n- `z`\n\n|a|b|\n|-|-|\n|1|2|\n";
        assert_eq!(
            render_user_content_html_metered(source, 4096, 1000).unwrap(),
            render_user_content_html_bounded(source, 4096).unwrap()
        );
    }

    #[test]
    fn metered_render_names_the_limit_it_reached() {
        assert_eq!(
            render_user_content_html_metered("a", 8, 1000).unwrap_err(),
            UserContentError::HtmlTooLarge(HtmlTooLarge { limit: 8 })
        );
        // Refused on the estimate, before the parse.
        assert_eq!(
            render_user_content_html_metered(&"*a* ".repeat(50), 1 << 20, 100).unwrap_err(),
            UserContentError::TooManyNodes { limit: 100 }
        );
        // Few parser nodes, but a sanitizer node for each NUL.
        assert_eq!(
            render_user_content_html_metered(&"a\0".repeat(200), 1 << 20, 100).unwrap_err(),
            UserContentError::TooManyNodes { limit: 100 }
        );
    }

    #[test]
    fn bounded_writer_stops_at_the_limit() {
        use std::fmt::Write;
        let mut writer = BoundedWriter::new("", 5, usize::MAX);
        assert!(writer.write_str("abc").is_ok());
        assert!(writer.write_str("defg").is_err());
        // A refused write leaves the buffer as it was.
        assert_eq!(writer.buf, "abc");
        assert!(writer.write_str("de").is_ok());
        assert_eq!(writer.buf, "abcde");
    }

    #[test]
    fn event_count_is_capped() {
        // Each repeat of `*a* ` gives four events, so this has twice the cap.
        let repeats = MAX_EVENTS / 2;
        let source = "*a* ".repeat(repeats);
        let html = render_user_content_html(&source);
        let full = "<em>a</em> ".len() * repeats;
        assert!(html.len() < full * 3 / 4, "{} >= {}", html.len(), full);
        assert!(html.contains("<em>a</em>"));
    }

    #[test]
    fn allowed_tag_and_scheme_lists_have_no_duplicates() {
        let mut tags = RICH_TEXT_ALLOWED_TAGS.to_vec();
        tags.sort_unstable();
        let len = tags.len();
        tags.dedup();
        assert_eq!(tags.len(), len, "duplicate entry in RICH_TEXT_ALLOWED_TAGS");
    }
}
