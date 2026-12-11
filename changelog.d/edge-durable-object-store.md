### Added

- **edge:** `autumn edge bundle --store durable-object` binds the `kv`
  capability to a SQLite-backed Durable Object per tenant (`--shard
  subdomain`, the default) or per app (`--shard single`), and adds a signed
  publish route, `POST /__autumn/edge/publish`, that the origin writes
  through (ADR-0058). The JS host exports `EdgeStore`, `handlePublish`,
  `signPublish`, `durableObjectKv` and `subdomainShard`, and
  `createEdgeGateway` takes `kvFor(request)` for a per-request store.
