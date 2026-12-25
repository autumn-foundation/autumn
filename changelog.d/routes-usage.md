### Added

- **cli:** `autumn routes usage --log app.log` joins the route table with the
  access log. It lists the routes with requests, the routes with none, and the
  requested routes that are not in this build, and exits 2 when there is one of
  those. Give it the log of the running release before a deploy to see which
  callers the deploy would break. Reads JSON and text logs, from a file or
  standard input.
