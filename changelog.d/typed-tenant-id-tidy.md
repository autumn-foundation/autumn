### Deprecated

- A `#[model]` field `tenant_id: String` or `tenant_id: Option<String>` gives a
  deprecation warning at the field. Declare `tenant_id: TenantId` (or
  `Option<TenantId>`). A later release removes the `String` form. See
  ADR 0057, stage 5.

### Changed

- `TenantBulkhead::try_acquire` and `in_flight`, `TenantCellRegistry::get`,
  `get_or_create` and `evict`, `TenantCellHandle::new` and
  `CostAccountant::tenant` take `impl AsRef<str>`: pass `&tenant_id` for a
  `TenantId`, or a `&str`, with no copy.
