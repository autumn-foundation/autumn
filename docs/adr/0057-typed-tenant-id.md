# ADR 0057: A Typed Tenant Id

- Status: Accepted
- Date: 2026-12-08
- Deciders: Autumn maintainers
- Tags: tenancy, api, breaking-change

## Context

A tenant id is a `String` everywhere in the framework. The public API spells
it in five shapes:

| Shape | Where |
| --- | --- |
| `String` | `Tenant(pub String)`, `with_tenant`, `extract_tenant_from_parts`, model fields |
| `&str` | `TenantInsertable::tenant_values`, `ModelTenantIdMeta::try_set_tenant_id`, cost, bulkhead and cell APIs |
| `Option<String>` | the `CURRENT_TENANT` task-local, nullable model fields |
| `Option<&str>` | plugin sandbox capabilities, log context |
| `""` or `"default"` | the "no tenant" value: `""` in framework tables, `"default"` in broadcast topics (`DisplayTenantId`) |

The compiler cannot tell a tenant id from an email, a slug or a user id. A
call that swaps two `&str` arguments compiles. The idiomatic-Rust survey of
2026-12-08 ranked this gap first among the breaking ones ("newtypes for
ids").

`fleet_layout::TenantDbId` already exists. It is a *validated* id: safe as a
file name. It is not the id the request carries.

## Decision

Add `autumn_web::tenancy::TenantId`, a newtype over `String`, and use it at
every public surface that names a tenant.

### Shape

- `TenantId` does **not** validate. Each tenancy source (header, subdomain,
  session, JWT, custom domain) already checks its own input. A stored
  `tenant_id` column must read back as a `TenantId`, including `""`. A use
  that needs a stricter shape parses a refinement, as `TenantDbId` does.
- No `Deref<Target = str>`. Deref to the inner type is the "Deref
  polymorphism" anti-pattern. Use `as_str()`, `AsRef<str>`, `Borrow<str>` or
  `Display`.
- `Borrow<str>` holds because `Hash`, `Eq` and `Ord` agree with `str`: a
  `HashMap<TenantId, _>` reads with a `&str`.
- `PartialEq` with `str`, `&str` and `String`, both ways, so a test can write
  `assert_eq!(tenant, "acme")`.
- `From<String>`, `From<&str>`, `From<&String>`, `FromStr` (infallible) in;
  `From<TenantId> for String` and `into_string()` out.
- `TenantId::current()` reads the task scope. It replaces
  `CURRENT_TENANT.try_with(Clone::clone).ok().flatten()`.

### Wire and storage

- **serde:** `#[serde(transparent)]`. JSON, query strings and capsules keep
  the plain-string shape. Old payloads read unchanged.
- **Diesel:** `AsExpression` and `FromSqlRow` with `sql_type = Text`, and
  `ToSql<Text, DB>` / `FromSql<Text, DB>` for every backend where `String`
  has them (Postgres and SQLite). A `tenant_id: TenantId` field works in a
  `Queryable`, `Selectable` or `Insertable` struct, and
  `col.eq(&tenant_id)` compiles. No column changes type. No migration.
- **sqlx:** Autumn has no sqlx dependency, so it ships no `sqlx::Type` impl.
  An app on sqlx binds `tenant_id.as_str()`.
- **OpenAPI:** `OpenApiSchema` gives `{"type": "string"}`, the same as
  `String`.

### Staging

The change lands in stages. Each stage is one PR. Stages 1 and 2 shipped in
0.12.0. Stages 3 and 4 ship together in the next release.

1. **The type and the request edge** (this ADR's PR). `TenantId`, the
   `Tenant` extractor (`Tenant(pub TenantId)`), `with_tenant(impl
   Into<TenantId>)`, `extract_tenant_from_parts*` return `TenantId`, and
   `DisplayTenantId` for `TenantId` and `Option<TenantId>`. The examples and
   the `saas` / `teams` templates follow.
2. **Framework parameters, cold paths.** A lookup takes `&TenantId`: cell
   router, custom-domain listing, issuance and removal, ACME offboarding,
   billing `scope_identity`. An input that the framework stores takes
   `impl Into<TenantId>`: custom-domain `register`, `RequestCost` (its
   `tenant` field is `Option<TenantId>`), search filters, log context and the
   plugin-sandbox services. Callers that pass a `&str` or a `String` there
   compile unchanged.
   The per-request lookups (bulkhead, tenant cells, job tenant lanes, the
   cost table key, the plugin-sandbox key helpers) move in stage 3. Today
   they borrow the `Option<String>` task-local. A `&TenantId` parameter
   before stage 3 would copy the id on each request.
3. **The task-local and the macros.** Two PRs.
   - 3a: `CURRENT_TENANT` holds `Option<TenantId>`. `with_tenant` stores
     the id with no copy. `TenantPropagatingBody::tenant_id` is a
     `TenantId`. Generated repository code reads the tenant through one
     hidden helper, so it does not name the task-local.
     The keyed limiters keep `&str` keys: `TenantBulkhead`,
     `TenantCellRegistry` and the cost table. Their callers hold an
     `Arc<str>` (the tenant-cell handle, the bulkhead map) or a job row's
     string (job tenant lanes). A `&TenantId` key there would copy the id
     on each call. A caller with a `TenantId` passes `as_str()`.
   - 3b: `#[model]` does not generate the `tenant_id` field. The app
     declares it. So every path that `#[model]` and `#[repository]`
     generate for a `tenant_scoped` repository accepts
     `tenant_id: TenantId` (or `Option<TenantId>`) as well as `String`:
     stamping on insert, the hook drafts, bulk writes, preload, the
     version history, the ledger and search. A `String` field still
     compiles, so this stage breaks no app. The templates and examples
     declare `TenantId`.
4. **The "no tenant" value.** One spelling, decided with stage 3: framework
   tables keep `""` on disk, and the API shows it as `None`.
   - 4a: the broadcast topic drops its `default` placeholder. A
     `tenant_scoped` repository publishes through
     `tenancy::scoped_topic`: a tenant gives `tenant:{id}:{topic}`, and no
     tenant (`None` or `""`) gives `{topic}`. Before, a tenant named
     `default` shared the no-tenant topic. `DisplayTenantId` reads `None` as
     `""`. An explicit empty tenant in scope (`with_tenant("")`) keeps its
     own cache slot. The plugin sandbox key segment `-` is an encoding of
     absence inside a key, not a tenant value, so it stays.
   - 4b: the last public fields that name a tenant hold `TenantId`:
     `SearchDocument`, `LedgerRevision`, the log fields (`LogFields`) and
     `QuotaExceeded`. An empty id given to the log context reads as no
     tenant. A ledger revision keeps its stored value, `NULL` or `""`,
     because its hash tells the two apart.

### Compatibility shims

- `with_tenant` takes `impl Into<TenantId>`, so every caller that passes a
  `String` or a `&str` compiles unchanged.
- `PartialEq<&str>` keeps `assert_eq!(tenant, "acme")` compiling.
- `Tenant(t)` destructuring breaks where `t` was used as a `String`. The fix
  is `t.as_str()` or `t.into_string()`.
- No `#[deprecated]` aliases: a `type TenantId = String` alias cannot become
  a newtype later without a second break, and the extractor's field type
  cannot be deprecated.

## Consequences

- An app that reads `Tenant(t)` as a `String` gets a compile error, and the
  migration guide gives the one-line fix.
- A model chooses its field type. `tenant_id: TenantId` is the default in
  the templates. `tenant_id: String` keeps compiling.
- The pattern sets the house rule for the next ids (user, job, plugin): a
  non-validating newtype at the edge, a validating refinement where a use
  needs one.

## Alternatives

- **`type TenantId = String`.** No safety. Rejected.
- **A validating `TenantId`.** Breaks reading rows written by older
  versions, and the `""` sentinel. Rejected; `TenantDbId` keeps validation
  where it matters.
- **`Arc<str>` inside.** Cheaper clones, but every Diesel load allocates a
  `String` anyway. Revisit if a profile shows clone cost.
