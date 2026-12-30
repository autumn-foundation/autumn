### Added

- **view (experimental):** `autumn-view` has more form controls: `Format` on an input (area, password, whole
  and decimal number, date, date and time), `select`, `checkbox` and an input
  `hint`. HTML, the headless `Screen` (`choose`, `check`) and the example's
  GPUI client draw them. A password value never leaves the server. An action
  carries up to 32 fields and 256 KiB of values. `examples/view-tasks` serves
  the admin panel's create and edit form as a `View` at `/members`. See
  amendment 13 of ADR 0060. The crate is unpublished, so the Claude plugin has
  no entry for it yet [no-plugin].
