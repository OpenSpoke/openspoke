# syntax=docker/dockerfile:1
#  脆弱性検査 (namespace security の vuln-scanner) のイメージ。
#  Trivy はソースから組み立て、検査のスクリプト (ConfigMap vuln-scanner-script)
#  を動かす Python と一緒に入れる。スクリプト本体はイメージに入れない。

FROM golang:1.26-alpine AS trivy
ARG TRIVY_VERSION=v0.72.0
RUN apk add --no-cache git ca-certificates
WORKDIR /src
RUN git clone --depth 1 --branch "${TRIVY_VERSION}" https://github.com/aquasecurity/trivy.git .
RUN go mod download && \
    CGO_ENABLED=0 GOOS=linux GOEXPERIMENT=jsonv2 \
    go build \
      -ldflags="-s -w -X github.com/aquasecurity/trivy/pkg/version/app.ver=${TRIVY_VERSION#v}" \
      -o /out/trivy \
      ./cmd/trivy

FROM python:3.13-slim
RUN pip install --no-cache-dir \
      kubernetes==31.0.0 \
      minio==7.2.11 \
      requests==2.32.3
COPY --from=trivy /out/trivy /usr/local/bin/trivy
ENTRYPOINT ["/usr/bin/python3"]
