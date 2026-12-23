### Fixed

- **repository:** a delete from an ordered list (`position(...)`) no longer
  fails with `deadlock detected` when `move_to` or another move runs on the
  same list at the same time. The move now gives way and starts again.
