# 中央 kubectl (スポーク別 kubeconfig)

v3.0 で追加。

ハブカーネルに、任意の登録済みスポーククラスタに対して `kubectl` を
実行するルーティングレイヤを追加する。各スポークの admin `kubeconfig`
は OpenSearch の `kubeconfigs` インデックスにドキュメントとして格納し、
カーネルが既存のリバーストンネル経由で API 呼び出しをプロキシする。

## 目的

- オペレーターがスポークごとにローカルの kubeconfig を持つ必要がない。
  ハブが管理の単一拠点となる。
- スポークの admin クレデンシャルのローテーションはハブ側の書き込みの
  みで完結し、各オペレーター端末への配布は不要。
- 実行した全 `kubectl` コマンドを `kubectl_audit` インデックスに記録
  するため、「誰が、どのスポークで、何を実行したか」を即座に追跡できる。

## エンドポイント

- `POST /core/kubeconfig` — kubeconfig の登録または更新
- `GET /core/kubeconfig` — 登録済みクラスタの一覧 (kubeconfig の内容は
  除外)
- `GET /core/kubeconfig/{cluster_name}` — 1 件の取得 (内容は除外)
- `DELETE /core/kubeconfig/{cluster_name}`
- `POST /core/kubectl/execute` — kubectl コマンドの実行

kubeconfig の読み書きエンドポイントは `X-Forwarded-Groups` に
`role:openspoke_admin` を要求する。execute エンドポイントも管理者限定。

## 格納

`kubeconfigs` はシングルシャードインデックス。ドキュメントはクラスタ名
をキーとし、以下のフィールドを持つ。

- `cluster_name`
- `kubeconfig` — YAML 全文をクリアテキストで格納 (`index: false`)
- `server_url_override` — 任意。カーネルが `kubectl` 実行前に
  kubeconfig の `server:` フィールドに代入する URL。スポークの元の
  `https://kube-apiserver` を `http://tunnel-server:...` に置き換える
  ために使用する。
- `note`
- `created_at`、`updated_at`、`created_by`、`updated_by`
- `last_used_at`

ローテーションは新しい YAML での `POST /core/kubeconfig`。書き込み
パスは対象クラスタに対して `kubectl auth can-i --list` を再実行し、
検証に失敗した設定の保存を拒否する。

## 実行

`POST /core/kubectl/execute` はクラスタ名とコマンドラインを受け取り、
kubeconfig を解決し、`server_url_override` を適用し、kubectl バイナリ
を `emptyDir` キャッシュにダウンロードして (カーネルイメージ自体には
kubectl を含まないため、バージョンはリクエスト単位で指定可能)、
`--kubeconfig=/dev/stdin` で設定を stdin 経由で渡す。kubeconfig が
ローカルファイルシステムに書き出されることはない。

トンネル経路: カーネル Pod → `tunnel-server` (ハブ) → スポークの
`tunnel-client` → スポーク `kube-apiserver`。スポーク側の変更は
不要。カーネル↔スポーク間の MCP トラフィックを運ぶ既存のトンネルが
kubectl のトラフィックも通す。

## 監査

execute の全呼び出しが `kubectl_audit` にドキュメントとして記録される。
クラスタ名、呼び出し者 (`X-Forwarded-Preferred-Username`)、実行した
`argv`、終了コード、`stdout` / `stderr` (truncated) を格納する。
コマンド失敗時も同一のスキーマで記録するため、エラーの追跡が可能。

## 画面

v3.0 の **Clusters** 画面にスポークごとのステータスを表示する。
中央 kubectl のエンドポイントは Clusters 画面およびカーネル API に
対するアドホックスクリプトから利用する。kubectl 専用の画面は設けない。

## 関連ドキュメント

- [`git-credentials.md`](git-credentials.md) — GitHub / GitLab /
  Anthropic PAT に同様の OpenSearch 格納方式を採用。
- [`user-acl.md`](user-acl.md) — `openspoke_admin` ロールゲート。
