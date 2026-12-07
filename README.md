# OpenSpoke

[![release](https://img.shields.io/badge/release-v4.0-blue)](CHANGELOG.md)
[![license](https://img.shields.io/badge/license-Apache--2.0-green)](LICENSE)

OpenSpoke は、Standalone Rancher Fleet を基盤とする hub-and-spoke 構成の
Kubernetes GitOps プラットフォームである。1 台のハブクラスタから複数の
スポーククラスタを統括し、マニフェストの配信・LLM / RAG ワークロードの
運用を一元管理する。

## 主な特徴

- **GitOps による一元管理** — Fleet がハブとスポークの全マニフェストを
  Git リポジトリから reconcile する。クラスタの追加・変更はすべて Git
  コミットで行う。
- **2 種類のスポーク** — Kubernetes スポークと application spoke
  (サイドカー構成) の 2 形態に対応する。
- **リバーストンネル** — スポークからハブへの接続を Rust 製の
  tunnel-server / tunnel-client が確立する。スポーク側に公開ホスト名は
  不要。
- **LLM / RAG 基盤** — Milvus (ベクターストア)、
  OpenSearch (全文検索・監査ログ)、Valkey (セッション)、Ollama
  (推論) をハブクラスタ上に構築する。
- **MCP エンドポイント** — SSE と Streamable HTTP (MCP 2025-03-26) を
  同一ポートで提供する。
- **インクラスタ CI** — `.openspoke/build.json` を読み取り、Kubernetes
  Job でコンテナイメージをビルドする。
- **脆弱性スキャン** — 動いているコンテナーイメージを Trivy で調べる
  検査を CronJob で実行する。
- **Keycloak SSO** — Keycloak + oauth2-proxy による認証を標準構成
  とする。

## 導入

ハブは `install.sh` で、任意の Kubernetes クラスター (RKE2、GKE、EKS、AKS、LKE) に
導入できる。

1. **前提条件を用意する** — Kubernetes クラスター、Cloudflare のドメインと API トークン、
   作業マシン (bash、kubectl、helm、git、curl、openssl、python3)。
   → [`docs/installation/prerequisites.md`](docs/installation/prerequisites.md)
2. **実行する** — `bash install.sh all`。ドメイン名、Cloudflare のトークン、
   クラスター名などは、最初に尋ねられる

Git サーバーとコンテナレジストリ (Gitea) はクラスターの中に立ち、イメージも
クラスターの中でビルドする。外からの接続は Cloudflare Tunnel で受けるので、
nginx-ingress、cert-manager、Docker、外部の Git サービスは要らない。
Anthropic API キーは、導入後に画面から設定する。
→ [`docs/installation/hub.md`](docs/installation/hub.md)

## スポークを足す

install.sh は、ハブのクラスター自身を 1 つ目のスポークとして入れる。
別のクラスターをスポークとして足すときは、次を参照。

→ [`docs/installation/spoke-kubernetes.md`](docs/installation/spoke-kubernetes.md)
→ [`docs/installation/reverse-tunnel.md`](docs/installation/reverse-tunnel.md)
→ [`docs/concepts/application-spoke.md`](docs/concepts/application-spoke.md)

## リポジトリ構造

```
openspoke/
├── install.sh            ハブのインストーラー
├── openspoke.conf.example  インストーラーの設定の見本
├── install/              インストーラーの雛形と補助の道具
├── hub/                  ハブクラスタ
│   ├── manifests/          Fleet で配信するバンドル
│   ├── manifests.static/   手動 apply するリソース (PVC, Secret 等)
│   └── source/             コンテナイメージのビルドコンテキスト
├── spoke/                スポーク
│   ├── kubernetes/         Kubernetes スポーク用テンプレート
│   └── images/             スポーク側コンテナイメージ
├── docs/                 ドキュメント
│   ├── concepts/           設計と概念の解説
│   ├── installation/       導入ガイド
│   └── operations/         運用手順
├── CHANGELOG.md          変更履歴
├── LICENSE               Apache License 2.0
└── NOTICE                第三者クレジット
```

## ドキュメント

### 概念 (`docs/concepts/`)

| ドキュメント | 内容 |
|-------------|------|
| [reverse-tunnel.md](docs/concepts/reverse-tunnel.md) | リバーストンネルの設計と動作 |
| [mcp-endpoints.md](docs/concepts/mcp-endpoints.md) | MCP エンドポイントの仕様 |
| [spawn.md](docs/concepts/spawn.md) | 非同期 LLM タスク (spawn) の枠組み |
| [knowledge-base.md](docs/concepts/knowledge-base.md) | OpenSearch 上の知識ベース |
| [chat.md](docs/concepts/chat.md) | チャットエンドポイント |
| [application-spoke.md](docs/concepts/application-spoke.md) | application spoke の構成 |

### 導入 (`docs/installation/`)

| ドキュメント | 内容 |
|-------------|------|
| [prerequisites.md](docs/installation/prerequisites.md) | 導入の前提条件 |
| [hub.md](docs/installation/hub.md) | install.sh によるハブの導入 |
| [spoke-kubernetes.md](docs/installation/spoke-kubernetes.md) | Kubernetes スポークの導入 |
| [reverse-tunnel.md](docs/installation/reverse-tunnel.md) | リバーストンネルの構成 |

### 運用 (`docs/operations/`)

| ドキュメント | 内容 |
|-------------|------|
| [fleet-polling-strategy.md](docs/operations/fleet-polling-strategy.md) | Fleet GitRepo のポーリング戦略 |
| [git-credentials.md](docs/operations/git-credentials.md) | Git クレデンシャルの管理 |
| [kubectl-centralization.md](docs/operations/kubectl-centralization.md) | 中央 kubectl によるスポーク操作 |
| [knowledge-base-migration.md](docs/operations/knowledge-base-migration.md) | 知識ベースの移行 |
| [milvus-stabilization.md](docs/operations/milvus-stabilization.md) | Milvus の安定運用 |
| [security-scanning.md](docs/operations/security-scanning.md) | 脆弱性スキャン |
| [user-acl.md](docs/operations/user-acl.md) | ユーザー ACL の管理 |

## ライセンス

Apache License 2.0。本文は [`LICENSE`](LICENSE)、第三者クレジットは
[`NOTICE`](NOTICE) に記載する。
