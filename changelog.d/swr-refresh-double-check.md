### Fixed

- **cache:** A stale-while-revalidate read could start a second background
  refresh when another refresh finished between its read and its claim. The
  second one repeated the work and overwrote the newer value. It now sees the
  newer value and does not run. No API changes [no-plugin].
