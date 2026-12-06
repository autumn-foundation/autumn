### Added

- **mcp:** multi round-trip input for `tools/call` on MCP `2026-07-28`.
  A handler returns `InputRequired` with URL or form elicitations, and
  reads the answers of the retry with the `McpInput` extractor. The server
  seals `requestState` with the signing secret and binds it to the caller,
  the tool, the arguments and a 15-minute expiry. Legacy clients get a
  tool error with the messages and URLs. Direct HTTP calls get `428`.
