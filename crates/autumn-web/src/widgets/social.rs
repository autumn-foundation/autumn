//! The `#[commentable]` adapters of the social widgets. The widgets are in
//! autumn-ui.
//!
//! A trait gives each widget type its old constructor, so
//! `CommentView::from_thread` and `CommentThread::from_spec` read as before
//! with the prelude in scope.

use autumn_ui::widgets::{CommentThread, CommentView};

use crate::commentable::{Comment, CommentNode, CommentableSpec};

/// Builds [`CommentView`]s from a
/// [`comment_thread`](crate::commentable::comment_thread) result.
///
/// It is in the prelude, so `CommentView::from_thread(&page.nodes)` works.
pub trait CommentViewFromThread: Sized {
    /// Build renderable views from the nodes of a thread.
    ///
    /// `author_name` is used when the model declared
    /// `#[commentable(author_name = <column>)]`; otherwise the author falls
    /// back to `user #{id}`, because inventing a name would be worse than
    /// admitting there isn't one. Timestamps render as `YYYY-MM-DD HH:MM` UTC
    /// with a full RFC 3339 `datetime` attribute, so a client-side
    /// relative-time enhancement has something exact to read.
    #[must_use]
    fn from_thread(nodes: &[CommentNode]) -> Vec<Self>;
}

impl CommentViewFromThread for CommentView {
    fn from_thread(nodes: &[CommentNode]) -> Vec<Self> {
        nodes
            .iter()
            .map(|node| Self {
                id: node.comment.id,
                author: node
                    .comment
                    .author_name
                    .clone()
                    .unwrap_or_else(|| format!("user #{}", node.comment.author_id)),
                body: node.comment.body.clone(),
                datetime: comment_instant(&node.comment).map(|at| {
                    crate::time::compat::rfc3339_opts(at, crate::time::compat::Digits::Secs, true)
                }),
                timestamp: jiff::fmt::strtime::format("%Y-%m-%d %H:%M", node.comment.created_at)
                    .unwrap_or_default(),
                replies: Self::from_thread(&node.replies),
            })
            .collect()
    }
}

/// The comment's creation instant, or `None` at the very edge of the civil
/// range where no UTC instant exists.
fn comment_instant(comment: &Comment) -> Option<jiff::Timestamp> {
    jiff::tz::Offset::UTC.to_timestamp(comment.created_at).ok()
}

/// Builds a [`CommentThread`] from a model's `#[commentable]` declaration.
///
/// It is in the prelude, so `CommentThread::from_spec(..)` works.
pub trait CommentThreadFromSpec: Sized {
    /// A thread whose depth and body caps come straight from the model's
    /// `#[commentable]` declaration.
    ///
    /// Prefer this over `CommentThread::new` plus hand-copied numbers: it is
    /// the only spelling that cannot drift from the write path, which refuses
    /// a reply past `max_depth` and a body past `max_body` with a `422` the UI
    /// would otherwise have invited.
    #[must_use]
    fn from_spec(
        dom_id: impl Into<String>,
        action: impl Into<String>,
        spec: &CommentableSpec,
    ) -> Self;
}

impl CommentThreadFromSpec for CommentThread {
    fn from_spec(
        dom_id: impl Into<String>,
        action: impl Into<String>,
        spec: &CommentableSpec,
    ) -> Self {
        Self::new(dom_id, action)
            .max_depth(usize::try_from(spec.max_depth).unwrap_or(usize::MAX))
            .max_body_bytes(spec.max_body_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `from_thread` is the only bridge between the database rows and the
    /// widget, and it carries three documented behaviours: the `user #{id}`
    /// fallback, the RFC 3339 `datetime` attribute, and the recursive mapping.
    #[test]
    fn comment_view_from_thread_maps_names_timestamps_and_replies() {
        fn node(id: i64, author_name: Option<&str>, replies: Vec<CommentNode>) -> CommentNode {
            CommentNode {
                comment: Comment {
                    id,
                    parent_id: None,
                    author_id: 7,
                    body: "b".to_owned(),
                    created_at: "2026-06-21T17:10:33".parse().expect("timestamp"),
                    author_name: author_name.map(str::to_owned),
                },
                depth: 0,
                replies,
            }
        }

        let views = CommentView::from_thread(&[node(
            1,
            Some("ada"),
            vec![node(2, None, vec![node(3, Some("grace"), Vec::new())])],
        )]);

        assert_eq!(views[0].author, "ada");
        // With no `author_name` column or no author, show the id, not an invented name.
        assert_eq!(views[0].replies[0].author, "user #7");
        // Nesting survives to arbitrary depth.
        assert_eq!(views[0].replies[0].replies[0].author, "grace");
        assert_eq!(
            views[0].datetime.as_deref(),
            Some("2026-06-21T17:10:33Z"),
            "a machine-readable timestamp for <time datetime=…>"
        );
        assert_eq!(views[0].timestamp, "2026-06-21 17:10");
    }

    /// The caps come from the spec, so the form cannot offer what the write
    /// path refuses.
    #[test]
    fn comment_thread_from_spec_takes_the_caps_of_the_spec() {
        let spec = CommentableSpec {
            comments_table: "comments",
            comment_pk: "id",
            type_column: "commentable_type",
            id_column: "commentable_id",
            parent_column: "parent_id",
            author_column: "author_id",
            body_column: "body",
            created_at_column: "created_at",
            soft_delete: false,
            parent_table: "posts",
            parent_pk: "id",
            parent_soft_delete: false,
            counter_column: None,
            parent_tenant_column: None,
            parent_sharded: false,
            author_table: None,
            author_pk: "id",
            author_name_column: None,
            max_depth: 2,
            max_body_bytes: 280,
        };
        let html = autumn_ui::widgets::comment_thread(
            &CommentThread::from_spec("c", "/comments/Post/1", &spec),
            &[],
        )
        .into_string();
        assert!(html.contains(r#"maxlength="280""#), "{html}");
    }
}
