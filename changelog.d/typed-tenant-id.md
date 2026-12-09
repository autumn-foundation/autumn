### Breaking Changes

- **Breaking:** tenant ids are typed. `autumn_web::tenancy::TenantId` is a
  newtype over `String` with serde, Diesel `Text` and OpenAPI impls. The
  `Tenant` extractor holds a `TenantId`, `extract_tenant_from_parts` returns
  one, and `with_tenant` takes `impl Into<TenantId>`. Use `.as_str()` or
  `.into_string()` where the code read a `String`. See ADR 0057
  ([migration guide](docs/migrations/next.md#tenancy-tenant-ids-are-tenantid-not-string)).
