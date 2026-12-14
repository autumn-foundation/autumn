### Fixed

- **widgets:** `modal` and `confirm_action` dialogs open centered in apps
  that use Tailwind. Tailwind's preflight reset (`margin: 0` on every
  element) overrode the browser's centering, so in every `autumn new` app the
  scaffold's Delete confirmation opened in the top-left corner of the screen.
  `.autumn-modal` now sets `margin: auto` itself.
