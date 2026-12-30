# 2026-12-27: The generated list endpoint let a scope cross tenants

## Surface

`GET <api>` of a repository declared with `tenant_scoped`, `api = ...` and
`scope = ...`. `emit_api_handlers` in
`crates/autumn-macros-repository/src/api.rs` generates the handler.

| Generated read | What kept it in the tenant, before the fix |
| --- | --- |
| `GET <api>/{id}`, and the read before `PUT` and `DELETE` | `find_by_id`, tenant predicate |
| `GET <api>` with neither `policy` nor `scope` | `page` or `cursor_page`, tenant predicate |
| `GET <api>` with `policy` only | `find_all`, tenant predicate |
| `GET <api>` with `scope` | nothing |

## Threat model

Against an app that uses row-level tenancy and gives a `tenant_scoped`
repository the `Scope` that `docs/guide/authorization.md` shows, the admin of
one tenant reads the rows of every tenant with `GET <api>`. That admin is an
ordinary customer: the first account of their own organisation.

The guide's scope loads the whole table when the user has the `admin` role. The
guide did not say that a scope has to add the tenant filter, and the repository
is declared `tenant_scoped`. The section on raw Diesel in
`docs/guide/repositories.md` does say that raw queries get no tenant filter, but
it describes `query()`, not scopes.

Two smaller forms of the same gap:

- A user who belongs to two tenants sees both tenants' own rows in each.
- `total_elements` counts the rows of every tenant.

An app whose scope filters by tenant itself was not affected.

## Reproduction

`crates/autumn-web/tests/integration/security/tenant_scope_list_api.rs`. Two
tenants on subdomains, sentinel rows made by the test, real HTTP requests
through `TestApp`, Postgres in a testcontainer.

```
cargo test -p autumn-web --test integration_tests --features test-support tenant_scope_list_api -- --ignored
```

All four tests fail before the fix (`trunk-failure.txt`) and pass after it
(`after.txt`). In the first one, tenant B's admin gets `404` for tenant A's row
by id and then reads the same row in the list.

The two files come from a build of this test module alone. The full
`integration_tests` binary needs more memory than the machine had.

## Root cause

The handler passed the rows of `Scope::list` straight to
`Page::paginate_in_memory`. The scope is app code that gets a bare connection,
so nothing on that path applied the repository's `tenant_scoped` or
`soft_delete` rule.

## Fix

The handler passes the scope's rows through `Model::__autumn_preload_retain`,
before it counts them. `#[model]` already generates that function, for
`preload`: it holds the finders' tenant and soft-delete rules, and it returns an
error when a tenant-scoped repository has no tenant.

The function needs the model's `tenant_id` field. A model may leave the column
out, and then every row would pass, so that combination is now a compile error.

## Checked

- `Post::scope(&ctx).load(..)` in a hand-written handler returns exactly what
  the scope returns. It stays that way: it is the explicit way to read across
  tenants, and `Scope` knows nothing about the repository. The guide, the
  rustdoc and the migration guide now say that the scope must filter there.
- `autumn generate policy` writes an owner-filtered scope, or one that returns
  nothing. Neither has an admin branch. The owner filter had the two-tenant
  form of the gap at the generated endpoint. The fix covers it.
- The MCP list tool calls the same handler.
- `preload` of a model with no `tenant_id` field, on a `tenant_scoped`
  repository, still loads its rows without a tenant check. The rows come from
  the parent's foreign key, so the parent's tenant bounds them. Not changed.

## Affected versions

0.5.0, the first release with tenancy, through 0.12.0.
