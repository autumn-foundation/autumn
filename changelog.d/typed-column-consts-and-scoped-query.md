### Added

- **repository:** typed column consts and a scoped query builder.
  `#[model]` gives each field a const. The const is the Diesel column, so a
  wrong value type, such as `Post::votes.eq("many")`, does not compile.
  `repo.query()` starts from the scoped base query of the repository: the
  tenant predicate, the soft-delete filter and the read route stay on. The
  named ways out are `repo.across_tenants()`, `repo.query().with_deleted()`
  and `repo.on_primary()`. A named scope is a plain function that returns
  `autumn_web::repository::NamedScope`. Turn the const off for one field
  with `#[no_column_const]`, or for all fields with
  `#[model(column_consts = false)]`. See
  [Typed queries](docs/guide/repositories.md#10-typed-queries-column-consts-and-query).
