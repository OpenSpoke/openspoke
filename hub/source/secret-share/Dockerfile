# secret-share: OpenSpoke の秘密分散サービス (窓口役 / 保管役の共通イメージ)
FROM rust:1.90-bookworm AS build

WORKDIR /src
COPY Cargo.toml ./
# Cargo.lock は初回ビルドで生成される。生成後に repo へ commit し、--locked に切り替える
COPY Cargo.lock* ./
COPY src ./src

RUN cargo test --release && cargo build --release --bin secret-share

FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /src/target/release/secret-share /secret-share
USER nonroot:nonroot
ENTRYPOINT ["/secret-share"]
