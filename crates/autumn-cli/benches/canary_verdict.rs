//! `autumn canary verdict` over two JSON application logs, so the cost of
//! reading one log line can be profiled.
//!
//! The workload is the one the canary guide describes: an operator saves the
//! logs of the stable and the canary replica and asks for a verdict on
//! latency, `5xx` answers and warnings (`--errors --log-families`). A log of
//! a day holds millions of lines and the command reads every one.
//!
//! The logs are written the way the framework's JSON format writes them. Of
//! each 100 lines, about 90 are access-log records (six routes, a long-tailed
//! latency, one `500` in 200), 8 are other `INFO` events and 2 are `WARN` or
//! `ERROR` events of requests. Both logs draw from the same distribution, so
//! the verdict passes.
//!
//! The bench writes the logs, then replaces itself with the real `autumn`
//! binary (`exec`), so nothing of the bench is in the profile. Valgrind
//! needs `--trace-children=yes` to follow the `exec`.
//!
//! ```sh
//! cargo build --release -p autumn-cli --bench canary_verdict
//! BIN=$(find target/release/deps -maxdepth 1 -name "canary_verdict-*" -type f ! -name "*.d")
//!
//! # Instruction profile, marginal per log line (two runs, subtracted).
//! valgrind --tool=callgrind --trace-children=yes --callgrind-out-file=cg0.out "$BIN" --lines 0
//! valgrind --tool=callgrind --trace-children=yes --callgrind-out-file=cg.out  "$BIN" --lines 20000
//! ```
//!
//! `--lines N` adds N lines, half to each log, to a fixed 1,000 per log.
//! `--command` picks another command that reads the same log: `by-route`
//! (`canary verdict --by-route --errors`), `watch` (`canary watch`) or
//! `triage` (`logs triage`, on the canary's log alone).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

const BASE_LINES: u64 = 1_000;

/// Method, route and median latency in milliseconds.
const ROUTES: [(&str, &str, f64); 6] = [
    ("GET", "/", 1.8),
    ("GET", "/products", 6.5),
    ("GET", "/products/{id}", 4.2),
    ("GET", "/cart", 3.1),
    ("POST", "/cart/items", 9.4),
    ("POST", "/checkout", 38.0),
];

/// A `SplitMix64` generator: the same seed writes the same log.
struct Rng(u64);

impl Rng {
    const fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    const fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// A uniform value in `(0, 1]`.
    #[allow(clippy::cast_precision_loss, reason = "20 bits fit an f64")]
    fn unit(&mut self) -> f64 {
        (self.below(1 << 20) + 1) as f64 / f64::from(1 << 20)
    }

    fn request_id(&mut self) -> String {
        let (a, b) = (self.next(), self.next());
        format!(
            "{:08x}-{:04x}-4{:03x}-a{:03x}-{:012x}",
            a >> 32,
            (a >> 16) & 0xffff,
            a & 0xfff,
            b >> 52,
            b & 0xffff_ffff_ffff
        )
    }
}

fn index(n: u64) -> usize {
    usize::try_from(n).expect("a small index")
}

/// One application log of `lines` events, 20 per second.
fn log(seed: u64, lines: u64) -> String {
    let mut rng = Rng(seed);
    let mut out = String::new();
    for line in 0..lines {
        let (second, micros) = (line / 20, (line % 20) * 50_000 + rng.below(50_000));
        let stamp = format!(
            "2026-12-16T{:02}:{:02}:{:02}.{micros:06}Z",
            (second / 3600) % 24,
            (second / 60) % 60,
            second % 60
        );
        let id = rng.request_id();
        let in_span = format!(
            r#""span":{{"request_id":"{id}","name":"request"}},"spans":[{{"request_id":"{id}","name":"request"}}]"#
        );
        let written = match rng.below(100) {
            0..90 => {
                let (method, route, median) = ROUTES[index(rng.below(6))];
                let ms = median * (1.0 - rng.unit().ln()).powi(2);
                let status = if rng.below(200) == 0 { 500 } else { 200 };
                writeln!(
                    out,
                    r#"{{"timestamp":"{stamp}","level":"INFO","fields":{{"message":"request served","method":"{method}","route":"{route}","status":{status},"duration_ms":{ms:.6},"request_id":"{id}"}},"target":"autumn::access",{in_span}}}"#
                )
            }
            90..98 => writeln!(
                out,
                r#"{{"timestamp":"{stamp}","level":"INFO","fields":{{"message":"job finished","job":"send_receipt","job_id":{},"attempt":1,"queue":"default"}},"target":"autumn_web::job"}}"#,
                rng.below(1 << 30)
            ),
            98 => writeln!(
                out,
                r#"{{"timestamp":"{stamp}","level":"WARN","fields":{{"message":"slow query: {} ms for SELECT products.id, products.name FROM products","rows":{}}},"target":"autumn_web::db",{in_span}}}"#,
                200 + rng.below(900),
                rng.below(500)
            ),
            _ => writeln!(
                out,
                r#"{{"timestamp":"{stamp}","level":"ERROR","fields":{{"message":"payment provider refused order {}","error":"card_declined"}},"target":"shop::checkout",{in_span}}}"#,
                rng.below(1 << 20)
            ),
        };
        written.expect("writing to a string cannot fail");
    }
    out
}

fn write(dir: &Path, name: &str, seed: u64, lines: u64) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, log(seed, lines)).expect("write the log");
    path
}

/// The value after `name` on the command line.
fn option(name: &str) -> Option<String> {
    std::env::args().skip_while(|arg| arg != name).nth(1)
}

/// Replaces this process with `command`.
#[cfg(unix)]
fn replace_with(mut command: Command) -> ! {
    use std::os::unix::process::CommandExt as _;
    panic!("cannot run the autumn binary: {}", command.exec())
}

/// Runs `command` as a child, where there is no `exec`.
#[cfg(not(unix))]
fn replace_with(mut command: Command) -> ! {
    let status = command.status().expect("run the autumn binary");
    std::process::exit(status.code().unwrap_or(1))
}

fn main() {
    let lines: u64 = option("--lines").map_or(0, |n| n.parse().expect("--lines takes a number"));
    let per_log = BASE_LINES + lines / 2;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let stable = write(dir, "canary_verdict_stable.log", 1, per_log);
    let canary = write(dir, "canary_verdict_canary.log", 2, per_log);

    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    let selected = option("--command").unwrap_or_else(|| "verdict".to_owned());
    if selected == "triage" {
        command.args(["logs", "triage", "--log"]).arg(&canary);
        replace_with(command);
    }
    match selected.as_str() {
        "verdict" => command.args(["canary", "verdict", "--errors", "--log-families"]),
        "by-route" => command.args(["canary", "verdict", "--errors", "--by-route"]),
        "watch" => command.args(["canary", "watch"]),
        other => panic!("unknown --command {other}"),
    };
    command
        .arg("--baseline")
        .arg(&stable)
        .arg("--candidate")
        .arg(&canary);
    replace_with(command)
}
