# ADR 0065: JSON Log Lines Are Written in Batches While Serving

- Status: Accepted
- Date: 2027-01-01
- Deciders: Autumn maintainers
- Tags: performance, logging

## Context

In production, each request writes one access log line as JSON, by default. The
runtime benchmark runs with `log.level = "warn"`, so it never measured that line.

A profile of the benchmark app at the default level shows that logging is the
largest single cost of a small request. Two parts of it can be avoided:

- **The text.** `tracing-subscriber` keeps the fields of each span as JSON text.
  For every event it parses that text and writes it again, twice for the current
  span.
- **The `write`.** The worker thread makes one system call per line, while it
  holds the process-wide stdout lock. On a pipe, which is what a container
  runtime gives, the call also wakes the reader. It was 8.7% of the app's CPU
  time.

## Decision

1. **Autumn formats the JSON line itself, with the same bytes.** The span text is
   copied, not parsed. The stock formatter still writes the events that need
   more than a copy. A property test compares the two.
2. **While the server accepts requests, one thread writes the lines**, at most
   5 ms after the first line of a batch.
3. **No line is dropped.** When 1 MiB is waiting, the caller writes it.
4. **A `WARN` or `ERROR` line is written before the log call returns**, with every
   line before it. The framework logs at `ERROR` before it exits the process, so
   the reason is never lost.
5. **Startup and shutdown write every line at once.** So do pretty output, which
   is the default in dev, and a process that does not serve.
6. **`log.buffered = false` turns the batches off.**

## Consequences

- The gain is highest for an app with small, fast requests.
- A process that is killed or calls `std::process::exit` can lose the `INFO`
  lines of its last 5 ms.
- A `println!` in a handler can appear before a log line from just before it.
- The format code must follow `tracing-subscriber` when its JSON output changes.
  The comparison tests fail when it does.

## Alternatives

- **`tracing-appender`.** It has no way to write an `ERROR` line before the log
  call returns, and by default its queue drops lines when it is full. It also
  allocates each line again to send it to its thread.
- **Flush when a worker parks.** It needs hooks on the Tokio runtime, and an app
  can build its own runtime.
- **Off by default.** The production default would stay slow, and the apps that
  need the gain most would not know about the key.
- **Log less.** The access log is on by default for a reason.
