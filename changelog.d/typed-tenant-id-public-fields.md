### Breaking Changes

- **Breaking:** `SearchDocument::tenant_id`, `LedgerRevision::tenant_id` and
  `log::context::LogFields::tenant_id` are `Option<TenantId>`, and
  `tenant_cell::QuotaExceeded::tenant_id` is a `TenantId`. JSON shapes do not
  change. `set_tenant_id("")` leaves the log context's tenant unset. See
  ADR 0057
  ([migration guide](docs/migrations/next.md#tenancy-public-tenant-fields-hold-tenantid)).
