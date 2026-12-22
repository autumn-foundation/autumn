FROM rust:1.97-bookworm AS builder
WORKDIR /workspace
ENV LIBSQLITE3_SYS_USE_PKG_CONFIG=1

RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libsqlite3-dev \
    && rm -rf /var/lib/apt/lists/*

# The workspace root manifest resolves autumn-web's `workspace = true` deps.
# Cargo reads every path dependency's manifest, optional ones included, so
# each crate autumn-web names by path is copied.
COPY Cargo.toml Cargo.lock /workspace/
COPY crates/autumn-web /workspace/crates/autumn-web
COPY crates/autumn-edge /workspace/crates/autumn-edge
COPY crates/autumn-constela /workspace/crates/autumn-constela
COPY crates/autumn-devtools-core /workspace/crates/autumn-devtools-core
COPY crates/autumn-macros /workspace/crates/autumn-macros
COPY crates/autumn-macros-model /workspace/crates/autumn-macros-model
COPY crates/autumn-macros-repository /workspace/crates/autumn-macros-repository
COPY crates/autumn-macros-support /workspace/crates/autumn-macros-support
COPY crates/autumn-rich-text /workspace/crates/autumn-rich-text
COPY crates/autumn-schema-core /workspace/crates/autumn-schema-core
COPY crates/autumn-ui /workspace/crates/autumn-ui

COPY benchmarks/runtime/autumn /workspace/benchmarks/runtime/autumn/

WORKDIR /workspace/benchmarks/runtime/autumn
# The app is its own workspace; start from the root lockfile so it builds
# against the same dependency versions the framework is tested with.
RUN cp /workspace/Cargo.lock Cargo.lock
RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl libpq5 libsqlite3-0 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=builder /workspace/benchmarks/runtime/autumn/target/release/bench-autumn /app/bench-autumn
# Only the config is read at runtime (migrations are embedded in the binary).
# Copying the whole app directory would ship the builder's target/ too.
COPY --from=builder /workspace/benchmarks/runtime/autumn/autumn.toml /app/bench-autumn-src/autumn.toml

ENV AUTUMN_MANIFEST_DIR=/app/bench-autumn-src
ENV AUTUMN_SERVER__HOST=0.0.0.0
ENV AUTUMN_SERVER__PORT=8080

EXPOSE 8080
HEALTHCHECK --interval=10s --timeout=5s --start-period=30s \
  CMD curl -sf http://localhost:8080/health || exit 1

CMD ["/app/bench-autumn"]
