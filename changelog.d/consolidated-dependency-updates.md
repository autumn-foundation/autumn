### Breaking Changes

- **Breaking:** **scheduler:** a cron pattern that older releases read as
  another time, such as `0 0 0 * * JAN` or `SUN6`, is now an error, and a
  wildcard step in the year field counts even years (`croner` 5.1)
  ([migration guide](docs/migrations/next.md#scheduler-a-cron-pattern-the-parser-guessed-at-is-now-an-error)).

### Fixed

- **cli:** `autumn dev` rebuilds and restarts the app when the system drops
  file events, so a change in a large batch is not missed.

### Changed

- **deps:** `notify` 9, `notify-debouncer-mini` 0.8, `croner` 5.1, `h3` 0.0.9,
  `h3-quinn` 0.0.12, `serde-saphyr` 3.2 and `css-inline` 0.27, plus 23 minor
  and patch updates.
