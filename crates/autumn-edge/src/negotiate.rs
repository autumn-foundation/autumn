//! The origin's Markdown negotiation, as the edge sees it.
//!
//! autumn-web's AEO layer (on by default) answers `Accept: text/markdown` on
//! an HTML page with a Markdown copy, and puts `Vary: Accept` on each page it
//! could convert. The capsule does not convert. So, for an HTML page:
//!
//! - a request whose `Accept` names `text/markdown` falls through, and the
//!   origin decides;
//! - every other answer gets the `Vary: Accept` the origin gives it, so a
//!   cache keeps the two forms apart.
//!
//! An app that turns `[aeo] markdown` off gets the same `Vary: Accept` from
//! the edge, and none from the origin. That costs cache hits, not
//! correctness.

/// `true` when an `Accept` value names `text/markdown`, in any ASCII case.
///
/// The origin converts only when a range names Markdown, so `false` here
/// means the origin sends HTML. `true` does not mean it sends Markdown; the
/// origin decides that.
#[must_use]
pub fn names_markdown(accept: &str) -> bool {
    let lower = accept.to_ascii_lowercase();
    lower.contains("text/markdown")
}

/// `true` when the origin's AEO layer could convert a response with this
/// status and these headers: a `200` with a UTF-8 `text/html` type, and no
/// encoding, range, attachment or HTTP signature.
#[must_use]
pub fn negotiable_page(status: u16, headers: &[(String, String)]) -> bool {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    status == 200
        && header("content-type").is_some_and(utf8_html)
        && header("content-encoding").is_none()
        && header("content-range").is_none()
        && header("signature").is_none()
        && header("signature-input").is_none()
        && !header("content-disposition").is_some_and(|v| {
            v.trim_start()
                .to_ascii_lowercase()
                .starts_with("attachment")
        })
}

/// `true` for `text/html` with no charset, or with a UTF-8 or US-ASCII one.
/// The labels and the quote-aware split are the ones the origin's Markdown
/// conversion uses (`aeo::negotiate`), so the edge declines the same pages.
fn utf8_html(content_type: &str) -> bool {
    let mut parts = split_unquoted(content_type, ';').into_iter();
    let html = parts
        .next()
        .is_some_and(|m| m.trim().eq_ignore_ascii_case("text/html"));
    html && parts.all(|param| {
        let Some((name, value)) = param.split_once('=') else {
            return true;
        };
        if !name.trim().eq_ignore_ascii_case("charset") {
            return true;
        }
        let value = value.trim().trim_matches('"');
        [
            "utf-8",
            "utf8",
            "unicode-1-1-utf-8",
            "us-ascii",
            "ascii",
            "iso646-us",
            "ansi_x3.4-1968",
        ]
        .iter()
        .any(|known| value.eq_ignore_ascii_case(known))
    })
}

/// Split `s` at each `sep` that is not inside a quoted string.
fn split_unquoted(s: &str, sep: char) -> Vec<&str> {
    let mut items = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            c if c == sep && !quoted => {
                items.extend(s.get(start..i));
                start = i.saturating_add(c.len_utf8());
            }
            _ => {}
        }
    }
    items.extend(s.get(start..));
    items
}

/// Apply the origin's negotiation to an edge answer.
///
/// `true` when the edge must decline it: a page or a `304`, and a request
/// that names Markdown. The origin checks a Markdown request's validators
/// against the Markdown copy, so an HTML `304` is not its answer. Otherwise
/// a page or a `304` gets `Vary: Accept`.
pub fn must_decline(
    status: u16,
    wants_markdown: bool,
    headers: &mut Vec<(String, String)>,
) -> bool {
    if status == 304 || negotiable_page(status, headers) {
        if wants_markdown {
            return true;
        }
        add_vary_accept(headers);
    }
    false
}

/// Add `Vary: Accept` unless a `Vary` value already names `Accept` or `*`.
pub fn add_vary_accept(headers: &mut Vec<(String, String)>) {
    let present = headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("vary")
            && value
                .split(',')
                .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("accept"))
    });
    if !present {
        headers.push(("vary".to_owned(), "Accept".to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn markdown_is_named_in_any_case() {
        assert!(names_markdown("text/markdown"));
        assert!(names_markdown("text/html;q=0.9, TEXT/Markdown"));
        assert!(!names_markdown("text/html, */*;q=0.8"));
        assert!(!names_markdown(""));
    }

    #[test]
    fn a_utf8_html_200_is_negotiable() {
        for ty in [
            "text/html",
            "text/html; charset=utf-8",
            "Text/HTML;charset=\"UTF-8\"",
            "text/html; charset=us-ascii",
            "text/html; charset=unicode-1-1-utf-8",
            "text/html; charset=ISO646-US",
            "text/html; charset=ansi_x3.4-1968",
            "text/html; profile=\"a;charset=latin1\"",
            "text/html; profile=\"a\\\";charset=latin1\"; charset=utf-8",
        ] {
            assert!(
                negotiable_page(200, &owned(&[("content-type", ty)])),
                "{ty}"
            );
        }
    }

    #[test]
    fn other_answers_are_not_negotiable() {
        let html = ("content-type", "text/html; charset=utf-8");
        assert!(!negotiable_page(404, &owned(&[html])));
        assert!(!negotiable_page(
            200,
            &owned(&[("content-type", "text/plain")])
        ));
        assert!(!negotiable_page(
            200,
            &owned(&[("content-type", "text/html; charset=latin1")])
        ));
        assert!(!negotiable_page(200, &[]));
        for extra in [
            ("content-encoding", "gzip"),
            ("content-range", "bytes 0-1/2"),
            ("signature", "sig1=:x:"),
            ("signature-input", "sig1=()"),
            ("content-disposition", "attachment; filename=a.html"),
        ] {
            assert!(!negotiable_page(200, &owned(&[html, extra])), "{extra:?}");
        }
        assert!(negotiable_page(
            200,
            &owned(&[html, ("content-disposition", "inline")])
        ));
    }

    #[test]
    fn a_page_declines_markdown_and_varies_otherwise() {
        let page = || owned(&[("content-type", "text/html")]);
        assert!(must_decline(200, true, &mut page()));
        let mut served = page();
        assert!(!must_decline(200, false, &mut served));
        assert!(served.contains(&("vary".to_owned(), "Accept".to_owned())));

        assert!(must_decline(304, true, &mut Vec::new()));
        let mut not_modified = Vec::new();
        assert!(!must_decline(304, false, &mut not_modified));
        assert_eq!(not_modified, owned(&[("vary", "Accept")]));

        let mut text = owned(&[("content-type", "text/plain")]);
        assert!(!must_decline(200, true, &mut text));
        assert_eq!(text.len(), 1);
    }

    #[test]
    fn vary_accept_is_added_once() {
        let mut headers = owned(&[("content-type", "text/html")]);
        add_vary_accept(&mut headers);
        add_vary_accept(&mut headers);
        assert_eq!(
            headers.iter().filter(|(n, _)| n == "vary").count(),
            1,
            "{headers:?}"
        );
        let mut star = owned(&[("Vary", "*")]);
        add_vary_accept(&mut star);
        assert_eq!(star.len(), 1);
        let mut other = owned(&[("vary", "Origin")]);
        add_vary_accept(&mut other);
        assert_eq!(other.len(), 2);
    }
}
