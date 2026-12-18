# syntax=docker/dockerfile:1

# ---- Builder ---------------------------------------------------------------
FROM rust:1-slim-bookworm AS builder
WORKDIR /build

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Cache dependency compilation separately from source changes.
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src/bin \
    && echo "fn main() {}" > src/main.rs \
    && echo "" > src/lib.rs \
    && cargo build --release --bin radar-core || true

COPY migrations ./migrations
COPY src ./src
# `COPY` preserves original mtimes, which can be *older* than the dummy
# main.rs/lib.rs written above (their mtime is container-clock "now" at the
# warm-up step). Cargo's staleness check is mtime-based, so without this it
# can decide the real lib.rs is unchanged and link main.rs against the
# stale (empty) lib target instead of recompiling it. Touch everything to
# force a real rebuild now that the actual source is in place.
RUN find src -exec touch {} + && cargo build --release --bin radar-core --bin resim_plan

# ---- Runtime ----------------------------------------------------------------
FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --shell /usr/sbin/nologin radar

COPY --from=builder /build/target/release/radar-core /usr/local/bin/radar-core
COPY --from=builder /build/target/release/resim_plan /usr/local/bin/resim_plan

USER radar
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/radar-core"]
