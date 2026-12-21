### Changed

- **perf:** [no-plugin] The offline-sync client store (`sync::SyncStore`)
  keeps its per-write and per-row statements compiled on its connection
  instead of parsing and planning them again on every call: the journal and
  row writes behind `put` and `delete`, the reads behind `get`, `list` and
  `pending_changes`, and the per-row work of a push acknowledgement and a
  pulled page. Compiling them was half of the client's cost. A note written
  offline, edited, pushed and pulled onto a second device costs 52% fewer
  instructions and 25% fewer allocated bytes (`sync_offline_session` bench).
  SQL text and results are unchanged.
