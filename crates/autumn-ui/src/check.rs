//! A check over every fixture, for one test in a UI crate.
//!
//! `catalogue` (feature `preview`) and [`catalogue_with`] render each
//! fixture as the preview serves it, follow each `hx-*` URL to its mock
//! route, and fail on:
//!
//! - an inline `style` attribute or `<style>` element,
//! - an inline `<script>` or an `on*` handler attribute (a JSON `<script>`,
//!   such as JSON-LD, is data and passes),
//! - a class that no linked stylesheet has a rule for,
//! - a `/static/` URL that names no file,
//! - an `hx-*` URL that no mock route answers.
//!
//! The default policy refuses inline style and script, so a page that passes
//! here also loads under it. Classes are read from the stylesheets the page
//! links. [`GENERATED`] lists a stylesheet a build writes. When it is not
//! built yet, the check does not fail on it and skips the class rule for
//! that page.
//!
//! ```no_run
//! # fn catalogue() -> autumn_ui::fixture::Catalogue { autumn_ui::fixture::Catalogue::new() }
//! #[test]
//! fn every_fixture_passes_the_catalogue_check() {
//!     let static_dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../static");
//!     if let Err(problems) = autumn_ui::check::catalogue(&catalogue(), static_dir) {
//!         panic!("{}", autumn_ui::check::report(&problems));
//!     }
//! }
//! ```

use std::collections::BTreeSet;
use std::fmt;

use crate::assets::Unhashed;
use crate::fixture::{Catalogue, CatalogueError, Method, MockRequest};

/// Stylesheets a build writes, such as Tailwind's output. One that is not
/// built yet is not a missing file.
pub const GENERATED: &[&str] = &["/static/css/autumn.css"];

/// Where a problem is.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    /// The fixture with this id.
    Fixture(String),
    /// The fragment this mock route answers with.
    Mock(Method, String),
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fixture(id) => write!(f, "fixture `{id}`"),
            Self::Mock(method, path) => write!(f, "mock {method:?} {path}"),
        }
    }
}

/// One thing [`catalogue_with`] finds.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Problem {
    /// A fixture id or mock route is malformed or repeated.
    Catalogue(String),
    /// A `style` attribute or a `<style>` element.
    InlineStyle(Source),
    /// A `<script>` with no `src` that does not hold JSON.
    InlineScript(Source),
    /// An `on*` attribute, such as `onclick`.
    InlineHandler(Source, String),
    /// A class with no rule in any stylesheet the page links.
    UnstyledClass(Source, String),
    /// A `/static/` URL that names no file.
    MissingFile(Source, String),
    /// An `hx-*` URL that no mock route answers.
    Unanswered(Source, Method, String),
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Catalogue(message) => write!(f, "catalogue: {message}"),
            Self::InlineStyle(at) => write!(f, "{at}: inline style; use a class"),
            Self::InlineScript(at) => {
                write!(f, "{at}: inline script; load a file from /static/")
            }
            Self::InlineHandler(at, name) => {
                write!(f, "{at}: `{name}` handler; bind it from a script file")
            }
            Self::UnstyledClass(at, class) => {
                write!(
                    f,
                    "{at}: class `{class}` has no rule in a linked stylesheet"
                )
            }
            Self::MissingFile(at, url) => write!(f, "{at}: `{url}` names no file"),
            Self::Unanswered(at, method, url) => {
                write!(f, "{at}: no mock route answers {method:?} {url}")
            }
        }
    }
}

/// Each problem on its own line, for a test failure message.
#[must_use]
pub fn report(problems: &[Problem]) -> String {
    let mut out = format!("{} catalogue problem(s):", problems.len());
    for problem in problems {
        out.push_str("\n  ");
        out.push_str(&problem.to_string());
    }
    out
}

/// Check `catalogue` as the preview serves it with `static_dir` as the app's
/// `static/`. See the [module docs](self).
///
/// # Errors
///
/// Returns every problem found, sorted.
#[cfg(feature = "preview")]
pub fn catalogue(
    catalogue: &Catalogue,
    static_dir: impl Into<std::path::PathBuf>,
) -> Result<(), Vec<Problem>> {
    crate::preview::Preview::new(catalogue.clone())
        .static_dir(static_dir)
        .check()
}

/// Check `catalogue`, reading each served file through `fetch`. `fetch`
/// takes a served path, such as `/static/css/app.css`, and gives its bytes,
/// or `None` for no file.
///
/// # Errors
///
/// Returns every problem found, sorted.
pub fn catalogue_with(
    catalogue: &Catalogue,
    fetch: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Result<(), Vec<Problem>> {
    let mut problems = BTreeSet::new();
    if let Err(errors) = catalogue.validate() {
        problems.extend(
            errors
                .iter()
                .map(CatalogueError::to_string)
                .map(Problem::Catalogue),
        );
    }
    for fixture in catalogue.fixtures() {
        let html = catalogue.render(fixture, &Unhashed).into_string();
        let page = scan(&html);
        // A fragment is checked against the stylesheets of each page that
        // loads it, so the visited set is per fixture.
        let classes = stylesheet_classes(&page.stylesheets, fetch);
        let mut followed = BTreeSet::new();
        let mut queue = vec![(Source::Fixture(fixture.id.to_owned()), page)];
        while let Some((source, found)) = queue.pop() {
            for (method, url) in &found.hx {
                let target = url.split('#').next().unwrap_or(url);
                let (path, query) = target.split_once('?').unwrap_or((target, ""));
                if !catalogue.answers(*method, path) {
                    problems.insert(Problem::Unanswered(source.clone(), *method, url.clone()));
                } else if followed.insert((*method, target.to_owned())) {
                    let fragment = catalogue
                        .respond(&MockRequest::new(*method, path).query(query))
                        .map(maud::Markup::into_string)
                        .unwrap_or_default();
                    queue.push((Source::Mock(*method, target.to_owned()), scan(&fragment)));
                }
            }
            problems.extend(found.problems(&source, classes.as_ref(), fetch));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.into_iter().collect())
    }
}

/// The classes the stylesheets define, or `None` when one is missing: then
/// the class rule cannot tell, and the missing file is reported on its own.
fn stylesheet_classes(
    stylesheets: &[String],
    fetch: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> Option<BTreeSet<String>> {
    let mut classes = BTreeSet::new();
    for url in stylesheets {
        let css = fetch(url)?;
        classes.extend(css_classes(&String::from_utf8_lossy(&css)));
    }
    Some(classes)
}

/// What one page or fragment uses.
#[derive(Debug, Default, PartialEq, Eq)]
struct Scan {
    inline_styles: usize,
    inline_scripts: usize,
    handlers: BTreeSet<String>,
    classes: BTreeSet<String>,
    files: BTreeSet<String>,
    stylesheets: Vec<String>,
    hx: Vec<(Method, String)>,
}

impl Scan {
    fn problems(
        &self,
        at: &Source,
        classes: Option<&BTreeSet<String>>,
        fetch: &dyn Fn(&str) -> Option<Vec<u8>>,
    ) -> Vec<Problem> {
        let mut out = Vec::new();
        if self.inline_styles > 0 {
            out.push(Problem::InlineStyle(at.clone()));
        }
        if self.inline_scripts > 0 {
            out.push(Problem::InlineScript(at.clone()));
        }
        out.extend(
            self.handlers
                .iter()
                .map(|name| Problem::InlineHandler(at.clone(), name.clone())),
        );
        if let Some(defined) = classes {
            out.extend(
                self.classes
                    .difference(defined)
                    .map(|class| Problem::UnstyledClass(at.clone(), class.clone())),
            );
        }
        out.extend(
            self.files
                .iter()
                .filter(|url| !GENERATED.contains(&url.as_str()) && fetch(url).is_none())
                .map(|url| Problem::MissingFile(at.clone(), url.clone())),
        );
        out
    }
}

/// Read the tags of `html`, which maud writes with quoted attributes.
fn scan(html: &str) -> Scan {
    let mut found = Scan::default();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        rest = &rest[at + 1..];
        if let Some(after) = rest.strip_prefix("!--") {
            rest = after.split_once("-->").map_or("", |(_, r)| r);
            continue;
        }
        if rest.starts_with(['!', '/', '?']) {
            rest = rest.split_once('>').map_or("", |(_, r)| r);
            continue;
        }
        let name_len = rest
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(rest.len());
        let name = rest[..name_len].to_ascii_lowercase();
        let (attributes, after) = split_tag(&rest[name_len..]);
        rest = after;
        found.tag(&name, &attributes);
        if name == "script" || name == "style" {
            let close = format!("</{name}");
            let end = rest.to_ascii_lowercase().find(&close).unwrap_or(rest.len());
            let body = &rest[..end];
            rest = &rest[end..];
            if name == "style" {
                found.inline_styles += 1;
            } else if !attributes.iter().any(|(n, _)| n == "src")
                && !is_json_script(&attributes)
                && !body.trim().is_empty()
            {
                found.inline_scripts += 1;
            }
        }
    }
    found
}

impl Scan {
    fn tag(&mut self, name: &str, attributes: &[(String, String)]) {
        let value = |wanted: &str| {
            attributes
                .iter()
                .find(|(n, _)| n == wanted)
                .map(|(_, v)| v.as_str())
        };
        for (attr, text) in attributes {
            match attr.as_str() {
                "style" => self.inline_styles += 1,
                "class" => self
                    .classes
                    .extend(text.split_whitespace().map(str::to_owned)),
                "href" | "src" if served(text) => {
                    self.files.insert(strip_query(text).to_owned());
                }
                _ => {}
            }
            if attr.len() > 2
                && attr.starts_with("on")
                && attr.bytes().all(|b| b.is_ascii_lowercase())
            {
                self.handlers.insert(attr.clone());
            }
            if let Some(word) = attr.strip_prefix("hx-")
                && let Some(method) = Method::parse(&word.to_ascii_uppercase())
                && text.starts_with('/')
            {
                self.hx.push((method, text.clone()));
            }
        }
        let is_stylesheet = value("rel").is_some_and(|rel| {
            rel.split_whitespace()
                .any(|r| r.eq_ignore_ascii_case("stylesheet"))
        });
        if name == "link"
            && is_stylesheet
            && let Some(href) = value("href").filter(|h| served(h))
        {
            self.stylesheets.push(strip_query(href).to_owned());
        }
    }
}

/// Whether a `<script>` with these attributes holds JSON, such as JSON-LD.
/// The browser does not run it, so `script-src` does not apply to it. An
/// import map or a speculation rule set is JSON too, but its type is not a
/// JSON type and the policy does apply.
///
/// Attribute names are lowercase. autumn-web's widget checks use this too.
#[doc(hidden)]
#[must_use]
pub fn is_json_script(attributes: &[(String, String)]) -> bool {
    let Some((_, value)) = attributes.iter().find(|(name, _)| name == "type") else {
        return false;
    };
    let mime = value.split(';').next().unwrap_or_default();
    let mime = mime.trim().to_ascii_lowercase();
    matches!(mime.as_str(), "application/json" | "text/json")
        || (mime.contains('/') && mime.ends_with("+json"))
}

/// Whether the framework or the app serves `url`, so a file must exist.
fn served(url: &str) -> bool {
    url.starts_with("/static/") || url.starts_with("/__autumn/")
}

fn strip_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

/// The attributes of a tag and the text after its `>`. `rest` starts after
/// the tag name.
fn split_tag(rest: &str) -> (Vec<(String, String)>, &str) {
    let mut attributes = Vec::new();
    let mut chars = rest.char_indices().peekable();
    loop {
        while chars
            .next_if(|(_, c)| c.is_whitespace() || *c == '/')
            .is_some()
        {}
        let Some(&(start, c)) = chars.peek() else {
            return (attributes, "");
        };
        if c == '>' {
            return (attributes, &rest[start + 1..]);
        }
        let mut end = start;
        while let Some(&(i, c)) = chars.peek() {
            if c.is_whitespace() || matches!(c, '=' | '>' | '/') {
                break;
            }
            end = i + c.len_utf8();
            chars.next();
        }
        let name = rest[start..end].to_ascii_lowercase();
        let mut value = String::new();
        if chars.next_if(|(_, c)| *c == '=').is_some() {
            let quote = chars
                .next_if(|(_, c)| *c == '"' || *c == '\'')
                .map(|(_, c)| c);
            while let Some(&(_, c)) = chars.peek() {
                match quote {
                    Some(q) if c == q => {
                        chars.next();
                        break;
                    }
                    None if c.is_whitespace() || c == '>' => break,
                    _ => {
                        value.push(c);
                        chars.next();
                    }
                }
            }
        }
        if name.is_empty() {
            chars.next();
            continue;
        }
        attributes.push((name, unescape(&value)));
    }
}

/// Undo the escapes maud writes in an attribute value.
fn unescape(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Every class a selector in `css` names, with escapes such as `\:` undone.
fn css_classes(css: &str) -> BTreeSet<String> {
    // CSS reads CR LF, CR and form feed as one line end.
    let css = css.replace("\r\n", "\n").replace(['\r', '\u{c}'], "\n");
    let mut classes = BTreeSet::new();
    for prelude in preludes(&css) {
        if !prelude.trim_start().starts_with('@') {
            selector_classes(&prelude, &mut classes);
        }
    }
    classes
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// The text before each `{`: a selector, or an at-rule. An escaped
/// character, a quoted string, a comment or an unquoted `url(…)` does not
/// end a prelude. A string is kept as its two quotes only.
fn preludes(css: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut prelude = String::new();
    let mut chars = css.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                prelude.push(c);
                prelude.extend(chars.next());
            }
            '"' | '\'' => {
                skip_string(c, &mut chars);
                prelude.push(c);
                prelude.push(c);
            }
            '/' if chars.next_if_eq(&'*').is_some() => {
                skip_comment(&mut chars);
                prelude.push(' ');
            }
            '(' if ends_with_url(&prelude) => skip_url(&mut chars),
            '{' => out.push(std::mem::take(&mut prelude)),
            '}' | ';' => prelude.clear(),
            _ => prelude.push(c),
        }
    }
    out
}

/// Skip a string after its opening `quote`. A string without its closing
/// quote ends at the line end.
fn skip_string(quote: char, chars: &mut Chars<'_>) {
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '\n' => return,
            c if c == quote => return,
            _ => {}
        }
    }
}

/// Skip a comment after its `/*`. A comment without `*/` ends the input.
fn skip_comment(chars: &mut Chars<'_>) {
    while let Some(c) = chars.next() {
        if c == '*' && chars.next_if_eq(&'/').is_some() {
            return;
        }
    }
}

/// Whether `prelude` ends with the function name `url`, as in `url(`.
fn ends_with_url(prelude: &str) -> bool {
    let bytes = prelude.as_bytes();
    let Some(start) = bytes.len().checked_sub(3) else {
        return false;
    };
    bytes[start..].eq_ignore_ascii_case(b"url")
        && !bytes[..start].last().is_some_and(|&b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'\\') || b >= 0x80
        })
}

/// Skip an unquoted URL after `url(`. A quoted one is a string: leave it.
fn skip_url(chars: &mut Chars<'_>) {
    while chars.next_if(char::is_ascii_whitespace).is_some() {}
    if chars.peek().is_some_and(|c| matches!(c, '"' | '\'')) {
        return;
    }
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            ')' => return,
            _ => {}
        }
    }
}

/// Add each class that `selector` names to `classes`.
fn selector_classes(selector: &str, classes: &mut BTreeSet<String>) {
    let mut chars = selector.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            // An escaped `.`, as in `#a\.b`, does not start a class.
            unescape_css(&mut chars);
            continue;
        }
        if c != '.' {
            continue;
        }
        let mut class = String::new();
        // An unescaped digit cannot start a class, also after one `-`. An
        // escaped one can: Tailwind writes `2xl:block` as `.\\32 xl\\:block`.
        let mut ahead = chars.clone();
        ahead.next_if_eq(&'-');
        let starts_with_digit = ahead.peek().is_some_and(char::is_ascii_digit);
        while let Some(&c) = chars.peek() {
            if c == '\\' {
                chars.next();
                if let Some(escaped) = unescape_css(&mut chars) {
                    class.push(escaped);
                }
            } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
                class.push(c);
                chars.next();
            } else {
                break;
            }
        }
        if !class.is_empty() && !starts_with_digit {
            classes.insert(class);
        }
    }
}

/// The character after a `\\` in a selector: up to six hex digits and one
/// optional whitespace, or the next character as is.
fn unescape_css(chars: &mut Chars<'_>) -> Option<char> {
    let mut hex = String::new();
    while hex.len() < 6 && chars.peek().is_some_and(char::is_ascii_hexdigit) {
        hex.extend(chars.next());
    }
    if hex.is_empty() {
        return chars.next();
    }
    if chars.peek().is_some_and(char::is_ascii_whitespace) {
        chars.next();
    }
    u32::from_str_radix(&hex, 16)
        .ok()
        .and_then(char::from_u32)
        .filter(|&c| c != '\0')
        .or(Some('\u{fffd}'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AssetUrls;
    use crate::document::Document;
    use crate::fixture::Fixture;
    use maud::{Markup, html};

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn css_classes_come_from_selectors_only() {
        let css = "/* .not-me */ .card, a.link:hover > .x-y { color: red; }\n\
                   @media (min-width: 1.5rem) { .wide { width: 2.5rem; } }\n\
                   .hover\\:bg-red:hover { background: url(a.png); }\n\
                   .w-1\\/2 { width: 50%; } .5x {}";
        assert_eq!(
            css_classes(css),
            set(&["card", "hover:bg-red", "link", "w-1/2", "wide", "x-y"])
        );
    }

    #[test]
    fn css_classes_decode_hex_escapes() {
        let css = ".\\32 xl\\:block { display: block; }\n\
                   .\\31 0 { } .a\\2c b {} .md\\:w-1\\/2 {}";
        assert_eq!(
            css_classes(css),
            set(&["10", "2xl:block", "a,b", "md:w-1/2"])
        );
    }

    #[test]
    fn css_classes_read_escaped_rule_delimiters() {
        // Tailwind's output for `content-[';']`, `content-['{']` and `content-['}']`.
        let css = r".content-\[\'\;\'\]{--tw-content:';';content:var(--tw-content)}
                   .content-\[\'\{\'\]{--tw-content:'{';content:var(--tw-content)}
                   .content-\[\'\}\'\]{--tw-content:'}';content:var(--tw-content)}
                   .after {}";
        assert_eq!(
            css_classes(css),
            set(&["after", "content-[';']", "content-['{']", "content-['}']"])
        );
    }

    #[test]
    fn css_classes_skip_quoted_strings() {
        let css = r#".a::before { content: "}" } .b { content: '/* not a comment' }
                     .c { content: "\"{" } a[href$=".pdf"] {} [title='.x{'] .d {}
                     .e { content: "line
                     } .f {} @import "x{"; .g {}"#;
        assert_eq!(css_classes(css), set(&["a", "b", "c", "d", "e", "f", "g"]));
    }

    #[test]
    fn css_classes_skip_urls_comments_and_escaped_dots() {
        let css = r#".h { background: url(data:x{y) } .i { background: URL(a\){) }
                     .j { background: url( "a{b" ) } .k/**/.l {} #id\.m {} .n {}"#;
        assert_eq!(css_classes(css), set(&["h", "i", "j", "k", "l", "n"]));
    }

    #[test]
    fn css_classes_keep_non_ascii_characters() {
        let css = ".content-\\[\\'→\\'\\]{} .👍{} .a·b{} .e\u{301}x{}";
        assert_eq!(
            css_classes(css),
            set(&["a·b", "content-['→']", "e\u{301}x", "👍"])
        );
    }

    #[test]
    fn css_classes_read_each_line_end() {
        let css = ".a{content:\"x\\\r\n}\"} .b{content:\"y\r} .c{content:\"z\u{c}} \
                   .d{} .\\32\r\nxl{}";
        assert_eq!(css_classes(css), set(&["2xl", "a", "b", "c", "d"]));
    }

    #[test]
    fn css_classes_skip_invalid_and_url_like_names() {
        // `myurl(` is not `url(`, so it does not skip to a `)`. Nor is a
        // `(` with no name before it.
        let css = "(.-1x{} .-a{} .x{a:myurl(} .y{}";
        assert_eq!(css_classes(css), set(&["-a", "x", "y"]));
    }

    #[test]
    fn css_classes_stop_at_an_unclosed_comment() {
        assert_eq!(css_classes(".a {} /* .b {} "), set(&["a"]));
    }

    #[test]
    fn scan_reads_classes_files_handlers_and_htmx() {
        let html = r##"<!DOCTYPE html><html><head>
            <link rel="stylesheet" href="/static/css/app.css?h=1">
            <script src="/static/js/app.js" defer></script>
            <script>alert(1)</script>
            <style>p{}</style></head>
            <body><!-- <b class="ghost"> -->
            <p class="a  b" style="color:red" onclick="go()" hx-on:click="x">t</p>
            <button hx-post="/todos/1/toggle?x=1" hx-target="#t">go</button>
            <a href="/todos">list</a><img src="/static/img/a.png" alt="">
            <input hx-get="https://example.com/x" value="a &amp; b"></body></html>"##;
        let found = scan(html);
        assert_eq!(found.classes, set(&["a", "b"]));
        assert_eq!(found.inline_styles, 2);
        assert_eq!(found.inline_scripts, 1);
        assert_eq!(found.handlers, set(&["onclick"]));
        assert_eq!(found.stylesheets, ["/static/css/app.css"]);
        assert_eq!(
            found.files,
            set(&[
                "/static/css/app.css",
                "/static/img/a.png",
                "/static/js/app.js"
            ])
        );
        assert_eq!(found.hx, [(Method::Post, "/todos/1/toggle?x=1".to_owned())]);
    }

    #[test]
    fn scan_does_not_count_json_as_an_inline_script() {
        for tag in [
            r#"type="application/ld+json""#,
            r#"type="application/json""#,
            r#"type="text/json""#,
            r#"type=" Application/LD+JSON ""#,
            r#"type="application/ld+json; charset=utf-8""#,
            r#"id="data" type="application/ld+json""#,
        ] {
            let found = scan(&format!(r#"<script {tag}>{{"name":"<b>x"}}</script>"#));
            assert_eq!(found, Scan::default(), "{tag}");
        }
    }

    #[test]
    fn scan_counts_each_script_the_policy_refuses() {
        for tag in [
            "",
            r#"type="""#,
            r#"type="module""#,
            r#"type="text/javascript""#,
            r#"type="application/javascript""#,
            r#"type="importmap""#,
            r#"type="speculationrules""#,
            r#"data-type="application/ld+json""#,
        ] {
            let found = scan(&format!("<script {tag}>{{}}</script>"));
            assert_eq!(found.inline_scripts, 1, "{tag}");
        }
    }

    fn structured_data(_: &dyn AssetUrls) -> Markup {
        html! {
            script type="application/ld+json" {
                (maud::PreEscaped(r#"{"@context":"https://schema.org","@type":"Article"}"#))
            }
        }
    }

    #[test]
    fn a_page_with_json_ld_passes() {
        let catalogue = Catalogue::new().shell(shell).fixture(Fixture::fragment(
            "article",
            "Article",
            structured_data,
        ));
        assert_eq!(catalogue_with(&catalogue, &fetch), Ok(()));
    }

    #[test]
    fn attribute_values_are_unescaped() {
        let found = scan(r#"<p class="a&amp;b" data-x='q "r"'>"#);
        assert_eq!(found.classes, set(&["a&b"]));
    }

    const APP_CSS: &str = ".card { padding: 1rem; } .row {}";

    fn fetch(path: &str) -> Option<Vec<u8>> {
        match path {
            "/static/css/app.css" => Some(APP_CSS.as_bytes().to_vec()),
            "/static/js/app.js" => Some(b"".to_vec()),
            _ => None,
        }
    }

    fn shell(title: &str, body: Markup) -> Document {
        Document::new(title, body).stylesheet("/static/css/app.css")
    }

    fn good(_: &dyn AssetUrls) -> Markup {
        html! { div class="card" { button hx-get="/rows" hx-target="#rows" { "Load" } ul id="rows" {} } }
    }

    fn rows(_: &MockRequest<'_>) -> Markup {
        html! { li class="row" { "one" } }
    }

    fn good_catalogue() -> Catalogue {
        Catalogue::new()
            .shell(shell)
            .fixture(Fixture::fragment("card", "Card", good))
            .mock(Method::Get, "/rows", rows)
    }

    #[test]
    fn a_clean_catalogue_passes() {
        assert_eq!(catalogue_with(&good_catalogue(), &fetch), Ok(()));
    }

    fn bad(_: &dyn AssetUrls) -> Markup {
        html! {
            div class="card ghost" style="color: red" onclick="go()" {
                img src="/static/img/none.png" alt="";
                button hx-post="/save" { "Save" }
                button hx-get="/more" { "More" }
            }
        }
    }

    fn more(_: &MockRequest<'_>) -> Markup {
        html! { p class="lost" { "more" } script { "x()" } }
    }

    #[test]
    fn each_problem_is_found_once_and_named() {
        let catalogue = Catalogue::new()
            .shell(shell)
            .fixture(Fixture::fragment("bad", "Bad", bad))
            .mock(Method::Get, "/more", more);
        let problems = catalogue_with(&catalogue, &fetch).expect_err("problems");
        let fixture = Source::Fixture("bad".to_owned());
        let mock = Source::Mock(Method::Get, "/more".to_owned());
        assert_eq!(
            problems,
            [
                Problem::InlineStyle(fixture.clone()),
                Problem::InlineScript(mock.clone()),
                Problem::InlineHandler(fixture.clone(), "onclick".to_owned()),
                Problem::UnstyledClass(fixture.clone(), "ghost".to_owned()),
                Problem::UnstyledClass(mock, "lost".to_owned()),
                Problem::MissingFile(fixture.clone(), "/static/img/none.png".to_owned()),
                Problem::Unanswered(fixture, Method::Post, "/save".to_owned()),
            ]
        );
        let text = report(&problems);
        assert!(text.starts_with("7 catalogue problem(s):"), "{text}");
        assert!(
            text.contains("fixture `bad`: class `ghost` has no rule"),
            "{text}"
        );
        assert!(text.contains("mock Get /more: inline script"), "{text}");
    }

    fn tailwind_shell(title: &str, body: Markup) -> Document {
        shell(title, body).stylesheet("/static/css/autumn.css")
    }

    fn utility(_: &dyn AssetUrls) -> Markup {
        html! { p class="text-sm" { "x" } }
    }

    #[test]
    fn an_unbuilt_generated_stylesheet_skips_the_class_rule() {
        let catalogue = Catalogue::new()
            .shell(tailwind_shell)
            .fixture(Fixture::fragment("u", "U", utility));
        assert_eq!(catalogue_with(&catalogue, &fetch), Ok(()));
        // Once built, its classes count.
        let built = |path: &str| {
            if path == "/static/css/autumn.css" {
                Some(b".text-sm{font-size:.875rem}".to_vec())
            } else {
                fetch(path)
            }
        };
        assert_eq!(catalogue_with(&catalogue, &built), Ok(()));
        let empty = |path: &str| {
            if path == "/static/css/autumn.css" {
                Some(Vec::new())
            } else {
                fetch(path)
            }
        };
        assert_eq!(
            catalogue_with(&catalogue, &empty),
            Err(vec![Problem::UnstyledClass(
                Source::Fixture("u".to_owned()),
                "text-sm".to_owned()
            )])
        );
    }

    fn arbitrary_content(_: &dyn AssetUrls) -> Markup {
        html! { p class="content-[';'] content-['{']" { "x" } }
    }

    #[test]
    fn an_arbitrary_content_utility_is_a_styled_class() {
        let catalogue = Catalogue::new()
            .shell(tailwind_shell)
            .fixture(Fixture::fragment("c", "C", arbitrary_content));
        let built = |path: &str| {
            if path == "/static/css/autumn.css" {
                Some(
                    br".content-\[\'\;\'\]{--tw-content:';';content:var(--tw-content)}.content-\[\'\{\'\]{--tw-content:'{';content:var(--tw-content)}"
                        .to_vec(),
                )
            } else {
                fetch(path)
            }
        };
        assert_eq!(catalogue_with(&catalogue, &built), Ok(()));
    }

    fn bare_page(_: &dyn AssetUrls) -> Markup {
        Document::new("Bare", good(&Unhashed)).render(&Unhashed)
    }

    fn styled_page(_: &dyn AssetUrls) -> Markup {
        Document::new("Styled", good(&Unhashed))
            .stylesheet("/static/css/app.css")
            .render(&Unhashed)
    }

    #[test]
    fn a_shared_mock_is_checked_in_each_page_that_loads_it() {
        // The styled page comes first; the bare page has no stylesheet, so
        // its `card` and the mock's `row` have no rule there.
        let catalogue = Catalogue::new()
            .fixture(Fixture::page("styled", "Styled", styled_page))
            .fixture(Fixture::page("bare", "Bare", bare_page))
            .mock(Method::Get, "/rows", rows);
        let problems = catalogue_with(&catalogue, &fetch).expect_err("bare page");
        assert!(
            problems.contains(&Problem::UnstyledClass(
                Source::Mock(Method::Get, "/rows".to_owned()),
                "row".to_owned()
            )),
            "{problems:?}"
        );
    }

    fn by_state(_: &dyn AssetUrls) -> Markup {
        html! { button class="card" hx-get="/rows?state=empty" { "Load" } }
    }

    fn rows_by_state(request: &MockRequest<'_>) -> Markup {
        if request.param("state").as_deref() == Some("empty") {
            html! { p class="nothing" { "No rows" } }
        } else {
            rows(request)
        }
    }

    #[test]
    fn a_mock_gets_the_query_of_the_url() {
        let catalogue = Catalogue::new()
            .shell(shell)
            .fixture(Fixture::fragment("q", "Q", by_state))
            .mock(Method::Get, "/rows", rows_by_state);
        assert_eq!(
            catalogue_with(&catalogue, &fetch),
            Err(vec![Problem::UnstyledClass(
                Source::Mock(Method::Get, "/rows?state=empty".to_owned()),
                "nothing".to_owned()
            )])
        );
    }

    #[test]
    fn a_malformed_catalogue_is_a_problem() {
        let catalogue = good_catalogue().fixture(Fixture::fragment("card", "Again", good));
        let problems = catalogue_with(&catalogue, &fetch).expect_err("duplicate id");
        assert!(matches!(&problems[0], Problem::Catalogue(m) if m.contains("`card`")));
    }
}
