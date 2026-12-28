### Added

- **cli:** `autumn maintenance plan --log access.log --for 20m` finds the
  quietest time for a maintenance window. It counts the requests maintenance
  mode would have refused (only writes with `--readonly`), judges each time by
  its busiest window in the log, and shows how much of the 30-day error budget
  of each availability SLO the window would spend. A log of 14 days or more
  tells the days of the week apart.
