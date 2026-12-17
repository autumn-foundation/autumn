### Fixed

- **hooks:** a generated `UpdateModel` now keeps `Patch::Unchanged` through a
  serialize and deserialize round trip (#4014). Each `Patch<T>` field that is
  not `#[classified]` has
  `skip_serializing_if = "Patch::is_unchanged"`, so `Unchanged` is absent on the
  wire. Before, it wrote `null`, which came back as `Clear` and set the column to
  `NULL`. `Clear` still writes `null`. A payload that an older version wrote,
  and that is still in a queue, still holds `null` for each untouched field.
  It still decodes each such field as `Clear`. Drain the queue before you
  upgrade. An app that serializes an `UpdateModel` itself (a JSON response, a
  snapshot test) now sees no key for an `Unchanged` field. A format that writes
  fields by position, such as `bincode`, cannot decode the new output.

### Added

- **hooks:** `#[patch_input]` adds `#[serde(default, skip_serializing_if = …)]`
  to each `Patch<T>` field of a hand-written struct. Without `default`, an
  omitted field decodes as `Clear` and sets the column to `NULL`. With it, the
  field decodes as `Unchanged`, and a round trip keeps all three states.
- **cli:** `autumn check patch` reports a `Patch<T>` field in a `Deserialize`
  struct with no `default`, and one in a `Serialize` struct with no
  `skip_serializing_if`.
