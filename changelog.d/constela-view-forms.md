### Added

- **view (experimental):** a page a model writes can hold a form. The Constela
  lowering of `autumn-view` builds in the hosts `form` and `input`.
  `Offer::input` names each field that a person types. Only a form carries such
  an offer, the form holds exactly those inputs, and the document cannot write
  the field itself. `Allowlist::decode` accepts typed text that the app writes
  back another way, such as trimmed. An app can no longer register the host
  names `form` and `input` (`docs/adr/0060-autumn-view-semantic-ui.md`,
  amendment 12). The crate is unpublished, so the Claude plugin has no entry for
  it yet [no-plugin].
