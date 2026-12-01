### Added

- **CLI:** `autumn new <name> --ui` adds a `<name>-ui` workspace member for
  the markup (autumn-ui and maud only). The app's `/` page calls it, Tailwind
  reads its classes, the Dockerfile copies it, and `autumn dev --ui` previews
  it. `autumn generate ui <name>` adds a component (view model, markup,
  fixture) and registers it; `autumn destroy ui <name>` removes it. See
  `docs/guide/ui-preview.md`.
- **autumn-ui:** `autumn_ui::check::catalogue` renders every fixture, follows
  its htmx URLs to the mock routes, and reports an inline style or script, a
  class with no rule in a linked stylesheet, a missing `/static/` file, or a
  URL with no mock route. `examples/todo-app-ui` runs it as a test.

### Fixed

- **CLI:** the layout of `autumn new` linked `/static/css/app.css`, which
  nothing writes, so no Tailwind class reached the page. It now links
  `/static/css/autumn.css`, the file `build.rs` writes.
- **CLI:** `autumn dev`, `autumn build` and `autumn routes`, in a workspace
  with a binary member below the app, could pick that member's binary
  instead of the app's. They now take the package in the current directory
  first.
