### Fixed

- **cli:** `autumn schema-org audit` now checks the ranges of a date or time
  (#3837). Before, it checked only the digit count, so `2026-13-45` and
  `T99:99:99Z` passed. Now an impossible month, day, hour, minute, second or
  offset is a `wrong-value` warning. A leap day and a leap second (`:60`)
  pass. An RFC 9557 `[Zone]` suffix after the offset is a `wrong-value`
  warning (the audit half of #3836). A URL scheme in any letter case
  (`HTTPS://`) now passes.
