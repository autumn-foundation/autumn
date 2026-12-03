### Fixed

- **json-ld:** `JsonLd::set` writes a `jiff::ZonedDateTime` as ISO 8601. It
  keeps the UTC offset and drops the RFC 9557 `[zone]` name, so
  `2026-01-01T10:00:00-05:00[America/New_York]` becomes
  `2026-01-01T10:00:00-05:00` (issue #3836).
- **schema-org audit:** a date-time or time with text after its time or
  offset, such as `[America/New_York]`, is a `wrong-value` (issue #3836).
