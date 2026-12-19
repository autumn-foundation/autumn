### Added

- **cli:** `autumn canary verdict --log-families` now tests warnings and errors
  logged outside access-logged requests (background jobs, excluded routes)
  per minute (#4092). The time both logs cover is cut into minutes, and each
  family gets a one-sided Fisher test on the minutes in which it was logged,
  so a new error that only the canary's background work logs fails the
  canary, while the same per-replica warning on both sides passes at any
  traffic split. A burst of lines in one minute counts once. Events with no
  timestamp in the shared minutes are still reported as not tested.
