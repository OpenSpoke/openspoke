# チャットバックエンドとコスト集計

v3.0 で追加。

v3.0 のハブは、認証済みユーザーが Claude と直接対話できるブラウザ内
チャットを提供する。サーバ側でモデルルーティング、トークン集計、
知識ベースへのアクセスを処理する。フロントエンドの Chat 画面として
表示され、バックエンドは `/core/chat/*` エンドポイント群で構成する。
Cost 画面はチャットで発生した費用を可視化する。

## エンドポイント

カーネルが
`hub/manifests/kernel/ConfigMaps/rag-backend-kernel-chat.yaml` から
`chat_endpoints.py` を読み込み、`/core/chat` 配下にルーティングする。

リクエストのフィールド:

- `messages` — assistant / user のロール形式による会話履歴
- `model` — 使用するモデルの指定。`orchestrator` を指定するとルーターが
  自動選択する
- `project_id` / `spawn_id` (任意) — Cost 画面での帰属に使用する

レスポンスには以下を含む:

- `content` — アシスタントの応答。Server-Sent Events でストリーミング
- `usage` — `{ prompt_tokens, completion_tokens, total_tokens }`
- `cost` — 現在の価格テーブルに基づく推定コスト (USD)
- `topic_id` — 知識ベースのエントリを作成または更新した場合に設定
- `user_report` — そのターンで行われた処理の要約

完了した各ターンは `chat_events` インデックスに記録する。ルーターを
経由した場合は `claude_usage` にも記録し、Cost 画面で集計可能とする。

## オーケストレーション

`model` が `orchestrator` (または未指定) の場合、エンドポイントは
プロンプトを `gemma2` に渡してトリアージする。`gemma2` がリクエストを
分類し、ルーターが応答可能な最小のモデルを選択する。

- 単純なフォローアップは `gemma2` のまま処理
- 通常のアシスタント業務はより小型の Claude に振り分け
- コード生成、長文の推論、ツール多用のタスクはより大型の Claude に
  振り分け

トリアージが失敗した場合は自動的に Claude にフォールバックする。
`gemma2` が停止しても、ユーザーの操作が中断されることはない。

## Jev 連携

リクエストが管理者用の Jev ターンとしてタグ付けされている場合
(オペレーター画面からチャットを操作した場合等)、エンドポイントは
処理前に `jev_prep_turn` を、処理後に `jev_record_turn` を呼び出す。
いずれもクレデンシャルストアの `org:typesafe:typesafe` に格納された
トークンを使用して TypeSafe API にアクセスする
([`../operations/git-credentials.md`](../operations/git-credentials.md)
参照)。通常のユーザーチャットでは不要。

## Cost 画面

`view_cost.py` が `claude_usage`、`chat_events`、spawn / プロジェクト
の各テーブルを読み取り、プロジェクト別・spawn 別・チャット別の日次
合計を表示する。ユーザーのプロンプトは画面に表示しない設計としている。
ダッシュボードは認証済みユーザーに対して表示し、管理者にはユーザー別
の合計も表示する。

## 関連ファイル

- [`../operations/git-credentials.md`](../operations/git-credentials.md)
  — チャットエンドポイントが使用する Anthropic および TypeSafe の
  トークンを格納するクレデンシャルストア。
- [`spawn.md`](spawn.md) — 長時間の会話を非同期タスクワーカーに
  引き渡す仕組み。
- [`knowledge-base.md`](knowledge-base.md) — チャットが生成する
  `topic_id` エントリを格納する OpenSearch 上の知識ベース。
