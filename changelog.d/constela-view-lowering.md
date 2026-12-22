### Added

- **view (experimental):** autumn-view's `constela` feature
  (`autumn_view::constela`) lowers an evaluated Constela document to an
  autumn-view tree (ADR 0060 phase 2, amendments 1 and 2).
  A document names host components with `data-view` attributes (built-in
  `stack`, `row`, `card`, `list`, `item`, `empty`, plus the app's own through
  `Lowering::host`). A button reaches an app action only through an
  `Allowlist` of `Offer`s: the payload is a flat object of at most 16 scalar
  fields, decoded by the app's `Action::from_ref` and written back by
  `to_ref`, and `Allowlist::decode` holds the page's action route to the
  same rule. An app host draws a bound action through `Host::offer`, keeping
  the look and label its offer fixes. Generic elements lower to web-only
  `Raw` from Constela's own markup; a binding, a form that would submit a
  request, or a `view-` id or fragment inside one refuses the document. A
  lowered tree fits the wire's depth, node and byte limits with room for the
  app's page. `check` reports the static lowering faults at JSON paths for a
  repair prompt, and a `LowerError` answers `422` through `ConstelaError`.
  The feature turns on `wire` and the autumn-constela crate, not `html`, and
  never autumn-web. `examples/view-tasks` serves a generated task list at
  `/generated`. autumn-view is unpublished, so the Claude plugin has no
  entry for it yet [no-plugin].
