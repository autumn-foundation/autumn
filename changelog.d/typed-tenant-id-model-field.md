### Added

- **tenancy:** a `tenant_scoped` model can declare `tenant_id: TenantId` (or
  `Option<TenantId>`) in place of `String`. Insert stamping, hook drafts,
  bulk writes, preload, version history, `ledgered` and `#[searchable]` all
  accept it. A `String` field still compiles. The `saas` and `teams`
  templates and examples now declare `TenantId`. See ADR 0057.
