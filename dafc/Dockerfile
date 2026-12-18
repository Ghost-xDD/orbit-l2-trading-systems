# syntax=docker/dockerfile:1
FROM rust:1-slim-bookworm AS builder
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src && echo 'fn main(){}' > src/main.rs && echo '' > src/lib.rs \
    && cargo build --release --bin dafc-hopper || true
COPY src ./src
COPY migrations ./migrations
RUN find src -exec touch {} + && cargo build --release --bin dafc-hopper

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --shell /usr/sbin/nologin dafc \
    && install -d -o dafc -g dafc /var/lib/dafc-hopper
COPY --from=builder /build/target/release/dafc-hopper /usr/local/bin/dafc-hopper
ENV DATABASE_URL=sqlite:///var/lib/dafc-hopper/dafc.db
VOLUME ["/var/lib/dafc-hopper"]
USER dafc
EXPOSE 8082
ENTRYPOINT ["/usr/local/bin/dafc-hopper"]
