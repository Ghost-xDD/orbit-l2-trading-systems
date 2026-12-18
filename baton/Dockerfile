# syntax=docker/dockerfile:1
FROM rust:1-slim-bookworm AS builder
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev ca-certificates build-essential cmake \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo 'fn main(){}' > src/main.rs && echo '' > src/lib.rs \
    && cargo build --release --bin baton || true
COPY src ./src
COPY migrations ./migrations
RUN find src -exec touch {} + && cargo build --release --bin baton

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --shell /usr/sbin/nologin baton \
    && install -d -o baton -g baton /var/lib/baton
COPY --from=builder /build/target/release/baton /usr/local/bin/baton
ENV DATABASE_URL=sqlite:///var/lib/baton/baton.db
VOLUME ["/var/lib/baton"]
USER baton
EXPOSE 8085
ENTRYPOINT ["/usr/local/bin/baton"]
