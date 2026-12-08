### Changed

- **internals:** functions that took two or more `bool` flags now take a small
  enum or options struct, so a call site says what each flag means. Most of
  these are private. Four public items change, listed below.

### Breaking Changes

- **Breaking:** `JobRegistry::record_deduplicated(name, had_enqueue_mark,
  was_scheduled)` is now `record_deduplicated(name, WaitingMark)`
  ([migration guide](docs/migrations/next.md#jobs-record_deduplicated-takes-a-waitingmark)).
- **Breaking:** `capsule::observed_db_roles(has_primary, has_replica)` is now
  `observed_db_roles(&AppState)`, and is only built with `db` and without
  `sqlite`
  ([migration guide](docs/migrations/next.md#capsule-observed_db_roles-takes-the-appstate)).
- **Breaking:** `agent_authority::manifest::webmcp_exposure(input, tool,
  exclude, expose_all)` is now `webmcp_exposure(input, WebMcpFlags)`
  ([migration guide](docs/migrations/next.md#agent-authority-webmcp_exposure-takes-webmcpflags)).
- **Breaking:** the deprecated `security::proxy::extract_client_ip` is removed,
  as its 0.9.0 deprecation said. Use `ProxyResolver`
  ([migration guide](docs/migrations/next.md#security-extract_client_ip-is-removed)).
