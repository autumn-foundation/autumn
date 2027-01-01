//! The log cost of a request in production: the `request` and `db.connection`
//! spans and the access-log line inside them, through the JSON subscriber that
//! `telemetry::init` installs.
//!
//! No other bench installs a subscriber, and the runtime benchmark logs at
//! `warn`, so neither sees this cost.
//!
//! The lines go to stdout, each with its own `write`, because no server runs
//! here. The results go to stderr.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench log_lines
//! BIN=$(find target/release/deps -maxdepth 1 -name "log_lines-*" -type f ! -name "*.d")
//! valgrind --tool=callgrind "$BIN" --iterations 1000 > /dev/null
//! ```

use autumn_web::config::{LogConfig, LogFormat, TelemetryConfig};

fn request(number: u64) {
    let request_id = "558f0e9e-397d-4e34-9ce2-3e5ad660147a";
    let request = tracing::info_span!(
        "request",
        request_id = tracing::field::display(request_id),
        user_id = tracing::field::Empty,
        tenant_id = tracing::field::Empty,
    );
    let _request = request.enter();
    {
        let _connection = tracing::info_span!(
            "db.connection",
            db.pool = "primary",
            db.shard = tracing::field::Empty,
            db.system = "postgresql",
            otel.kind = "client",
        )
        .entered();
    }
    tracing::info!(
        target: "autumn::access",
        method = "GET",
        route = "/api/posts/{id}",
        status = 200_u16,
        duration_ms = 1.25,
        request_id,
        number,
        "request served"
    );
}

fn main() {
    let mut iterations = 1_000;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--iterations" {
            iterations = args
                .next()
                .and_then(|n| n.parse().ok())
                .expect("--iterations takes a number");
        }
    }

    let log = LogConfig {
        format: LogFormat::Json,
        ..LogConfig::default()
    };
    let _guard = autumn_web::telemetry::init(&log, &TelemetryConfig::default(), Some("prod"))
        .expect("the subscriber installs");
    for number in 0..50 {
        request(number);
    }
    for number in 0..iterations {
        request(number);
    }
    eprintln!("log_lines: {iterations} requests");
}
