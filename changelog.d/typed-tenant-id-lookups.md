### Breaking Changes

- **Breaking:** framework lookups by tenant take `&TenantId`:
  `CellRouter::for_tenant` and `url_for`, the custom-domain
  `list_for_tenant`, `record_issuing_for`, `remove_tenant` and
  `offboard_tenant(_domains)`, and `autumn_billing::gate::scope_identity`.
  `RequestCost::tenant` is an `Option<TenantId>`. Custom-domain `register`,
  `RequestCost::with_tenant`, search filters, `set_tenant_id` and the plugin
  `for_tenant` take `impl Into<TenantId>`. See ADR 0057
  ([migration guide](docs/migrations/next.md#tenancy-framework-lookups-take-tenantid)).
