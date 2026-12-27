### Added

- **cli:** `autumn experiments plan <name> --baseline 4% --detect 10%` works out
  how many actors each variant of an A/B test needs before you read its
  result, how many days that takes at the pace of the last week, and the
  smallest change the test could show now and in the coming weeks. It works
  before the experiment exists too: `--weights` and `--per-day` replace the
  database. `--weights` also answers what another split would cost.
