# 導入: リバーストンネル

ハブに `tunnel-server` を、各スポークに `tunnel-client` を配置し、
スポークごとに 1 本のアウトバウンド gRPC ストリームでハブからスポークの
MCP エンドポイントに到達できるようにする。

構成の全体像は
[`docs/concepts/reverse-tunnel.md`](../concepts/reverse-tunnel.md)
を先に参照。

## 1. イメージのビルド (またはプル)

マニフェスト内の既定の `image:` フィールドは
`ghcr.io/openspoke/openspoke-tunnel-{server,client}:v0.1.0` を参照する。
apply 前に自環境のレジストリに差し替える。

```sh
export REGISTRY=ghcr.io/YOUR-ORG    # または自環境のプライベートレジストリ

# ハブ側
docker build -t $REGISTRY/openspoke-tunnel-server:v0.1.0 hub/source/tunnel-server
docker push $REGISTRY/openspoke-tunnel-server:v0.1.0

# スポーク側
docker build -t $REGISTRY/openspoke-tunnel-client:v0.1.0 spoke/images/tunnel-client
docker push $REGISTRY/openspoke-tunnel-client:v0.1.0
```

ビルド後、以下のマニフェストのイメージ参照を更新する。

- `hub/manifests/tunnel-server/Deployments/tunnel-server.yaml`
- `spoke/kubernetes/template/tunnel-client/Deployments/tunnel-client.yaml`

## 2. スポーク固有のリッスンポートとトークンの決定

スポークごとにハブ側の内部 TCP ポートを 1 つ割り当てる。サンプル
マニフェストでは `spoke-1`、`spoke-2`、`spoke-3` に対して `10001`、
`10002`、`10003` を予約している。スポークが 3 台を超える場合は
Deployment と Service の `ports:` リストを拡張する。

スポークごとに 32 バイト以上のランダムトークンを発行する。

```sh
SPOKE1_TOKEN=$(head -c 32 /dev/urandom | base64)
SPOKE2_TOKEN=$(head -c 32 /dev/urandom | base64)
```

## 3. ハブ側の Secret 作成

```sh
kubectl -n mcp create secret generic tunnel-server-spokes \
  --from-literal=spokes="spoke-1:10001:${SPOKE1_TOKEN},spoke-2:10002:${SPOKE2_TOKEN}"
```

フォーマット:
`<spoke_id>:<ハブ側リッスンポート>:<事前共有トークン>[,<spoke_id>:<ポート>:<トークン>...]`

各エントリは Deployment の `containerPort` および Service の `port` と
一致させる。

## 4. ハブ側マニフェストの apply

`hub/manifests/tunnel-server/` を Fleet の GitRepo として登録するか、
初回の動作確認であれば直接 apply する。

```sh
kubectl apply -f hub/manifests/tunnel-server/Deployments/tunnel-server.yaml
kubectl apply -f hub/manifests/tunnel-server/Services/tunnel-server.yaml
kubectl apply -f hub/manifests/tunnel-server/Ingress/tunnel-server-ingress.yaml
```

Pod が Ready になり、Ingress が gRPC を受け付けていることをログで確認する
(`kubectl -n mcp logs deploy/tunnel-server`)。
`"tunnel-server ready" ... spokes=N` が表示される。

## 5. スポーク側の Secret 作成 (スポークごと)

各スポーククラスタで実行する。

```sh
kubectl -n rag-spoke create secret generic tunnel-client-secret \
  --from-literal=spoke_id=spoke-1 \
  --from-literal=token="${SPOKE1_TOKEN}"
```

`spoke_id` と `token` はハブ側の `tunnel-server-spokes` Secret 内の
エントリと一致させる。

## 6. スポーク側マニフェストの apply

`spoke/kubernetes/template/tunnel-client/` を Fleet のファンアウト
ターゲットに含める。ConfigMap (`tunnel-client-config`) は全スポークで
共通であり、異なるのは Secret のみ。

初回テストとして 1 台のスポークで実行する場合:

```sh
kubectl apply -f spoke/kubernetes/template/tunnel-client/ConfigMaps/tunnel-client-config.yaml
kubectl apply -f spoke/kubernetes/template/tunnel-client/Deployments/tunnel-client.yaml
```

## 7. トンネルの検証

ハブ側で tunnel-server のログを確認する。接続したスポークは
`"spoke connected" spoke_id=spoke-1 port=10001` と出力される。

ハブ内の任意の Pod からトンネル経由でスポークの MCP エンドポイントに
接続する。

```sh
kubectl -n mcp exec -it deploy/mcp-company1 -- \
  curl -sv http://tunnel-server:10001/sse
```

スポーク側の MCP サーバから 200 レスポンスが返る。

Prometheus メトリクスは `tunnel-server:9090/metrics` で公開する。

- `openspoke_tunnel_connected_spokes`
- `openspoke_tunnel_streams_open{spoke_id}`
- `openspoke_tunnel_bytes_sent_total{spoke_id}`
- `openspoke_tunnel_bytes_recv_total{spoke_id}`
- `openspoke_tunnel_handshake_failures_total{reason}`

## 8. cloudflared からの移行 (任意)

トンネルがエンドツーエンドで検証できたら、各スポークの v1
`cloudflared` Deployment を `replicas: 0` にするか、Fleet GitRepo から
削除する。
`spoke/kubernetes/template/rag-spoke/Deployments/cloudflared.yaml`
の先頭に記載の非推奨通知を参照。

## トークンのローテーション

1. トークンを再生成する (`head -c 32 /dev/urandom | base64`)。
2. ハブ側の Secret (`tunnel-server-spokes`) を新しいトークンで更新する。
3. `tunnel-server` を再起動する (`restarted-at` アノテーションの更新)。
   旧トークンで接続中のセッションは自然に切断されるまで維持される。
4. スポーク側の Secret (`tunnel-client-secret`) を更新し、Pod に反映
   させる (`restarted-at` アノテーションの更新)。

フェーズ 3 では Ed25519 鍵に置き換える予定。運用上の手順 (Secret の
入出力) は同じであるが、トークン漏洩時の影響範囲がハンドシェイク 1 回
に限定される。
