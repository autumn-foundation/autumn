# ⛏️ Prospect: does trimming unused default features shrink an Autumn app's release binary by ≥ 20%? (undetermined: −16.9% vs 20% line)

## 🎯 Question

**Falsifiable:** on `examples/hello` (trunk-dev `a08fb95`), does building
against `autumn-web` with `default-features = false` and only the web stack
the scaffold wires (arm **B**: `maud`, `htmx`, `tailwind`, `db`, `postgres`,
`flash`, `error-reporting`) cut the stripped release binary by at least 20%
against the same app with all 39 default features (arm **A**, control)?

**Decision fed:** whether the default `autumn new` web scaffold should emit
`default-features = false` with a short list, as `--api` and `--daemon`
already do, or whether `autumn-web`'s default list should shrink, on
shipped-size grounds. **Decider:** Mark (standing rule: keep core lean).

## ⚖️ Pre-registration

`docs/reports/assay-prereg/2026-12-14-scaffold-feature-trim-binary-size-prereg.md`,
commit `c014aee` (2026-12-14 09:10:42 UTC), pushed before the first build.
The first measurement build started at 09:10:57 UTC.

- Pursue: size(B) ≤ 0.80 × size(A). Kill: size(B) > 0.90 × size(A).
  Undetermined in between. Stripped binary (`strip --strip-all`).
- One build per arm, sizes being deterministic; A rebuilt to check that.
- Every arm must also serve `GET /hello` with 200.
- Only number known beforehand: hello's release binary is about 45 MB (perf
  notes, 2026-12-08).

## 🔍 Prior art

- ADR 0027 (`docs/adr/0027-compile-gate-features.md`) gated sixteen modules
  for build time and measured LLVM IR (`psl` = 12% of `autumn-web` IR). It
  never measured binary size; it says only "a default build does not change".
- No issue or PR measures binary size by feature (issue and PR search for
  "binary size": unrelated hits only).
- So the open question was whether `--gc-sections` already drops what hello
  never calls. It does not drop all of it, but most of the binary is not in
  the trimmable features.

## 🧪 Apparatus

Three scratch workspaces under `/tmp/assay/{a,b,c}`, each a copy of
`examples/hello/src/main.rs`, a path dependency on this checkout's
`crates/autumn-web`, and a copy of the repo's `Cargo.lock` (cargo pruned the
unused entries, it did not re-resolve versions). One shared
`CARGO_TARGET_DIR`, `cargo build --release`. Separate workspaces, so features
never unify between arms. Archived in
`docs/reports/2026-12-14-prospect-scaffold-feature-trim/`: `build.sh`, the
three arm manifests, `results.txt`, `attr.py` (symbol attribution), and its
two outputs.

**Stubs list (what the measurement does not cover):**

1. hello, not a real scaffold. The generated web app also depends on
   `maud` directly and on `diesel_migrations`, and has repositories, a
   layout, and migrations. Its code is the same in A and B, so a larger app
   makes the same absolute cut a smaller share.
2. Cargo's default release profile only (no LTO, 16 codegen units). An app
   with `lto = true` would show different absolute numbers.
3. One target, x86_64-unknown-linux-gnu, glibc. No Windows or macOS sizes.
4. Serve check ran with `AUTUMN_PROFILE=dev` and a generated signing secret
   (the prod profile refuses to boot without `AUTUMN_SECURITY__SIGNING_SECRET`
   in all arms; that is a config requirement, not a feature effect).
5. Build wall times are single runs with a shared, partly warm target dir.
   They are not comparable between arms and carry no verdict.
6. Symbol attribution groups `nm -C` text symbols by first path segment.
   C symbols (bundled libpq, ring, and so on) land in `?`. Inlined code is
   charged to the caller.

## 📊 Assay

Every build under the registered conditions (`results.txt`):

| Arm | Features | As built (bytes) | Stripped (bytes) | Stripped vs A | `.text` |
| --- | --- | ---: | ---: | ---: | ---: |
| A1 | default (39) | 45,603,968 | 34,022,376 | 1.000 | 23,161,047 |
| B1 | scaffold web stack (7) | 37,846,104 | 28,276,224 | **0.831** | 18,988,039 |
| C1 | no DB (4), reference | 22,063,416 | 16,317,328 | 0.480 | 10,332,791 |
| A2 | default, cached relink | 45,603,968 | 34,022,376 | 1.000 | |
| A3 | default, `autumn-web` and hello cleaned and rebuilt | 45,603,968 | 34,022,376 | 1.000 | |

A3's stripped binary has the same SHA-256 prefix as A1 (`5c5680cbd0e1a01f`),
so the size repeats byte for byte. All three arms answered
`GET /hello` → `200 Hello, Autumn!`.

**Where the 5.7 MB A − B goes** (text symbols, `symbols-a-minus-b.txt`, top
entries): `autumn_web` 1.06 MB (`capsule` 295 KB from `reporting`,
`http_client` 134 KB, `cluster` 90 KB, `alerts` 50 KB, and smaller slices of
`job`, `actuator`, `aeo`, `app`), `reqwest` 133 KB, the JWT and push crypto
stack (`crypto_bigint` 266 KB, `rsa` 86 KB, `jsonwebtoken` 80 KB, `primeorder`
43 KB, `rfc6979` 17 KB), plus monomorphized `core`/`alloc`/`tokio`/`h2` code
those modules instantiate. The trimmed features are reachable from boot:
`--gc-sections` keeps them because `AppBuilder` wires each subsystem in.

**Where B's remaining size goes** (`symbols-b-minus-c.txt`): the database
stack alone is 12.0 MB stripped (B − C, 42% of B): `?` 3.9 MB (C and unattributed
symbols; the bundled libpq is among them, not split out), `rustls` 404 KB, `diesel` 334 KB, `tokio_postgres` 238 KB,
`diesel_async` 212 KB, `deadpool` 142 KB, and 951 KB of `autumn_web` modules
that `db` turns on. The scaffold needs `db`, so that cost stays.

**Worst case for the idea:** hello is the smallest app there is, so 16.9% is
the largest share this cut can reach. A real app adds its own code to both
arms; the cut stays about 5.7 MB while the binary grows.

## 🏁 Verdict

**Undetermined: −16.9% vs the 20% pursue line** (and above the 10% kill
line). Trimming hello to the scaffold's web stack removes 5.7 MB of a 34.0 MB
stripped binary. The riskiest assumption (the linker already drops unused
features) is false, but the size the features carry is below the line, and
on any real app the share will be smaller than on hello.

Re-charter or shelf, not more digging on this question:

- **Shelf, with trigger.** Re-run this assay (the archived `build.sh` takes
  under 10 minutes for all three arms) when the default list grows by five
  or more features, or before a 1.0 decision on the default list. A size
  case for a scaffold change does not exist today.
- If the scaffold feature list is changed, the case for it is build time
  (ADR 0027) and the lean-core rule, not shipped size.

**Observation outside the registered question (no verdict attached):** the
binary cargo writes is 45.6 MB, and `strip --strip-all` takes it to 34.0 MB
in every arm (−25.4% on A, −25.3% on B, −26.0% on C). Cargo's default release
profile strips debug info but keeps the symbol table. That cut needs no
feature change: `strip = "symbols"` under `[profile.release]` in the
scaffold's `Cargo.toml.tmpl` would get it. The cost is panic backtraces
without function names in release builds, which is a product call, and was
not measured here. It would need its own pre-registered question (for
example, whether release panics and the failure-capture `capsule` still
report usable frames with symbols stripped) before anyone opens that PR.

## 🔬 Reproduce

```sh
S=/tmp/assay; R=$PWD   # repo root at trunk-dev a08fb95 or later
D=$R/docs/reports/2026-12-14-prospect-scaffold-feature-trim
for arm in a b c; do
  mkdir -p $S/$arm/src
  cp $R/examples/hello/src/main.rs $S/$arm/src/
  cp $R/Cargo.lock $S/$arm/
  sed "s#../../crates/autumn-web#$R/crates/autumn-web#" $D/arm-$arm.Cargo.toml > $S/$arm/Cargo.toml
done
cp $D/build.sh $S/ && cd $S
./build.sh a A1 && ./build.sh b B1 && ./build.sh c C1
(cd a && CARGO_TARGET_DIR=$S/target cargo clean --release -p autumn-web -p hello) && ./build.sh a A3
cat results.txt
python3 -I $D/attr.py A1.bin B1.bin   # A − B by crate and module
python3 -I $D/attr.py B1.bin C1.bin   # B − C
```

Toolchain: `rustc 1.97.0 (2d8144b78 2026-07-07)`, 4 vCPU cloud box, 15 GB RAM.
