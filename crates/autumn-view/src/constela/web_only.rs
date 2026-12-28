//! Markup that has no view: a lowering refuses it.
//!
//! An element the lowering table does not map (a `section`, a table, a form
//! control, an element with an `aria-label`) has a meaning only as HTML. A
//! page a model writes must draw on every renderer, so [`refuse`] turns such
//! an element into a fault.
//!
//! The fault names what a generator should repair first. A scan of the
//! subtree looks for something that no change of tag would make right:
//!
//! - an event binding, which only a button or an app host carries;
//! - a `data-view` host marker, which lowers only in reach of the walk;
//! - an id, an id reference, or a URL fragment (in an element's URL
//!   attribute or a markdown link, percent-encoded or not) in the `view-`
//!   namespace that autumn-view's HTML renderer writes its region and list
//!   ids in;
//! - markup that would submit a request: an `action` or `formaction`, a form
//!   whose method is not `get` or `dialog`, or a field named like the action
//!   route's (`_action`, `f.*`). A page's requests go through its offered
//!   buttons;
//! - a node kind the lowering does not know.
//!
//! Without one of those, the fault is `view.web_only`, at the element.
//!
//! The scan keeps an explicit stack, so a tree as deep as an app's raised
//! `RenderLimits::max_depth` cannot overflow it.

use autumn_constela::policy::{is_id_ref_attr, is_url_attr};
use autumn_constela::tree::Node;

use super::error::{LowerError, TreePath, codes, excerpt};
use super::host::MARKER;

/// The id namespace autumn-view's HTML renderer writes.
const VIEW_ID_PREFIX: &str = "view-";

/// The form field autumn-view's action route reads an action's name from:
/// `crate::html::ACTION_FIELD`, which builds only with the `html` feature,
/// and the lowering must not need it. A test with both features on holds the
/// two equal.
const ACTION_FIELD: &str = "_action";

/// The prefix of the form fields autumn-view's action route reads an
/// action's fields from: `crate::html::FIELD_PREFIX`. A test with both
/// features on holds the two equal.
const FIELD_PREFIX: &str = "f.";

/// The fault of `node`, at `path`, which no view can hold.
pub fn refuse(node: &Node, path: &TreePath) -> LowerError {
    scan(node, path).err().unwrap_or_else(|| {
        LowerError::one(path.as_str(), codes::WEB_ONLY, message(&describe(node)))
    })
}

/// The fault `node` has by itself beyond having no view, if any: what
/// [`refuse`] scans for, without its children.
pub fn own_fault(node: &Node, path: &TreePath) -> Option<LowerError> {
    fault(node).map(|(code, message)| LowerError::one(path.as_str(), code, message))
}

/// Why `what` cannot lower, and what a document may use instead.
pub fn message(what: &str) -> String {
    let hint = match what {
        "<table>" => "; mark a table with data-view=\"table\"",
        "<details>" => "; mark it with data-view=\"details\"",
        "<ul>" | "<ol>" => "; mark a list with data-view=\"list\"",
        _ => "",
    };
    format!(
        "{what} has no view, and this page must draw on every renderer; use headings h1 to \
         h3, text-only paragraphs, same-app links, offered buttons, plain divs and data-view \
         hosts{hint}"
    )
}

/// The tags an element with no `data-view` marker can lower under.
pub const TAGS: [&str; 7] = ["h1", "h2", "h3", "p", "a", "button", "div"];

/// The tags a table host or a details host reads inside it. Anywhere else
/// they have no view.
pub const PART_TAGS: [&str; 6] = ["thead", "tbody", "tr", "th", "td", "summary"];

/// A short name for a node, for a message.
pub fn describe(node: &Node) -> String {
    match node {
        Node::Element(element) => format!("<{}>", element.tag()),
        Node::Text(_) => "text".to_owned(),
        Node::Island(_) => "an island".to_owned(),
        Node::Markup(_) => "markdown".to_owned(),
        _ => "a node".to_owned(),
    }
}

/// Refuse a subtree that holds anything but markup. Each node is visited
/// once, parents before children.
fn scan(root: &Node, root_path: &TreePath) -> Result<(), LowerError> {
    // Each frame is a run of siblings and the index of the next one to visit.
    let mut frames: Vec<(&[Node], usize)> = vec![(std::slice::from_ref(root), 0)];
    while let Some(frame) = frames.last_mut() {
        let (siblings, next) = *frame;
        let Some(node) = siblings.get(next) else {
            frames.pop();
            continue;
        };
        frame.1 = next.saturating_add(1);
        if let Some((code, message)) = fault(node) {
            return Err(LowerError::one(path(root_path, &frames), code, message));
        }
        match node {
            Node::Element(element) => frames.push((element.children(), 0)),
            Node::Island(island) => frames.push((island.children(), 0)),
            _ => {}
        }
    }
    Ok(())
}

/// What is wrong with `node` beyond having no view, if anything.
fn fault(node: &Node) -> Option<(&'static str, String)> {
    match node {
        Node::Element(element) => {
            if let Some(binding) = element.events().first() {
                return Some((
                    codes::BINDING_UNLOWERED,
                    format!(
                        "<{}> binds {:?} to the action {:?} inside markup \
                         that has no view; bind a click on a button \
                         whose only children are text and whose only attributes are class, \
                         type, disabled and data-view-*",
                        element.tag(),
                        binding.event(),
                        excerpt(binding.action())
                    ),
                ));
            }
            if let Some(name) = element.attribute(MARKER) {
                return Some((
                    codes::INSIDE_RAW,
                    format!(
                        "data-view={:?} on <{}> sits inside markup that has no view, \
                         so it would not lower; keep every element between a host and \
                         the nearest enclosing host to plain divs and other hosts",
                        excerpt(name),
                        element.tag()
                    ),
                ));
            }
            element.attributes().find_map(|attribute| {
                let (name, value) = (attribute.name(), attribute.value());
                if let Some(why) = submits(element.tag(), name, value) {
                    return Some((
                        codes::FORM_SUBMIT,
                        format!("{name}={:?} on <{}>: {why}", excerpt(value), element.tag()),
                    ));
                }
                let taken = if is_id_ref_attr(name) {
                    value
                        .split_ascii_whitespace()
                        .any(|id| id.starts_with(VIEW_ID_PREFIX))
                } else {
                    is_url_attr(name) && targets_view_id(value)
                };
                taken.then(|| namespace_fault(name, value, element.tag()))
            })
        }
        Node::Markup(html) => markup_hrefs(html.as_str())
            .find(|href| targets_view_id(href))
            .map(|href| namespace_fault("href", href, "a")),
        Node::Text(_) | Node::Island(_) => None,
        _ => Some((
            codes::UNSUPPORTED_NODE,
            "a node kind this version of the lowering does not know".to_owned(),
        )),
    }
}

/// The fault for an id, id reference or fragment in the `view-` namespace.
fn namespace_fault(name: &str, value: &str, tag: &str) -> (&'static str, String) {
    (
        codes::ID_NAMESPACE,
        format!(
            "{name}={:?} on <{tag}> names an id in the {VIEW_ID_PREFIX:?} namespace \
             autumn-view writes its own ids in; render with an id prefix outside it, \
             and link to no fragment in it",
            excerpt(value)
        ),
    )
}

/// Why the attribute `name="value"` on a `<tag>` would submit a request, if
/// it would.
///
/// Attribute names reach here lowercase, as Constela writes them. A `method`
/// matters only on a form; `get` and `dialog` send nothing the page could
/// not send with a link.
pub fn submits(tag: &str, name: &str, value: &str) -> Option<&'static str> {
    match name {
        "action" | "formaction" => Some(
            "markup may not submit a request; offer the action and bind a click on a button \
             instead",
        ),
        "method"
            if tag == "form"
                && !value.eq_ignore_ascii_case("get")
                && !value.eq_ignore_ascii_case("dialog") =>
        {
            Some(
                "a form may not submit a request; offer the action and bind a click on a \
                 button instead",
            )
        }
        "name" if value == ACTION_FIELD || value.starts_with(FIELD_PREFIX) => Some(
            "a field named like the action route's would let markup post an action the page \
             never offered; name it something else",
        ),
        _ => None,
    }
}

/// Whether `url` carries a fragment in the `view-` namespace, as written or
/// percent-decoded (a browser tries both when it looks for the target).
pub fn targets_view_id(url: &str) -> bool {
    let Some((_, fragment)) = url.split_once('#') else {
        return false;
    };
    fragment.starts_with(VIEW_ID_PREFIX)
        || decoded_prefix(fragment, VIEW_ID_PREFIX.len()) == VIEW_ID_PREFIX.as_bytes()
}

/// The first `len` bytes of `text` with `%XX` escapes decoded.
fn decoded_prefix(text: &str, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut rest = text;
    while out.len() < len {
        let mut chars = rest.chars();
        let Some(next) = chars.next() else {
            break;
        };
        let escaped = (next == '%')
            .then(|| rest.get(1..3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        if let Some(byte) = escaped {
            out.push(byte);
            rest = rest.get(3..).unwrap_or_default();
        } else {
            let mut buf = [0u8; 4];
            out.extend_from_slice(next.encode_utf8(&mut buf).as_bytes());
            rest = chars.as_str();
        }
    }
    out
}

/// The `href` values in sanitized markdown HTML. The sanitizer writes every
/// attribute double-quoted, and keeps `href` on links alone. Text that
/// happens to read `href="` is taken as an attribute too, which can only
/// refuse more.
fn markup_hrefs(html: &str) -> impl Iterator<Item = &str> {
    const OPEN: &str = "href=\"";
    html.match_indices(OPEN).filter_map(|(at, _)| {
        html.get(at.saturating_add(OPEN.len())..)
            .and_then(|rest| rest.split_once('"'))
            .map(|(value, _)| value)
    })
}

/// The path of the node the top frame just visited.
fn path(root: &TreePath, frames: &[(&[Node], usize)]) -> String {
    let mut path = root.clone();
    for (_, next) in frames.iter().skip(1) {
        path = path.child(next.saturating_sub(1));
    }
    path.as_str().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "html")]
    #[test]
    fn the_action_route_field_names_are_autumn_views() {
        assert_eq!(ACTION_FIELD, crate::html::ACTION_FIELD);
        assert_eq!(FIELD_PREFIX, crate::html::FIELD_PREFIX);
    }

    #[test]
    fn fragments_are_read_as_written_and_decoded() {
        for url in [
            "#view-a",
            "/p#view-a",
            "?q=1#view-a",
            "#%76iew-a",
            "#%76%69%65%77%2Da",
            "/p#view-",
        ] {
            assert!(targets_view_id(url), "{url}");
        }
        for url in [
            "/view-a",
            "#viewa",
            "#VIEW-a",
            "#%7",
            "#%zz",
            "#",
            "",
            "#c-view-a",
            "#vie\u{e9}-a",
        ] {
            assert!(!targets_view_id(url), "{url}");
        }
    }

    #[test]
    fn markup_hrefs_are_every_double_quoted_href() {
        let html = r##"<p><a href="/a" rel="x">a</a> <a href="#view-b">b</a> href="</p>"##;
        assert_eq!(markup_hrefs(html).collect::<Vec<_>>(), ["/a", "#view-b"]);
    }

    #[test]
    fn submits_names_the_request_attributes() {
        assert!(submits("form", "action", "/x").is_some());
        assert!(submits("button", "formaction", "/x").is_some());
        assert!(submits("form", "method", "post").is_some());
        assert!(submits("form", "method", "PoSt").is_some());
        assert!(submits("form", "method", "get").is_none());
        assert!(submits("form", "method", "Dialog").is_none());
        assert!(submits("div", "method", "post").is_none());
        assert!(submits("input", "name", "_action").is_some());
        assert!(submits("input", "name", "f.id").is_some());
        assert!(submits("input", "name", "q").is_none());
        assert!(submits("input", "name", "_actions").is_none());
    }
}
