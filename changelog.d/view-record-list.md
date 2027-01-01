### Added

- **view (experimental):** an `autumn-view` action can ask the user before the
  rest of it runs (`ActionOutcome::confirm`). `pick_table` is a table whose
  rows a user picks, and `ActionRef::picked` reads their keys. A `Column` can
  sort. `html::VIEW_JS` runs the checkbox that picks every row. See amendment
  15 of ADR 0060. The crate is unpublished, so the Claude plugin has no entry
  for it yet [no-plugin].

### Fixed

- **admin:** `autumn-admin-plugin` exports `ActionStyle`, so an app can declare
  an `AdminAction` of its own. The type of its `style` field was private
  [no-plugin].
