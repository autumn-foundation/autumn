### Breaking Changes

- **Breaking:** `#[model]` adds an associated const for each field, with the
  field's name. An inherent method or const of the same name on the model now
  fails with `E0592`. Rename the item, or put `#[no_column_const]` on the
  field ([migration guide](docs/migrations/next.md#models-model-adds-a-column-const-for-each-field)).
