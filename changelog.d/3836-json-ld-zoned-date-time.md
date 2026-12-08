### Fixed

- **json-ld:** `JsonLd::set` now writes a `jiff::ZonedDateTime` as ISO 8601.
  It keeps the UTC offset and removes the RFC 9557 `[zone]` part:
  `2026-01-01T10:00:00-05:00[America/New_York]` becomes
  `2026-01-01T10:00:00-05:00`. A text value with this shape changes too
  (issue #3836).
