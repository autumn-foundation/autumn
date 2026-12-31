### Performance

- A request costs 5% to 23% less CPU, with no change to the app. In the
  benchmark app on one core, a JSON list serves 31% more requests per second, a
  JSON create 8% more, an HTML page 6% more, one JSON record 6% more, and
  `/health` 4% more.
  - A timestamp column is decoded, and written to JSON, with integer arithmetic
    in place of `core::fmt` and a `String`. This is most of the gain on lists.
  - `Json<T>`, `Page<T>` and `CursorPage<T>` serialize into a `Vec`. The bytes
    are the same.
  - `Json<T>` reads a valid `application/json` body with plain `serde_json`.
    Only a body that does not parse goes to the parser that names the field, so
    the error text is the same.
  - A request no longer takes two locks that all connections shared: one for the
    shutdown signal and one for the latency samples of `/actuator/metrics`. It
    also no longer reads the process environment.
  - A request copies the middleware stack two times fewer, and writes fewer
    reference counts that all worker threads share.
