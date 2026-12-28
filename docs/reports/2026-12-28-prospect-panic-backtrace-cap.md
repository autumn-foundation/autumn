# ⛏️ Prospect: can the panic event's backtrace be capped under 64 KiB and still name the panic site? (pursue: 33 KB vs 64 KiB line, 7/7 sites)

## 🎯 Question

With `RUST_BACKTRACE=1` a release app logs one `handler panic captured` event
per panic. Can its `backtrace` text be capped so that every event is at most
64 KiB, while `autumn logs triage` still finds the same panic families, each
with its site?

- **Decision:** whether the `reporting` feature caps that text.
- **Decider:** Mark.
- **Why it matters:** the event is one line of about 962 KB. Grafana Loki
  discards a line over 256 KB by default, and a Google Cloud `LogEntry` is
  limited to 256 KiB. So the one event that names the panic site can be the
  one the log store does not keep.

## ⚖️ Pre-registration

[`assay-prereg/2026-12-28-panic-backtrace-cap-prereg.md`](assay-prereg/2026-12-28-panic-backtrace-cap-prereg.md),
commit `0eed012`, pushed before the apparatus was built.

- **Pursue:** a capped arm keeps every panic event at or under 65,536 bytes
  and gives the same families as the control, with a site for each, in all
  three runs. Arms are ranked S, M, H, simplest first.
- **Kill:** no capped arm passes, or the control's events are all at or under
  256,000 bytes.
- **Undetermined:** the control does not give 7 families with 7 sites.

## 🔍 Prior art

- Loki limits: <https://grafana.com/docs/loki/latest/configure/loki-limits/>.
  Google Cloud Logging quotas: <https://docs.cloud.google.com/logging/quotas>.
- `sentry-backtrace` trims frames around the panic machinery and does not cap
  a symbol's length:
  <https://docs.rs/crate/sentry-backtrace/0.35.0/source/src/trim.rs>.
- In this repo, #3969 made the first frame past the panic machinery the
  family's site, and #4147 noted the size in passing. Nothing measured a cap.

## 🧪 Apparatus

One release build of `examples/hello` with 5 scratch routes (7 panic sites),
and a switch in `reporting.rs` that picks the arm from an environment
variable. All arms run the same binary.

| Arm | Rule |
| --- | --- |
| A | Control: the text as it is today |
| S | First 512 bytes of each line |
| M | A line over 400 bytes keeps its first 256 and last 128 bytes |
| H | M, plus 8 hex digits of a hash of the full symbol |

S, M and H stop at 32 KiB in total. The frames nearest the panic come first
and are the ones kept.

Stubs, all of them:

- The cap sits in the panic hook, so it changes the text for every reader of
  it. A real change can sit in `LogReporter` alone (see the cost section).
- The arm is read from an environment variable on each panic.
- The hash is FNV-1a, 32 bits, picked for size. Collisions were not studied.
- A fixed signing secret and one `trusted_hosts` entry, so `prod` boots.
- No database, one node, one request at a time, JSON logs only.
- Linux x86_64, release profile, rustc 1.100.1 only. A dev build adds
  `at file:line` lines, and was not measured.
- The log-store limits come from their documentation. No event was sent to
  Loki or Google Cloud.

One correction before any capped arm ran: the first build's long generic name
was 562 bytes per frame, and the registration asks for over 1,000. The type
was nested one level deeper (1,103 bytes) and rebuilt. The only run on the
first build was one control smoke run (21 events, 961,698 to 1,074,185 bytes).

## 📊 Assay (all runs)

21 panics per run, 7 sites, 3 panics each. All 252 requests answered 500.
The three runs of each arm gave the same numbers.

| Arm | Runs | Event bytes, min to max | Panic families (control: 7) | Merged | Passes |
| --- | --- | --- | --- | --- | --- |
| A | 3 | 961,698 to 1,183,529 | 7, all with a site | (control) | (over the size line) |
| S | 3 | 28,370 to 33,037 | 5, all with a site | both pairs | no, 0/3 |
| M | 3 | 23,745 to 32,942 | 6, all with a site | the `mid` pair | no, 0/3 |
| H | 3 | 24,115 to 32,974 | 7, all with a site | none | **yes, 3/3** |

The size line was easy to pass by design: 32 KiB is part of the rule. The
sites decided the result.

- **Plain handlers:** all three caps kept both plain-handler sites whole
  (106 and 174 bytes per frame). The failures are all on the routes built to
  break a cap, where the panicking function's own name is over 1,000 bytes.
- **Worst cases:** S merges two methods of one long generic type, because the
  method name is at the end. M keeps those apart, and merges two types that
  differ only in the middle. H keeps both pairs apart.
- **Deep recursion:** with 200 long-named frames above the middleware, H cuts
  the text at 32 KiB and the site survives, because it is near the top.

Reported, not part of the verdict:

- **Where the bytes are:** a plain panic has 93 frames. The ten longest hold
  86% of the text, and the longest is 223,751 bytes. They are middleware
  futures whose types are written out in full.
- **The other copy stays.** The standard panic hook prints its own backtrace
  to stderr, 838,653 bytes per panic on average. No arm touches it. So a cap
  takes a panic from about 1.8 MB of log to about 0.87 MB, not to 33 KB. That
  copy is many lines, and each is under 256 KB here (longest 223,751 bytes).
- **Time:** the median panicking request took about 70 ms in every arm. A cap
  does not make a panic faster.
- **Roll-out:** compared with an uncapped `--baseline`, H marks 5 of the 7
  families `NEW` once: exactly the long-named ones, whose site text changes.
  Plain-handler sites match.

`results.txt` has the line for each run, and `runs/` has each run's triage
output and request timings.

## 🏁 Verdict

**Pursue, with rule H.** Every panic event is at most 32,974 bytes against the
65,536-byte line, and triage gives the control's 7 families and 7 sites in 3
of 3 runs. The simpler rules S and M fail, so neither should be built.

What this does not show: that a panic costs little log volume. That needs a
decision about the standard hook's stderr copy, which is separate.

## 💰 Cost to productionize

About half a day of work, in one PR. The apparatus is not a base for it.

| Stub | Line item |
| --- | --- |
| Cap in the panic hook | Cap in `LogReporter` only. Custom reporters and failure capsules keep the whole text, so nothing that reads `PanicInfo` changes. |
| Environment switch | Remove it. An app that wants the full text in its log registers its own reporter. |
| FNV-1a, unstudied | Pick a hash whose value is stable across builds and Rust versions, since `--baseline` compares two builds. `DefaultHasher` does not promise that. |
| JSON, release, Linux only | Tests for the pretty and compact formats, a dev build's `at file:line` lines, and non-ASCII symbols. |
| Triage read as is | Add the capped form as a case to `logs_triage/site.rs` tests, so writer and reader cannot drift. |
| Roll-out | A changelog note: long-named sites read `NEW` once. |

Gates: Nova or Bolt builds it, Snag checks it against real panics, and Folio
updates `error-reporting.md`. It adds no dependency, no config key and no
public API, and it stays inside the `reporting` feature.

## 🔬 Reproduce

```sh
D=docs/reports/2026-12-28-prospect-panic-backtrace-cap
git apply $D/apparatus.patch
cargo build --release -p hello --bin hello
cargo build --release -p autumn-cli --bin autumn
for r in 1 2 3; do for a in A S M H; do
  $D/run-arm.sh target/release/hello /tmp/assay $a $r 1811$r
done; done
python3 $D/judge.py /tmp/assay target/release/autumn
git apply -R $D/apparatus.patch
```

The raw logs (about 40 MB per control run) are not committed.
