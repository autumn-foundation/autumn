### Added

- **view (experimental):** `autumn-view` forms have `required` inputs and
  selects, and each client stops a submit while one is empty
  (`View::missing`). `Format::Code` is a text area in a fixed-width font.
  `link_button` is a link that looks like a button. `Effect::Navigate` has an
  optional `message` for the next screen, and `ActionOutcome::message` gives it
  to the web handler. See amendment 14 of ADR 0060. The crate is unpublished,
  so the Claude plugin has no entry for it yet [no-plugin].

### Fixed

- **ui:** an `<a>` with the `autumn-button` classes is as high as a `<button>`.
  It was 2 px higher [no-plugin].
