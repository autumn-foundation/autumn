### Performance

- `autumn new` makes mimalloc the global allocator of the app, in `src/main.rs`.
  glibc malloc takes a lock when one worker thread frees what another one
  allocated. In the benchmark app at saturation, on two cores, mimalloc serves
  35% to 55% more requests per second on pages and JSON reads that run a query,
  and 5% to 10% more on writes. Peak memory goes from 36 to 48 MiB. The static
  and the dependency are in your app: delete them to use the system allocator.
  An existing app gets the same with
  [two lines](docs/guide/getting-started.md#the-memory-allocator). The `saas` and
  `cms` starters do the same. `autumn generate tauri-mobile` keeps the static out
  of the library that a device links.
