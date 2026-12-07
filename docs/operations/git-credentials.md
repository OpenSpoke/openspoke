# Git クレデンシャルストア

v3.0 で追加。

ハブカーネルは、GitHub、GitLab、Anthropic、TypeSafe との通信に使用する
Personal Access Token (PAT) を管理する OpenSearch ベースの
クレデンシャルストアを提供する。トークンを Kubernetes Secret に個別に
格納する代わりに、`git_credentials` インデックスに組織 (GitHub) または
`{ホスト}:{アカウント}` (GitLab) をスコープとしたドキュメントとして
格納する。

ストアはカーネル起動時と初回書き込み時に `_ensure_index()` を実行し、
手動でのブートストラップなしにインデックスを作成する。フロントエンドの
管理画面から管理者のみがアクセスし、他のカーネルモジュールは内部の
Python 呼び出し経由でトークンを解決する。

## エンドポイント

すべてのエンドポイントは `/core/git_credentials/` 配下に配置する。
`PUT`、`DELETE`、`GET /list`、`GET /{provider}/{scope_type}/{scope_id}`
は `oauth2-proxy` が注入する `X-Forwarded-Groups` ヘッダに
`role:openspoke_admin` を含むことを要求する。内部エンドポイント
`POST .../token` はこのヘッダを要求しない。ClusterIP Service 経由で
他のカーネル Pod からのみ到達可能 (フェーズ 2 で内部共有シークレットを
追加予定)。

- `GET /health`
- `GET /list?provider=github|gitlab&scope_type=org` — トークンは除外
- `GET /{provider}/{scope_type}/{scope_id}` — トークンは除外
- `PUT /{provider}/{scope_type}/{scope_id}` — 登録または更新
- `DELETE /{provider}/{scope_type}/{scope_id}`
- `POST /{provider}/{scope_type}/{scope_id}/verify` — プロバイダに検証
- `POST /{provider}/{scope_type}/{scope_id}/token` — 内部取得

GitHub の `{scope_id}` は組織のログイン名 (例: `myorg`)。GitLab は
`{ホスト}:{アカウント名}` (例: `gitlab.example.com:myorg`)。
`{scope_type}` は現時点では `org` のみ。`user` は将来のユーザー単位
展開のために予約されており、バリデーションは通るが現行の UI では書き込み
対象外。

## OpenSearch ドキュメントの構造

`_id = "{scope_type}:{provider}:{scope_id}"`、シングルシャード、
`replicas=0`。フィールド:

- `provider` — `github` | `gitlab` | `anthropic` | `typesafe`
- `host` — `github.com`、`gitlab.example.com` 等
- `scope_type` — `org` | `user`
- `scope_id` — スコープキー (上記参照)
- `account_type` — GitLab のみ、`user` | `group`
- `account_name` — 表示名
- `token` — PAT のクリアテキスト (`index: false`)
- `note` — 自由記述
- `api_base_url` — `https://api.github.com`、`https://{host}/api/v4`
- `created_at`、`updated_at`、`created_by`、`updated_by`
- `last_used_at` — 内部の `token` エンドポイントが更新
- `verification` — 直近の `verify` 呼び出し結果
  `{ok, checked_at, login, scopes, error}`

トークンはクリアテキストで格納する。レコードレベルの暗号化は行わない。
運用モデルとして、OpenSearch ボリュームのディスクレベル暗号化と API 境界
での管理者限定アクセスに依存する。トークンのローテーションは UI または
`PUT` エンドポイントから行う。書き込みパスは常に `verify` を再実行し、
プロバイダが拒否したトークンの保存を拒否する。

## クレデンシャルストアを使用するカーネルモジュール

`hub/manifests/kernel/ConfigMaps/rag-backend-kernel-github-account.yaml`
内の `github_account.resolve_github_token(user_id, owner)` は以下の
順序で GitHub PAT を解決する。

1. v2.x から存在する `secretary_github_accounts` ストアのユーザー単位
   トークン
2. `git_credentials` の組織単位トークン
   (`resolve_github_token_for_org(owner)` 経由、v3.0 で追加)
3. 環境変数 `GITHUB_TOKEN` (警告ログを出力)
4. いずれにも該当しない場合は `RuntimeError`

`owner` 引数は `rag-backend-kernel-github-ops.yaml` 内の全 GitHub
エンドポイントから転送される。

```python
github_token = resolve_github_token(
    request.get("user_id"),
    owner=request.get("owner"),
)
```

MCP ツールのスキーマには `owner` が引数として定義済みのため、カーネルの
上位レイヤの変更は不要。

Anthropic と TypeSafe も同じ構造に従い、カーネルモジュールは
`resolve_anthropic_token_for_org` と `resolve_typesafe_token_for_org` を
`git_credentials` から直接インポートする。`/core/git_credentials/.../token`
への HTTP ラウンドトリップの代わりにインプロセスのインポートを使用する
ことで、受信リクエストを処理中の Uvicorn ワーカーでのデッドロックを回避
する。

## ブートストラップモード

カーネルは環境変数 `CREDENTIALS_BOOTSTRAP_MODE` を参照する。

- `strict` (既定) — ストアを正とする。ストアが空の場合でも
  `resolve_github_token` の環境変数フォールバックパスはトークンを返すが、
  警告を出力し、不足エントリの確認を促す。
- `bootstrap` — 現時点では `strict` と同じ動作。将来のリビジョンで、
  Anthropic と GitLab のパスが十分な運用実績を積んだ後に環境変数
  フォールバックを完全に廃止するために予約。

## Fleet の Git クレデンシャルは別管理

Fleet がプライベートな `GitRepo` をクローンするときの認証情報 (GitRepo の
`clientSecretName` で指す Secret) は、本ストアとは無関係。Fleet クレデンシャルのローテーションは Fleet の設定変更で
行い、カーネル側の PAT のローテーションは本ストアの UI から行う。

## 管理画面

管理者ダッシュボードに **Git 認証情報** 画面 (URL:
`/?view=git_credentials`) を追加する。GitHub、GitLab、Anthropic、
TypeSafe のタブごとに登録済みエントリをデータフレームで表示し、
検証/削除の行アクションと登録フォームを提供する。トークンは書き込み
専用であり、`PUT` 後に生の値が画面に表示されることはない。検証ボタン
でトークンの有効性を確認する。

## 関連ドキュメント

- [`user-acl.md`](user-acl.md) — 本画面にも同じ `openspoke_admin`
  ロールゲートが適用される。
