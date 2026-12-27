### Added

- **view (experimental):** `autumn-view` takes text input. `form`, `input` and
  `submit` run one typed action with the typed text as its fields, and
  `Effect::Focus` returns the caret to an input. An action that takes time can
  answer at once and carry on: `ActionOutcome::load` names the action the
  client posts next, and the server keeps no state between the two. Both work
  in HTML, in headless tests and in the native client of `examples/view-tasks`
  (`docs/adr/0060-autumn-view-semantic-ui.md`, amendment 5). The crate is
  unpublished, so the Claude plugin has no entry for it yet [no-plugin].
