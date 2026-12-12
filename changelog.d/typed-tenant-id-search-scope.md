### Fixed

- **search:** a `#[searchable]` model on a `tenant_scoped` repository whose
  field is `tenant_id: TenantId` (or `Option<TenantId>`) now scopes its
  index to the tenant and stamps each document with it. Before, only a
  `String` field was recognized, so a search backend saw these documents
  with no tenant. [no-plugin]
