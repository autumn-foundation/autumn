### Added

- **repository:** typed column consts and a scoped query builder.
  `#[model]` gives each field a const that is its Diesel column, so
  `Post::votes.eq("many")` does not compile. `repo.query()` starts from the
  repository's scoped base query: the tenant predicate, the soft-delete
  filter and the read route stay on, and `across_tenants()`,
  `.with_deleted()` and `on_primary()` are the named ways out. Named scopes
  are plain functions that return `autumn_web::repository::NamedScope`. Turn the
  consts off with `#[model(column_consts = false)]`. See
  [Typed queries](../docs/guide/repositories.md#10-typed-queries-column-consts-and-query).
