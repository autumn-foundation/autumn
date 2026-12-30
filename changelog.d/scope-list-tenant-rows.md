### Security

- **Breaking:** **repository:** the generated list endpoint of a
  `tenant_scoped` repository with a `scope = ...` now returns only the current
  tenant's rows. The endpoint returned every row the scope's own query read, so
  a scope that shows all rows to an admin, as in the authorization guide, let
  the admin of one tenant read the rows of every tenant. The total count had
  the same leak. The endpoint also drops the rows that `soft_delete` hides.
  A hand-written handler that calls `Post::scope(&ctx).load(..)` is not
  covered: add the tenant filter to the scope
  ([migration guide](docs/migrations/next.md#repositories-the-list-endpoint-keeps-a-scope-inside-the-tenant)).
