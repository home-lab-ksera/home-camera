FROM rust:1.100.1-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
# 依存だけを先にビルドし、レイヤーのキャッシュを効かせる。src や tests を変えても依存は再ビルドしない。
RUN set -eux; \
    mkdir -p src; \
    : > src/lib.rs; \
    echo 'fn main() {}' > src/main.rs; \
    cargo build --release --locked; \
    rm -rf src
COPY src ./src
COPY tests ./tests
# COPY は元の mtime を保つので、依存のビルドより古いと cargo が再ビルドしない。触ってからビルドする。
RUN find src tests -type f -exec touch {} +
RUN cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates ffmpeg && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/home-camera /usr/local/bin/home-camera
ENTRYPOINT ["/usr/local/bin/home-camera"]
