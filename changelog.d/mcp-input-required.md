### Added

- **mcp:** multi round-trip input for `tools/call` on MCP `2026-07-28`.
  A handler returns `InputRequired` with URL or form elicitations, and
  reads the answers of the retry with the `McpInput` extractor. The server
  encrypts `requestState` (AES-256-GCM, keyed from the signing secret) and
  binds it to the caller, the tool, the arguments and a 15-minute expiry.
  Legacy clients get a tool error with the messages and URLs, and so does
  a task tool. Direct HTTP calls get `428`.
