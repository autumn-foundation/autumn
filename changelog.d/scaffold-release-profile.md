### Performance

- `autumn new` writes a release profile with thin link-time optimization and one
  codegen unit into `Cargo.toml`. In the benchmark app it serves 12% to 20% more
  requests per second. The cost is build time: on four cores a full release
  build of that app goes from 4.3 to 7.2 minutes, and a rebuild after a change
  in the app from 14 seconds to about 2 minutes. `autumn dev` is not affected.
  To build faster, delete the two lines. An existing app gets the same with
  [two lines](docs/guide/getting-started.md#the-release-profile). The `saas` and
  `cms` starters do the same.
