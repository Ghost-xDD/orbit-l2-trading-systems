# pump/Dockerfile
# syntax=docker/dockerfile:1
FROM rust:1-slim-bookworm AS builder
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo 'fn main(){}' > src/main.rs && echo '' > src/lib.rs \
    && cargo build --release --bin dormant-pump || true
COPY src ./src
COPY migrations ./migrations
RUN find src -exec touch {} + && cargo build --release --bin dormant-pump

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --shell /usr/sbin/nologin pump \
    && install -d -o pump -g pump /var/lib/dormant-pump
COPY --from=builder /build/target/release/dormant-pump /usr/local/bin/dormant-pump
ENV DATABASE_URL=sqlite:///var/lib/dormant-pump/pump.db
VOLUME ["/var/lib/dormant-pump"]
USER pump
EXPOSE 8081
ENTRYPOINT ["/usr/local/bin/dormant-pump"]
