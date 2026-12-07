# tunnel-client: OpenSpoke spoke 側の reverse tunnel client (Rust 実装)
#
# Rust 1.88+ が必要 (2026-09-26 時点、依存の icu_* / idna_adapter が
# rustc 1.88+ を要求するようになったため)。tunnel-server と対称の対応。
FROM rust:1.90-bookworm AS build

RUN apt-get update && apt-get install -y --no-install-recommends \
      protobuf-compiler ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src

# 先に依存だけ解決してキャッシュ効率を上げる小細工はせず、
# 単純にソースをコピーしてビルドする (proto 生成 = build.rs → tonic-build)。
COPY Cargo.toml Cargo.lock build.rs ./
COPY proto/tunnel.proto ./proto/
COPY src ./src

# Cargo.lock は repo に commit 済みなので --locked で厳密に固定する
RUN cargo build --release --locked --bin tunnel-client

# distroless/cc-debian12 は glibc / libgcc を含む最小ランタイム。
# TLS は rustls + webpki-roots で完結するため system CA store は不要。
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/tunnel-client /tunnel-client
USER nonroot:nonroot
ENTRYPOINT ["/tunnel-client"]
