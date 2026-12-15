### Fixed

- **repository:** a hooked `update(id, patch)` (`hooks = …`, with or without
  `versioned`, not `tenant_scoped` or `commit_hooks`) now locks the row
  before it reads it when no `lock_version` is given, as every other update
  path already did. Before, an update that committed while another was in
  `before_update` was overwritten by that one's stale copy of the row, and
  `versioned` recorded the stale row as the "before" image.
