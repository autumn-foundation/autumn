### Documentation

- **autumn-ui:** the docs now say that autumn-web serves the htmx scripts in
  `autumn_ui::scripts` (htmx, its SSE extension, idiomorph and the htmx CSRF
  helper) only with its `htmx` feature. The feature is on by default. A build
  with `default-features = false` adds `"htmx"`, or those paths return 404
  (issue #4077). The 0.12.0 entry for `autumn_ui::scripts` did not say so.
