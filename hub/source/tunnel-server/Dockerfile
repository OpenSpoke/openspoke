# tunnel-server: OpenSpoke hub 側の reverse tunnel server (Rust 実装)
#
# Rust 1.88+ が必要 (2026-09-26 に reqwest 0.12 を追加した際、
# 依存の icu_* / idna_adapter が rustc 1.88+ を要求するようになったため)。
FROM rust:1.90-bookworm AS build

RUN apt-get update && apt-get install -y --no-install-recommends \
      protobuf-compiler ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src

COPY Cargo.toml Cargo.lock build.rs ./
COPY proto/tunnel.proto ./proto/
COPY src ./src

# Cargo.lock は repo に commit 済みなので --locked で厳密に固定する
RUN cargo build --release --locked --bin tunnel-server

# tunnel-server はクラスタ内平文なので TLS 不要だが、
# axum が hyper-util の tcp keepalive などで libc を叩くので
# distroless/static ではなく distroless/cc-debian12 を使う
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/tunnel-server /tunnel-server
USER nonroot:nonroot
ENTRYPOINT ["/tunnel-server"]
