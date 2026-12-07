# スポーク導入ガイド (Kubernetes テンプレート)

OpenSpoke の **Kubernetes スポーク**を導入する手順。downstream クラスタ
上に軽量な RAG カーネルと MCP サーバを配置し、任意で node-shell デーモン
を追加する。マニフェストは `spoke/kubernetes/template/` 配下に格納する。

## 前提条件

- Kubernetes クラスタ (v1.28 以上) と `kubectl` コンテキストの設定
- クラスタからプル可能なコンテナレジストリ
- スポーククラスタからハブのカーネルサービスへの到達性
  (`spoke/kubernetes/template/rag-spoke/Deployments/` 配下の cloudflared
  Deployment 等で構成)
- ハブが導入済みで到達可能であること (`hub.md` 参照)

## Step 1 — Namespace の作成

```sh
kubectl apply -f spoke/kubernetes/template/rag-spoke/Namespace/
kubectl create namespace mcp
kubectl create namespace node-shell
```

## Step 2 — イメージのビルドとプッシュ

共有イメージを自環境のレジストリにリタグし、対応する Deployment の
`image:` フィールドを更新してから apply する。

| イメージ名 | 使用先 |
|------------|--------|
| `rag-backend-gpu:v1.0.3` | `spoke/kubernetes/template/kernel/Deployments/rag-backend-kernel.yaml` (3 箇所) |
| `rag-mcp-server:latest` | `spoke/kubernetes/template/mcp/Deployments/mcp-company.yaml` |
| `node-shell:latest` (任意) | `spoke/kubernetes/template/node-shell/DaemonSets/` |

## Step 3 — Secret の作成

リポジトリには実際のクレデンシャルは含まれない。Deployment が参照する
すべての Secret を apply 前に作成する。

### `rag-spoke` Namespace

```sh
# スポークカーネル用の Anthropic API キー
kubectl create secret generic anthropic-api-key \
  -n rag-spoke \
  --from-literal=api-key='sk-ant-api03-...'

# 任意: ハブからの知識ベース移行に使用するトークン。
# 省略した場合、Deployment の KNOWLEDGE_MIGRATE_TOKEN は未設定のままとなり
# (optional と記載)、移行ジョブは無効になる。
kubectl create secret generic knowledge-migrate-token \
  -n rag-spoke \
  --from-literal=token="$(openssl rand -hex 32)"

# Cloudflare Tunnel のクレデンシャル (別のトランスポートを使用する場合は不要)
kubectl create secret generic cloudflared-bundle \
  -n rag-spoke \
  --from-file=credentials.json=./credentials.json
```

### `mcp` Namespace

```sh
kubectl create secret generic mcp-api-key \
  -n mcp \
  --from-literal=api-key='<ハブ側の mcp-api-key と同じ値>'

kubectl create secret generic keycloak-client-secret \
  -n mcp \
  --from-literal=client-secret='<Keycloak のクライアントシークレット>'
```

### `node-shell` Namespace (node-shell を配置する場合のみ)

```sh
# ハブの MCP がスポークの node-shell エンドポイントに対して認証する際に
# 使用するベアラートークン。ハブ側の MCP 設定でも同じ値を使用する。
kubectl create secret generic node-shell-api-key \
  -n node-shell \
  --from-literal=api-key="$(openssl rand -hex 32)"
```

## Step 4 — 環境変数のカスタマイズ

マニフェスト内のプレースホルダを apply 前に自環境の値に差し替える。

### `spoke/kubernetes/template/mcp/Deployments/mcp-company.yaml`

| 環境変数 | プレースホルダ | 設定値 |
|----------|---------------|--------|
| `KEYCLOAK_URL` | `https://keycloak.example.com` | Keycloak の公開 URL |
| `KEYCLOAK_INTERNAL_URL` | `https://keycloak.example.com` | Keycloak の内部 URL |
| `BOOTSTRAP_ADMINS` | `admin` | 初期管理者の `preferred_username` (カンマ区切り) |

### `spoke/kubernetes/template/kernel/Deployments/rag-backend-kernel.yaml`

スポークカーネルからハブを呼び出す場合は `HUB_KERNEL_URL` を設定する。
既定ではスポークが自己完結型のカーネルとして動作する構成であり、
リファレンストポロジから変更する場合にのみ調整する。

## Step 5 — ハブへのスポーク登録

ハブ側のスポークレジストリは OpenSearch インデックス (`spoke_clusters`)
に格納する。ハブの MCP で `spoke_register` を呼び出し、以下のパラメータ
を指定する。

- `cluster_name`: スポークの一意な識別子
- `client_id`: スポークに割り当てた OIDC クライアント ID
  (`mcp/Deployments/` 内の Keycloak クライアントと一致させる)
- `service_url`: ハブからスポーク MCP に到達するための URL
  (Cloudflare Tunnel のホスト名で
  `mcp-company1.mcp.svc.cluster.local:8000` を指す構成が一般的)

登録を行わないと、ハブの `cluster_*` ツールがこのスポークにファンアウト
できない。

## Step 6 — マニフェストの apply

以下の順序で apply する。

```sh
# 1. rag-spoke Namespace のインフラ (Qdrant, OpenSearch, Memgraph, Valkey,
#    Cloudflared)
kubectl apply -R -f spoke/kubernetes/template/rag-spoke/PVC/
kubectl apply -R -f spoke/kubernetes/template/rag-spoke/Services/
kubectl apply -R -f spoke/kubernetes/template/rag-spoke/Deployments/

# 2. カーネル
kubectl apply -R -f spoke/kubernetes/template/kernel/

# 3. MCP サーバ
kubectl apply -R -f spoke/kubernetes/template/mcp/

# 4. node-shell (任意)
kubectl apply -R -f spoke/kubernetes/template/node-shell/
```

## Step 7 — 確認

```sh
kubectl get pods -n rag-spoke -w
kubectl get pods -n mcp -w
kubectl -n rag-spoke logs deploy/rag-backend-kernel -f
kubectl -n mcp logs deploy/mcp-company1 -f
```

ハブ側から、スポークがレジストリに登録されていること、および
`cluster_local_mcp_call` でスポークの MCP に到達できることを確認する。
