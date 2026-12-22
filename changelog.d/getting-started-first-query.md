### Documentation

- **docs:** the getting-started guide's hand-built `Todo` now builds in a
  fresh `autumn new` app. The guide said `autumn migrate` writes
  `src/schema.rs`; it does not, so the guide now shows the `table!` block to
  write. The dependency block no longer repeats `autumn-web`, and the
  `#[model]` version has the `#[default]` columns and the `serde_json`
  dependency it needs. CI now runs that part of the guide verbatim.
