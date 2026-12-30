//! JSON for what crosses the network: a screen, an action, an outcome.
//!
//! Every decoder bounds its input before and after parsing. A client trusts
//! the server it talks to, and a server trusts no client, but a bound costs
//! little and turns a bad peer into an error instead of a stalled process.
//!
//! A screen's JSON is the [`View`] alone. Where its buttons post travels
//! beside it, in the [`ACTION_PATH_HEADER`] response header, so one app can
//! serve screens whose actions go to different routes.

use std::fmt;

use crate::action::ActionRef;
use crate::outcome::ActionOutcome;
use crate::view::{View, ViewError};

/// The response header that names where a screen's actions post.
///
/// A server that answers a screen request with a [`View`] as JSON may name
/// the path its buttons post to in this header, as a path on the same
/// origin: `autumn-view-action: /generated/action`. A client posts every
/// action of that screen there, and nowhere else. A screen without the
/// header posts to [`DEFAULT_ACTION_PATH`](crate::DEFAULT_ACTION_PATH).
///
/// The path is per screen: a client that opens another screen reads that
/// screen's header, or falls back to the default when it has none. The
/// screen's JSON is unchanged, so a client that predates the header still
/// decodes it. A client treats the value as untrusted input: it accepts only
/// a short path on the same origin that its HTTP stack sends unchanged (one
/// leading `/`, visible ASCII, no `\`, no fragment) and refuses the screen
/// otherwise, rather than post to a route the server did not mean.
pub const ACTION_PATH_HEADER: &str = "autumn-view-action";

/// The bounds a decoder applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most bytes of JSON.
    pub max_bytes: usize,
    /// The deepest nesting of JSON arrays and objects.
    pub max_depth: usize,
    /// The most nodes in a decoded tree, across every region of an outcome.
    pub max_nodes: usize,
}

impl Default for Limits {
    /// 1 MiB, depth 64, 10 000 nodes. A screen is far below each.
    fn default() -> Self {
        Self {
            max_bytes: 1 << 20,
            max_depth: 64,
            max_nodes: 10_000,
        }
    }
}

impl Limits {
    /// Bounds for an action a client posts: 1 MiB, depth 8.
    ///
    /// The bytes leave room for the largest [`ActionRef`]: `MAX_FIELDS`
    /// fields with `MAX_VALUES_LEN` bytes of values, percent-encoded as a
    /// form.
    #[must_use]
    pub const fn action() -> Self {
        Self {
            max_bytes: 1 << 20,
            max_depth: 8,
            max_nodes: 0,
        }
    }
}

/// Why a decode failed.
#[derive(Debug)]
pub enum WireError {
    /// The input is longer than [`Limits::max_bytes`].
    TooLarge(usize),
    /// The input nests deeper than [`Limits::max_depth`].
    TooDeep,
    /// The tree has more than [`Limits::max_nodes`] nodes.
    TooManyNodes(usize),
    /// The JSON is malformed or has the wrong shape.
    Json(serde_json::Error),
    /// The tree decoded but breaks a rule.
    Invalid(ViewError),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge(n) => write!(f, "{n} bytes is over the limit"),
            Self::TooDeep => f.write_str("the JSON nests too deep"),
            Self::TooManyNodes(n) => write!(f, "{n} nodes is over the limit"),
            Self::Json(err) => write!(f, "bad JSON: {err}"),
            Self::Invalid(err) => write!(f, "invalid view: {err}"),
        }
    }
}

impl std::error::Error for WireError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(err) => Some(err),
            Self::Invalid(err) => Some(err),
            _ => None,
        }
    }
}

/// Encode a value as JSON.
///
/// # Errors
///
/// Only if serde fails, which it does not for these types.
pub fn encode<T: serde::Serialize>(value: &T) -> Result<String, WireError> {
    serde_json::to_string(value).map_err(WireError::Json)
}

/// Decode a screen.
///
/// # Errors
///
/// [`WireError`] on a bound, a bad shape or a broken rule.
pub fn decode_view(json: &str, limits: &Limits) -> Result<View, WireError> {
    let view: View = parse(json, limits)?;
    count_nodes([&view], limits)?;
    view.check().map_err(WireError::Invalid)?;
    Ok(view)
}

/// Decode an outcome. Each replaced tree is checked on its own; the client
/// checks the screen again once it applies them.
///
/// # Errors
///
/// [`WireError`] on a bound, a bad shape or a broken rule.
pub fn decode_outcome(json: &str, limits: &Limits) -> Result<ActionOutcome, WireError> {
    let outcome: ActionOutcome = parse(json, limits)?;
    count_nodes(outcome.replaced.iter().map(|r| &r.view), limits)?;
    outcome.check().map_err(WireError::Invalid)?;
    Ok(outcome)
}

/// Decode an action a client posted. Use [`Limits::action`].
///
/// # Errors
///
/// [`WireError`] on a bound or a bad shape. The name and fields are checked
/// by [`ActionRef`]'s own rules as they decode.
pub fn decode_action(json: &str, limits: &Limits) -> Result<ActionRef, WireError> {
    parse(json, limits)
}

fn parse<T: serde::de::DeserializeOwned>(json: &str, limits: &Limits) -> Result<T, WireError> {
    if json.len() > limits.max_bytes {
        return Err(WireError::TooLarge(json.len()));
    }
    if depth(json) > limits.max_depth {
        return Err(WireError::TooDeep);
    }
    serde_json::from_str(json).map_err(WireError::Json)
}

fn count_nodes<'a>(
    roots: impl IntoIterator<Item = &'a View>,
    limits: &Limits,
) -> Result<(), WireError> {
    let mut nodes = 0usize;
    for root in roots {
        root.walk(&mut |_| nodes = nodes.saturating_add(1));
    }
    if nodes > limits.max_nodes {
        return Err(WireError::TooManyNodes(nodes));
    }
    Ok(())
}

/// The deepest nesting of `[` and `{` outside strings. It runs before the
/// parser, so input built to overflow a recursive parser is refused first.
fn depth(json: &str) -> usize {
    let (mut depth, mut max, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for b in json.bytes() {
        if in_string {
            match (escaped, b) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                max = max.max(depth);
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    max
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Key;
    use crate::token::{Level, Space, Variant};
    use crate::view::{
        button, card, empty, form, heading, input, item, link, list, muted, region, row, stack,
        submit, text,
    };

    fn k(s: &str) -> Key {
        Key::new(s).expect("test key")
    }

    fn sample() -> View {
        let delete = ActionRef::new("task.delete")
            .and_then(|a| a.with("id", "1"))
            .expect("valid action");
        stack(
            Space::Lg,
            [
                heading(Level::H1, "Tasks"),
                region(k("summary"), muted("1 open")),
                card()
                    .title("Today")
                    .note("1 total")
                    .child(region(
                        k("tasks"),
                        list(
                            k("tasks"),
                            [item(
                                k("1"),
                                row(
                                    Space::Sm,
                                    [
                                        text("Write"),
                                        button("Delete", delete)
                                            .variant(Variant::Destructive)
                                            .into(),
                                    ],
                                ),
                            )],
                        ),
                    ))
                    .footer(link("All", "/all"))
                    .into(),
                crate::stat("Failed", "2"),
                crate::details(k("why"), "Why", crate::warning("No relay")),
                crate::refresh(2, ActionRef::new("count").expect("valid action")),
                button("Retry", ActionRef::new("retry").expect("valid action"))
                    .about("sweep")
                    .into(),
                crate::table(
                    k("jobs"),
                    ["Job"],
                    [crate::table_row(k("1"), [text("sweep")])],
                    "No jobs.",
                ),
                form(
                    k("new-task"),
                    ActionRef::new("task.add").expect("valid action"),
                    row(
                        Space::Sm,
                        [
                            input(k("title"), "New task").error("Too short").into(),
                            submit("Add").into(),
                        ],
                    ),
                ),
                empty("Done", "Nothing left."),
            ],
        )
    }

    #[test]
    fn a_view_round_trips() -> Result<(), WireError> {
        let view = sample();
        let json = encode(&view)?;
        assert!(json.contains(r#""kind":"region""#), "{json}");
        assert_eq!(decode_view(&json, &Limits::default())?, view);
        Ok(())
    }

    #[test]
    fn an_outcome_and_an_action_round_trip() -> Result<(), WireError> {
        let outcome = ActionOutcome::new()
            .replace(k("summary"), muted("0 open"))
            .effect(crate::outcome::Effect::Navigate { path: "/".into() });
        let json = encode(&outcome)?;
        assert_eq!(decode_outcome(&json, &Limits::default())?, outcome);

        let action = ActionRef::new("task.toggle")
            .and_then(|a| a.with("id", "2"))
            .expect("valid");
        let json = encode(&action)?;
        assert_eq!(json, r#"{"name":"task.toggle","fields":[["id","2"]]}"#);
        assert_eq!(decode_action(&json, &Limits::action())?, action);
        Ok(())
    }

    #[test]
    fn keys_and_names_are_checked_as_they_decode() {
        let bad_key = r#"{"kind":"region","key":"Bad Key","child":{"kind":"text","text":"x","tone":"default"}}"#;
        assert!(matches!(
            decode_view(bad_key, &Limits::default()),
            Err(WireError::Json(_))
        ));
        let bad_name = r#"{"name":"DROP TABLE","fields":[]}"#;
        assert!(matches!(
            decode_action(bad_name, &Limits::action()),
            Err(WireError::Json(_))
        ));
    }

    #[test]
    fn a_repeated_field_or_unknown_key_is_refused_as_a_form_would_be() {
        let repeated = r#"{"name":"task.delete","fields":[["id","1"],["id","2"]]}"#;
        assert!(matches!(
            decode_action(repeated, &Limits::action()),
            Err(WireError::Json(_))
        ));
        let extra = r#"{"name":"a","fields":[],"extra":[[[[1]]]]}"#;
        assert!(matches!(
            decode_action(extra, &Limits::action()),
            Err(WireError::Json(_))
        ));
        let fine = r#"{"name":"task.delete","fields":[["id","1"]]}"#;
        assert!(decode_action(fine, &Limits::action()).is_ok());
    }

    #[test]
    fn a_decoded_outcome_with_a_foreign_navigate_is_refused() {
        let json = r#"{"replaced":[],"effects":[{"kind":"navigate","path":"https://evil.test/"}]}"#;
        assert!(matches!(
            decode_outcome(json, &Limits::default()),
            Err(WireError::Invalid(ViewError::BadNavigate(_)))
        ));
    }

    #[test]
    fn bounds_apply_before_and_after_parsing() {
        let limits = Limits {
            max_bytes: 10,
            ..Limits::default()
        };
        assert!(matches!(
            decode_view(&"x".repeat(11), &limits),
            Err(WireError::TooLarge(11))
        ));

        let deep = format!("{}{}", "[".repeat(100), "]".repeat(100));
        assert!(matches!(
            decode_view(&deep, &Limits::default()),
            Err(WireError::TooDeep)
        ));

        let json = encode(&sample()).expect("encodes");
        let tight = Limits {
            max_nodes: 3,
            ..Limits::default()
        };
        assert!(matches!(
            decode_view(&json, &tight),
            Err(WireError::TooManyNodes(_))
        ));
    }

    #[test]
    fn a_decoded_tree_is_checked() {
        let twice = stack(
            Space::Md,
            [region(k("a"), text("1")), region(k("a"), text("2"))],
        );
        let json = encode(&twice).expect("encodes");
        assert!(matches!(
            decode_view(&json, &Limits::default()),
            Err(WireError::Invalid(ViewError::DuplicateRegion(_)))
        ));
    }

    #[test]
    fn depth_ignores_brackets_inside_strings() {
        assert_eq!(depth(r#"{"a":"[[[{{{\"]]]"}"#), 1);
        assert_eq!(depth("[[1],[2,[3]]]"), 3);
    }

    #[test]
    fn the_action_path_header_is_a_lowercase_header_name() {
        assert!(!ACTION_PATH_HEADER.is_empty());
        assert!(
            ACTION_PATH_HEADER
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b == b'-'),
            "{ACTION_PATH_HEADER}"
        );
        assert!(!ACTION_PATH_HEADER.starts_with("x-"));
    }

    #[test]
    fn the_default_action_path_is_a_local_path() {
        assert_eq!(crate::DEFAULT_ACTION_PATH, "/_view/action");
        assert!(crate::DEFAULT_ACTION_PATH.starts_with('/'));
        assert!(!crate::DEFAULT_ACTION_PATH.starts_with("//"));
    }

    #[test]
    fn a_pending_load_and_a_focus_round_trip_and_a_finished_outcome_omits_pending() {
        let resume = ActionRef::new("report.build").expect("valid");
        let loading = ActionOutcome::new()
            .replace(k("report"), text("Building…"))
            .load(resume);
        let json = encode(&loading).expect("encodes");
        assert!(
            json.ends_with(
                r#""pending":{"kind":"load","resume":{"name":"report.build","fields":[]}}}"#
            ),
            "{json}"
        );
        assert_eq!(
            decode_outcome(&json, &Limits::default()).expect("decodes"),
            loading
        );

        let json = encode(&ActionOutcome::new()).expect("encodes");
        assert_eq!(json, r#"{"replaced":[],"effects":[]}"#);

        // A focus on an input the outcome does not show is refused.
        let json = r#"{"replaced":[],"effects":[{"kind":"focus","form":"a","input":"b"}]}"#;
        assert!(matches!(
            decode_outcome(json, &Limits::default()),
            Err(WireError::Invalid(ViewError::BadFocus { .. }))
        ));
    }

    #[test]
    fn the_largest_action_fits_the_action_limits() {
        // Three bytes per byte is the most percent-encoding writes.
        let names = "f.=&".len() + crate::key::MAX_KEY_LEN;
        let form = crate::action::MAX_FIELDS * names
            + 3 * crate::action::MAX_VALUES_LEN
            + "_action=".len()
            + crate::key::MAX_KEY_LEN;
        assert!(form <= Limits::action().max_bytes, "{form}");
    }
}
