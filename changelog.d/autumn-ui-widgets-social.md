### Breaking Changes

- **Breaking:** `CommentView::from_thread` and `CommentThread::from_spec`
  are now methods of the `CommentViewFromThread` and
  `CommentThreadFromSpec` traits. The prelude exports both, so code that
  imports `autumn_web::prelude::*` does not change. Other code adds
  `use autumn_web::widgets::{CommentThreadFromSpec, CommentViewFromThread};`
  ([migration guide](docs/migrations/next.md#widgets-from_thread-and-from_spec-are-trait-methods)).

### Changed

- **autumn-ui:** the social widgets (`reaction_controls`, `comment_thread`,
  `feed_page`, `infinite_feed`) moved to autumn-ui, behind its
  `widgets-social` feature. A UI crate can call them with no autumn-web
  dependency. `autumn_web::widgets` still exports them.
