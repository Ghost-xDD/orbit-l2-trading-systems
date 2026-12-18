# sniper/Dockerfile
# syntax=docker/dockerfile:1
FROM rust:1-slim-bookworm AS builder
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo 'fn main(){}' > src/main.rs && echo '' > src/lib.rs \
    && cargo build --release --bin instant-sniper || true
COPY src ./src
COPY migrations ./migrations
RUN find src -exec touch {} + && cargo build --release --bin instant-sniper

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --shell /usr/sbin/nologin sniper \
    && install -d -o sniper -g sniper /var/lib/instant-sniper
COPY --from=builder /build/target/release/instant-sniper /usr/local/bin/instant-sniper
ENV DATABASE_URL=sqlite:///var/lib/instant-sniper/sniper.db
VOLUME ["/var/lib/instant-sniper"]
USER sniper
EXPOSE 8090
ENTRYPOINT ["/usr/local/bin/instant-sniper"]
