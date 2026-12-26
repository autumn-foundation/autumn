### Fixed

- **`autumn generate admin`: an edit writes only the fields on the form.** An
  adapter whose model has a required column that is read-only, hidden, excluded
  or not listed answered every edit with `missing field`. Such a column now
  keeps its stored value (#4217).
- **`autumn generate admin`: a required date-time with no default is on the
  create form.** It was read-only, so no record could be created. It is now
  set on create and read-only after that.

### Changed

- **`autumn generate admin` refuses `--readonly`, `--hidden` and `--exclude` on
  a required column with no default.** The create form could not make a record
  without the column. The message names the ways out. Adapters that are already
  generated are not affected.
