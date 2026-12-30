# ADR 0063: A Scaffolded App Sets mimalloc as Its Allocator

- Status: Accepted
- Date: 2026-12-30
- Deciders: Autumn maintainers
- Tags: performance, scaffold

## Context

Under load, the first limit of an Autumn app on Linux is not its own code. It
is glibc malloc. A Tokio task moves between worker threads, so memory is often
freed by a thread that did not allocate it, and glibc takes the lock of the
owner's arena for that. A profile of the benchmark app at saturation shows the
workers in `__lll_lock_wait_private`, called from `malloc` and `free`.

The benchmark app on two cores, 200 connections, the mean of two interleaved
rounds per allocator:

| Scenario | glibc | mimalloc | jemalloc |
|----------|-------|----------|----------|
| HTML page with a query | 12,457 req/s | 17,980 (+44%) | 19,258 (+55%) |
| JSON read | 16,973 req/s | 22,763 (+34%) | 24,191 (+43%) |
| JSON create | 8,317 req/s | 9,172 (+10%) | 9,135 (+10%) |
| Peak memory | 36 MiB | 43 MiB | 38 MiB |

A second run, on a later version of the framework, compared glibc and mimalloc
over four rounds. mimalloc served 54% more HTML pages, 43% more JSON lists and
reads, and 5% more creates. Peak memory was 48 MiB, against 36 MiB.

A Rust program has one global allocator.

## Decision

1. **`autumn new` writes a mimalloc `#[global_allocator]` static into
   `src/main.rs`**, and the dependency into `Cargo.toml`. The `saas` and `cms`
   starters do the same. A `--daemon` app with no database does not: it serves
   one desktop, and mimalloc would be its only dependency that needs a C compiler.
2. **The framework crates never set an allocator.** A library that sets one
   takes the choice from every binary that links it.
3. **The static stays in the binary.** `autumn generate tauri-mobile` moves the
   app into a library that an Android or iOS shell links. It leaves the static in
   `src/main.rs`.

## Consequences

- A new app serves more requests per second with no configuration. It uses a
  about 10 MiB more memory.
- An existing app does not change. Its owner adds two lines to get the same.
- A new app compiles one more small C library. With a database it already needs
  a C compiler.
- An app that counts allocations must replace the static.

## Alternatives

- **jemalloc.** It is faster on reads in this measurement, and uses less memory.
  Its crate does not support Windows with MSVC, which is a supported platform for
  Autumn, and its C build is much slower.
- **A feature of `autumn-web`.** Cargo unifies features. One crate in the graph
  that turns the feature on would set the allocator for the whole program, and
  break an app or a test that sets its own.
- **Tune glibc with `MALLOC_ARENA_MAX`.** It changes the number of arenas. A free
  from another thread still takes the lock.
