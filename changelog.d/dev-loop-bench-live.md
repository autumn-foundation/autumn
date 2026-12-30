### Fixed

- **cli:** `autumn dev-loop-bench` measures. It runs `autumn dev` on a copy of
  the example, edits its files and times each change class. Before, it reported
  0 ms and `PASS` for each class. A class that gives no sample is now
  `NOT MEASURED` and fails `--fail-on-regression`. `--example` accepts
  `examples/hello` and `examples/todo-app` (#4264).
