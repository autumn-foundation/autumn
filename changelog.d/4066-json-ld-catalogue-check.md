### Fixed

- **autumn-ui:** `check::catalogue` no longer reports a JSON `<script>`, such
  as the `application/ld+json` block `JsonLd` renders, as an inline script.
  The browser does not run it, so the default CSP does not block it. The
  `widget-markup-csp` conformance check has the same fix (issue #4066).
