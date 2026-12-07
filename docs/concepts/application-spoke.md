# application spoke

v3.0 で追加。

v3.0 以前の「スポーク」は、ハブに登録された Kubernetes クラスタであり、
クラスタスポーク一式 (スポーク固有のデータストア、カーネル、MCP
サーバ、`node-shell` DaemonSet、tunnel-client) を動作させるものを
指していた。この構成は、顧客環境やステージングクラスタ、検証用
クラスタなど環境全体を運用する場合に適するが、アプリケーションが
ハブの AI 機能 (エンベディング、知識ベース、LLM ルーティング) のみを
利用したい場合には過剰である。

**application spoke** は、より軽量な第 2 のスポーク形態である。
アプリケーション 1 つに対し application spoke 1 つを配置する。
`tunnel-client` と `kernel-proxy` サイドカーの 2 コンテナで構成し、
アプリケーション自身の Namespace にデプロイする。クラスタスポークの
データストア、スポークカーネル、スポーク MCP、`node-shell` 等の
Kubernetes 特権コンポーネントは含まない。アプリケーションコードは
`http://kernel-proxy:8080/core/...` にリクエストを送信すると、
サイドカーがクラスタスポークと同じリバーストンネル経由でハブに転送
する。

クラスタスポークと application spoke は同一の Kubernetes クラスタ
上に共存できる。異なるアプリケーション用の複数の application spoke
を並行して配置することも可能。

## `kind` フィールド

OpenSearch の `spoke_clusters` インデックスの各スポークドキュメントに
`kind` フィールドを持つ。

- `kind: cluster` — クラスタスポーク一式を動作させる Kubernetes
  クラスタ。v3.0 以前からの既定値であり、既存エントリにはバック
  フィルする。
- `kind: application` — アプリケーション単位のサイドカー構成。
  `SPOKE_ID` は `app-` プレフィクスを必須とする (例: `app-example`)。

トポロジ画面では 2 種類を**図形**で区別する。クラスタスポークは円、
application spoke はダイヤモンド (正方形を 45° 回転) で表示する。

MCP ツール `spoke_register` と `spoke_update` は `kind` パラメータを
受け付ける。`spoke_register` でパラメータを省略した場合は `cluster`
が既定値となる。`kind` フィールドを持たない v3.0 以前のドキュメント
は、すべてのダウンストリーム処理 (トポロジ画面、ACL チェック、
下記のパスアローリスト) で `cluster` として扱う。

## 認可

ハブは application spoke が呼び出せるエンドポイントを制限する。
`tunnel-server` はリクエストごとに呼び出し元の `kind` を参照し、
`application` に対してはパスのアローリストを適用する。

`kind: application` で許可するパス:

- `/core/chat/*`
- `/core/orchestrate`
- `/core/embedding/*`
- `/core/vectorstore/*`
- `/core/graph/run`
- `/core/handoff/*` (知識ベースの読み書き)

`kind: application` で拒否するパス (403):

- `/core/k8s/*`
- `/core/cluster/*`
- `/core/fleet_state/*`
- `/core/spoke/*`
- `/core/spawn/*`
- その他のクラスタ管理エンドポイント

クラスタスポークは全パスへのアクセスを維持する。

## ワイヤーフォーマット

トンネルプロトコルは、既存の TCP トンネリングフレームと同じ gRPC
ストリーム上で application spoke のトラフィックを転送する。
フィールド番号 40 に 2 つの新しい `ClientFrame` / `ServerFrame`
フレームを追加する。

- `HttpRequest { method, path, headers, body }`
- `HttpResponse { status, headers, body, error }`

スポーク側はこれらのフレームの stream id を `int64` の上半分
(`>= 2^63`) から採番し、ハブ側の TCP stream id と衝突しないように
する。ハンドシェイクと認証は変更なし。最初の `Connect` 呼び出しが
スポークの身元を証明する。

新しいフレームは追加的な変更であり、proto3 の既定動作を利用している
ため、古いビルドの `tunnel-server` / `tunnel-client` はこれらを無視
する。v2.x のトンネルで動作するクラスタスポークは、application spoke
の展開中も影響を受けない。

## デプロイメントの構成

application spoke のデプロイメントは 1 つのマニフェストに収まる。

- `Deployment` 1 つ — `tunnel-client` を
  `KERNEL_PROXY_LISTEN=0.0.0.0:8080` で動作させる (`TARGET` は不要)
- `Secret` 1 つ — 事前共有の `TUNNEL_TOKEN` と `SPOKE_ID` (`app-`
  プレフィクス必須) を格納
- `Service` 1 つ — アプリケーションコードが
  `http://kernel-proxy:8080` に接続するための Service

CRD、RBAC、DaemonSet は不要。アンインストールは逆順の削除のみ。
MCP やデータベースの移行も不要。

## コスト集計

`tunnel-server` 経由でプロキシされたハブカーネルへの呼び出しは、
発信元の `spoke_id` を記録する。Cost 画面はこれらのレコードを集計し、
複数の application spoke を運用する環境でアプリケーション別の AI
使用コストを追加の計装なしで参照できる。

## 関連ファイル

- [`reverse-tunnel.md`](reverse-tunnel.md) — 基盤となるトンネル
  プロトコル。
