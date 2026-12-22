### Fixed

- **mcp:** a `tools/call` with `inputResponses` and no `requestState` is
  refused with `-32602` before the handler runs. Before, the answers reached
  the handler, so a client could skip the first round of an `InputRequired`
  tool. An empty `inputResponses` is still a first round (issue #4071).
