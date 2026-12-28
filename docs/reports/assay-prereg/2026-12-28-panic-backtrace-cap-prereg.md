# Pre-registration: can the panic event's backtrace be capped to fit a log pipeline and still name the panic site?

Written 2026-12-28, before any apparatus build or measurement, on trunk-dev
`2aa7835`, rustc 1.100.1, Linux x86_64, 4 cores.

## Question

With `RUST_BACKTRACE=1` a release app logs one `handler panic captured` event
per panic, and its `backtrace` field held about 963 KB on hello (side
observation of the 2026-12-21 assay, no verdict). Common log stores do not
take a line that long: Grafana Loki discards a line over 256 KB by default,
and a Google Cloud `LogEntry` is limited to 256 KiB.

Can `autumn_web::reporting` cap that text so that **every** panic event is
at most 64 KiB, while `autumn logs triage` still finds the same panic
families with a site for each as it does from the uncapped text?

## Decision fed

Decider: Mark. Whether the `reporting` feature caps the backtrace it puts on
`PanicInfo` (a bounded change to a field that exists; no new config, no
dependency).

- Yes (pursue): Nova or Bolt gets a small PR to write, with the cap rule that
  passed.
- No (kill): the text stays whole. The error-reporting guide gets a warning
  about log-line limits instead, or the cap waits for a structured
  `panic_site` field.

## Prior art read before writing this

- Loki: "Log lines that exceed the limit are discarded (`line_too_long`)",
  default 256 KB
  (<https://grafana.com/docs/loki/latest/configure/loki-limits/>).
- Google Cloud Logging: `LogEntry` 256 KiB, cannot be increased
  (<https://docs.cloud.google.com/logging/quotas>).
- `sentry-backtrace` trims frames around the panic machinery, and does not
  cap a symbol's length
  (<https://docs.rs/crate/sentry-backtrace/0.35.0/source/src/trim.rs>).
- Repo: #3969 (the site is the first frame past the panic machinery), #4147
  (stripped symbols lose the site: killed). No issue, PR or report caps the
  text. None of this says whether a cap keeps panic families apart.

## Riskiest assumption, attacked first

That a shortened symbol still tells two panic sites apart. The routes below
include pairs built to break a cap: same route, same message, and symbols
that differ only at the end, or only in the middle, of a very long name.

## Arms

One release build of hello with scratch panic routes. A scratch patch in
`reporting.rs` picks the arm from an environment variable, so all arms run the
same machine code.

- **A** (control): the text as it is today.
- **S**, simplest: keep the first 512 bytes of each line.
- **M**: a line over 400 bytes keeps its first 256 and last 128 bytes.
- **H**: M, plus 8 hex digits of a stable hash of the whole line.

S, M and H also stop at 32 KiB in total and say how many lines were left out,
so the frames nearest the panic are the ones kept. That makes the size line
easy to pass for the field itself; the site test is what decides.

## Routes (three requests each, per run)

1. `/boom/index/{n}`: slice index out of bounds in a plain handler.
2. `/boom/parse`: `expect` on a parse error in a plain handler.
3. `/boom/twin/{which}`, `first` and `second`: two methods of one long generic
   type (name over 1,000 bytes before the method), same message.
4. `/boom/mid/{which}`, `x` and `y`: one method on two long generic types that
   differ only in the middle of the name, same message.
5. `/boom/deep`: a panic under 200 recursive frames with long generic names.

That is 7 panic sites, 21 panics per run.

## Lines (fixed now, do not move)

Three runs per arm, all reported. `autumn logs triage` from this tree reads
each log. An event's size is the bytes of its JSON line.

An arm **passes** when, in all three runs:

- every panic event is at most 65,536 bytes; and
- triage reports the same panic families as A in the same run: as many
  families, the same event count in each, and a site for each.

Verdict:

- **Pursue:** at least one capped arm passes. The recommended arm is the
  first to pass in the order S, M, H (simplest first).
- **Kill:** no capped arm passes; or A's events are all at most 256,000 bytes
  (then there is no problem to solve).
- **Undetermined:** A itself does not give 7 families with 7 sites. The sites
  A cannot separate show nothing about a cap.

Reported, but not part of the verdict: total bytes per panic with the
standard panic hook's own stderr copy (no arm touches it), request time per
panic, and which families read `NEW` when a capped log is compared with an
uncapped `--baseline` (the one-time cost of a roll-out).

## Time box and budget

This session, about three hours. No spend. Containment: the panic routes and
the `reporting.rs` switch are a patch file, never merged as code. Only this
file, the report and the apparatus under `docs/reports/` are committed.
