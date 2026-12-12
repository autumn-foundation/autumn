### Breaking Changes

- **Breaking:** `autumn_web::tenancy::CURRENT_TENANT` holds
  `Option<TenantId>`, and `TenantPropagatingBody::tenant_id` is a `TenantId`.
  Read the tenant with `TenantId::current()` and scope one with
  `with_tenant`. See ADR 0057
  ([migration guide](docs/migrations/next.md#tenancy-current_tenant-holds-optiontenantid)).
