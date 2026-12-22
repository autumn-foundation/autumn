### Fixed

- **constela:** a `markdown` node can no longer use memory far over the
  render's bound (issue #4129). 1.5 MB of `*a* ` peaked over 200 MiB. One
  `markdown` node may now make at most 50 000 Markdown nodes, or
  `RenderLimits::max_nodes` if that is higher. Past the limit the render fails
  with `constela.render_limit`. Ordinary text stays under it up to about
  700 KB. For more, split the text or raise `max_nodes`.

### Added

- **markdown:** `render_user_content_html_metered` renders user content with a
  byte limit and a node limit, and returns `UserContentError` when it reaches
  one. The node limit bounds the memory of the Markdown parser and the
  sanitizer.
