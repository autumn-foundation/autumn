### Added

- **constela:** `Document::evaluate` returns the evaluated view tree
  (`constela::tree`) that a render writes as HTML: elements with their final
  tag and attribute values, text, island wrappers, sanitized `markdown`
  markup, portals, and event bindings kept structured (event, action name,
  payload JSON, debounce and throttle). It makes every check `render` makes,
  with the same diagnostics, and `EvaluatedUi::to_rendered` writes the same
  bytes `render` returns. A renderer that is not a browser can read the tree.
- **constela:** the tree is bounded by the render's own limits: at most
  `max_nodes` × 296 bytes (on a 64-bit target) plus four bytes for each byte
  of `RenderLimits::max_output_bytes`, about 30 MiB by default. No construct
  keeps more than four bytes of tree for each byte of markup it writes, so no
  document that rendered before now fails, under any `RenderLimits`: the
  same documents render to the same bytes, and the same documents fail with
  the same diagnostics.
