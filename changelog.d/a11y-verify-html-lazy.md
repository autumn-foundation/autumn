### Fixed

- **a11y:** `autumn a11y verify` also reads `html_lazy!` blocks. It read only
  `html!`, so a button without a name in an `html_lazy!` block passed the gate.
