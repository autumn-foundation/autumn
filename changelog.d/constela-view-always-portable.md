### Changed

- **view (experimental):** a page a model writes always draws on every
  renderer. The Constela lowering of `autumn-view` refuses markup that has no
  view (`view.web_only`), in the document and in what an app host returns, and
  `check` reports each such element at its JSON path. `Lowering::require_portable`
  is gone (`docs/adr/0060-autumn-view-semantic-ui.md`, amendment 9). The crate
  is unpublished, so the Claude plugin has no entry for it yet [no-plugin].
