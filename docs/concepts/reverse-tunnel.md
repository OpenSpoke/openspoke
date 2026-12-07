# リバーストンネル (spoke → hub)

v2.0 で導入。

## 背景

v1.0 では、各スポークが `cloudflared` 経由の個別トンネルでローカル MCP
エンドポイントをハブに公開していた。この方式には 3 つの問題がある。

1. スポークごとに公開ホスト名 (`spoke-XXXX.example.com`) が必要になる。
2. スポーク追加時に DNS とトンネルの事前設定が必要であり、自動化が困難。
3. トンネル障害が「特定のスポークに到達できない」として表面化し、
   ネットワーク障害とアプリケーション障害の切り分けが難しい。

v2.0 のリバーストンネルは接続方向を逆転する。各スポークがハブ側の
単一エンドポイント (`hub.example.com`) に対してアウトバウンドの gRPC
ストリームを開き、ハブはそのストリーム経由でスポークに到達する。

## 構成

```
+-----------------+                 hub.example.com                  +---------------+
|                 |    gRPC (443)                                    |               |
|  tunnel-client  | --------------------------> tunnel-server        |  mcp-company1 |
|   (rag-spoke)   |    Tunnel.Connect(stream)   (namespace mcp)      |  (rag-spoke)  |
|                 | <-------------------------- listens on           |               |
+-----------------+                              per-spoke ports     +-------^-------+
       ^                                         10001, 10002, ...           |
       | dial mcp-company1:8000 on request                                   |
       +---------------------------------------------------------------------+
                                    (via tunnel)
```

- スポークごとに `Tunnel.Connect(stream)` を 1 本確立する。
- ハブ内から `tunnel-server.mcp.svc.cluster.local:<スポーク固有ポート>`
  への TCP 接続は、既存のストリームを経由してスポーク側の MCP
  エンドポイントに透過的に転送される。
- ハブ側はスポークの IP アドレスやホスト名を知る必要がない。スポーク
  固有のリッスンポートと `spoke_id` の対応のみを管理する。

## プロトコル

`hub/source/tunnel-server/proto/tunnel.proto` (スポーク側にも同一の
コピーが存在する) で定義する。ワイヤーフォーマットは意図的に小さく
設計している。

- `HandshakeChallenge` (hub → spoke): 32 バイトの nonce + `issued_at`
- `HandshakeResponse` (spoke → hub): `spoke_id` + `signature`
- `OpenStream` (hub → spoke): 新しい仮想 TCP 接続を開く
- `Data` (双方向): `stream_id` をキーとするペイロードバイト列
- `CloseStream` (双方向): ハーフクローズまたはフルクローズ
- `Ping` / `Pong`: キープアライブおよび RTT 計測 (将来)

仮想 TCP 接続はすべてハブ側が割り当てる `stream_id` で識別する。

## HTTP プロキシモード (v3.0)

v3.0 で、既存のトンネルに 2 つ目のモードを追加した。同一の
`Tunnel.Connect(stream)` を共有する。スポーク側から発信する HTTP
プロキシであり、スポークからハブカーネルのエンドポイントをローカルの
ように呼び出せる。これは [application spoke](application-spoke.md)
のトランスポートとして使用する。application spoke の目的は、スポーク
クラスタ上にハブ側の基盤を配置せずにハブの AI 機能を利用すること
である。

フィールド番号 40 に 2 つの新しいフレームを追加した (追加的な変更
であり、古い `tunnel-server` / `tunnel-client` のビルドはこれらを
無視する。既存の 6 種類のフレームは変更なく動作する)。

- `HttpRequest` (spoke → hub): `method`、`path`、`headers`、`body`
- `HttpResponse` (hub → spoke): `status`、`headers`、`body`、`error`

双方向で stream id を割り当てるため、スポーク側は `int64` の上半分
(`>= 2^63`) から id を採番する。これにより、v3.0 以前の TCP フレーム
で使用するハブ側割り当ての id と衝突することはない。ハンドシェイクは
変更なし。最初の `HandshakeResponse` がストリーム全体にわたって
スポークの身元を証明する。

ハブ側のプロキシ制御は `tunnel-server` が行う。`HttpRequest` を受信
すると、`spoke_clusters` 上の呼び出し元の `kind` (`cluster`、
`application`、`native`) を参照し、`kind: application` に対しては
パスのアローリストを適用する。許可するパスは `/core/chat/*`、
`/core/orchestrate`、`/core/embedding/*`、`/core/vectorstore/*`、
`/core/graph/run`、`/core/handoff/*` であり、クラスタ管理パス
(`/core/k8s/*`、`/core/cluster/*`、`/core/fleet_state/*`、
`/core/spoke/*`、`/core/spawn/*`) は `HttpResponse{status=403}` で
拒否する。`kind: cluster` は全パスへのアクセスを許可する。

メトリクスは `tunnel-server:9090` で
`openspoke_tunnel_application_requests_total{spoke_id, path, status}`
および
`openspoke_tunnel_application_request_duration_seconds{spoke_id, path}`
として公開する。

## 認証 (フェーズ 1 とフェーズ 3)

- **フェーズ 1 (v2.0)**: `signature` は事前共有トークンの生バイト列
  である。`TUNNEL_SPOKES` に登録されたスポークごとの静的レジストリと
  照合する。鍵管理の仕組みが整う前にトンネルを導入可能にするため、
  意図的に最小限の設計としている。
- **フェーズ 3 (予定)**: `signature` は
  `Ed25519(nonce || spoke_id || issued_at)` とする。ハブはスポークの
  登録済み公開鍵で署名を検証し、再利用された nonce を拒否する。
  スポークの鍵ローテーションは、スポーク側の Secret 更新とハブ側の
  公開鍵更新で行う。

## 使い分け (v1 の個別トンネルとの比較)

リバーストンネルが適する場合:

- スポークが NAT やプライベートネットワークの背後にあり、アウトバウンド
  接続が可能な場合。
- スポークの追加を Secret 1 本 + Fleet target の更新のみで完了させたい
  場合。
- スポークごとのトラフィックとエラーレートを 1 箇所で監視したい場合
  (`tunnel-server:9090` の Prometheus スクレイプ)。

v1 の `cloudflared` 方式が適する場合:

- スポークの公開ホスト名を別の用途 (ブラウザアクセス、CI からの
  スポークへの接続等) でも使用している場合。
- スポークのアウトバウンド接続がインバウンドより制限されている場合。

2 つの方式は共存可能である。両方を同時に動作させても問題はない。

## 関連ファイル

- ハブ側: `hub/manifests/tunnel-server/`、`hub/source/tunnel-server/`
- スポーク側: `spoke/kubernetes/template/tunnel-client/`、
  `spoke/images/tunnel-client/`
- 導入手順: [`docs/installation/reverse-tunnel.md`](../installation/reverse-tunnel.md)
