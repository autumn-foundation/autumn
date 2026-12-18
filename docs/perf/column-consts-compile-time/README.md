# Column consts and `query()`: compile time on a 30-column model

`#[model]` adds one associated const for each field. `#[repository]` adds
`query()` and its `ScopedQuerySource` impl. This page measures what that
costs an app that compiles a wide model.

## Result

The cost is in the noise. A leaf rebuild takes about 2.0 s before and
after, and `cargo check` about 0.6 s. The binary does not change. The
expanded source grows by 0.3 %.

| Measure | Before | After |
|---|---|---|
| `cargo build`, leaf crate, 5 runs (s) | 2.15, 2.12, 2.18, 1.92, 1.80 | 2.13, 1.98, 1.98, 2.01, 1.80 |
| `cargo build`, mean (s) | 2.03 | 1.98 |
| `cargo check`, leaf crate, runs 2 to 5 (s) | 0.63, 0.64, 0.66, 0.65 | 0.61, 0.64, 0.60, 0.60 |
| `cargo check`, mean (s) | 0.65 | 0.61 |
| Debug binary (bytes) | 660,875,096 | 660,875,096 |
| Expanded source (lines) | 26,776 | 26,868 |
| Expanded source (bytes) | 1,503,865 | 1,508,402 |

The first `cargo check` run builds the dependencies (80 s before, 72 s
after). It is not a leaf measure, so the table leaves it out.

The 30 consts add 30 lines of the form
`pub const c01: wide_rows::c01 = wide_rows::c01;`, each with a doc line.
A const is the Diesel column itself, a zero-sized type. It adds no new
trait impl, so the type checker has no new work. The binary stays the same
size because nothing calls the consts or `query()`.

## Method

- Toolchain: rustc 1.99.0 (b940084d7 2026-09-28), Linux x86_64, debug profile.
- "Before" is the base commit with the change stashed. "After" is the
  change.
- The probe is one binary crate outside the workspace. It depends on
  `autumn-web` by path and holds one model with an `id` and 29 columns
  (`Text`, `Int4`, `Bool`, `Nullable<Text>` and `BigInt`, in turn),
  and a plain `#[repository]`:

  ```rust
  #[autumn_web::model(table = "wide_rows")]
  pub struct WideRow {
      #[id]
      pub id: i64,
      pub c01: String,
      pub c02: i32,
      pub c03: bool,
      pub c04: Option<String>,
      pub c05: i64,
      // ... the same five types again, to c29
  }

  #[autumn_web::repository(WideRow, table = "wide_rows")]
  pub trait WideRowRepository {}
  ```

- Each run touches `src/main.rs` and times `cargo build` (or
  `cargo check`), so only the probe crate compiles.
- The expanded source is the output of
  `cargo rustc --profile=check -- -Zunpretty=expanded`.
