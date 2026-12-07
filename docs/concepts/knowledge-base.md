# 知識ベース (OpenSearch)

ハブの**知識ベース**は、再利用可能なコンテキストを蓄積する仕組みである。
システムブリーフ、topic 形式のノート群、および topic を関連付けるタグで
構成する。オペレーターと LLM の両方がセッション中に参照する。
データはすべて OpenSearch に格納する。6 本の MCP ツールと 7 本の
カーネルエンドポイントを通じてアクセスする。

## 格納するデータ

OpenSearch の専用インデックスに以下の構造でドキュメントを格納する。

- **Brief** — システムブリーフを保持する単一ドキュメント。すべての
  新規セッションが最初に読み込む。`id` はリテラル文字列 `brief` で
  固定する。フィールド: `content`、`updated_at`。

- **Topic** — topic 1 件につき 1 ドキュメント。`id` は
  `reverse_tunnel_20260807` のような snake_case のスラグであり、
  オペレーターのドキュメントや Claude のプロンプトに記載される。
  フィールド: `id`、`title`、`summary` (1 行の説明、topic インデックス
  で使用)、`content` (本文)、`category`、`tags` (タグ名のリスト)、
  `created_at`、`updated_at`。

- **Tag** — タグ名は `memgraph`、`fleet`、`gitops` 等の小文字
  snake_case とする。topic は 0 個から 3 個のタグを持つ。タグの一覧は
  topic ドキュメントの `tags` フィールドから集約する。

## OpenSearch を採用した理由

初期バージョンでは、同じ情報をベクターストア (Milvus 上の
`secretary_knowledge_*` コレクション) に `_handoff_*` プレフィクス付き
の行として格納していた。動作はするが、3 つの問題があった。

1. **ブリーフの読み込みが遅い。** 毎セッション開始時に、近似類似検索用
   に構築されたベクターストアから 20 KB 以上のドキュメントを id で
   取得していた。
2. **topic インデックスの維持コストが高い。** 300 件の topic を
   `{id, title, summary}` で列挙するために 300 回のポイントルックアップ
   が必要だった。
3. **テキストのみの更新でもエンベディングの再計算が必要だった。**

OpenSearch はこれらを解決する。Brief は id によるポイントルックアップ
1 回、topic の一覧クエリは単一インデックスへの検索で完結し、更新は
ドキュメントの部分更新で行う。タグはフィールドとして自然に表現できる。

汎用 RAG コンテンツ (ドキュメント、チャンク) のセマンティック検索には
引き続きベクターストアを使用する。

## 6 本の MCP ツール

Claude に対して公開するインタフェースは以下のとおり。

- `system_brief()` — ブリーフを読み取る。`content` + `updated_at` を
  返す。
- `system_topics()` — topic インデックスを
  `[{id, title, summary, category, updated_at, tags}]` として返す。
  `content` は意図的に省略しており、呼び出し側は必要な topic に対して
  `system_lookup` で取得する。
- `system_lookup(topic)` — topic の `content` 全文を返す。
- `upsert_knowledge(id, title, content, ...)` — 作成または更新。
  id によるルーティング: `_handoff_brief` はブリーフへの書き込み、
  `_handoff_topic_X` は topic `X` の `content` への書き込み、
  `_handoff_summary_X` は topic `X` の `summary` のみの書き込み。
  `_handoff_` で始まらない id はベクターストアに格納する (動作変更
  なし)。
- `upsert_knowledge_batch(entries)` — バッチ版。行ごとにルーティング
  し、1 回のバッチで OpenSearch 行とベクターストア行を混在させることが
  できる。
- `delete_knowledge(id)` — topic を削除する。`_handoff_brief` の
  削除は拒否する。

## 7 本のカーネルエンドポイント

MCP ツールは以下のエンドポイントにディスパッチする。

- `POST /core/handoff/brief/get`
- `POST /core/handoff/brief/upsert`
- `POST /core/handoff/topics/list`
- `POST /core/handoff/topic/get`
- `POST /core/handoff/topic/upsert`
- `POST /core/handoff/topic/delete`
- `POST /core/handoff/migrate` — レガシーのベクターストアからの
  一括インポート。移行時に 1 回のみ使用する
  ([`docs/operations/knowledge-base-migration.md`](../operations/knowledge-base-migration.md)
  参照)。

すべてのエンドポイントは OpenSearch にアクセスする。`topic/upsert` は
ローカル LLM によるタグ分類のバックグラウンドタスクもキューに追加する
(後述)。

## topic の自動タグ付け

topic が upsert されると、カーネルはバックグラウンドタスクをキューに
追加する。ローカル LLM (既定では `OLLAMA_URL` にある Ollama 上の
`gemma2:9b`) に 1 個から 3 個のタグの候補を生成させる。プロンプトには
既存のタグ語彙 (3 件以上の topic で使用されているタグ) をヒントとして
含めるため、LLM は新しいラベルを作るよりも既存のタグを再利用する
傾向がある。

タスクの処理:

1. 返却されたタグを小文字の英数字 + `_`/`-`、各 40 文字以下に
   フィルタリングし、重複を除去する。
2. 結果のリストを topic ドキュメントの `tags` フィールドに書き込む。

失敗はログに記録して破棄する。`upsert_knowledge` の呼び出しはタグ
付け処理の前に完了しているため、次回同じ topic を upsert した際に
再試行される。

## 知識ベース本文の SysML v2 検証

`SYSML_KB_CUTOFF` 以降に書き込まれる topic 本文は、SysML v2 の
テキスト記法として解析可能である必要がある。検査は `backends.py` の
`topic_upsert` が `sysml-validator` サービスに対して 2 段階 (構文は
`sysml2` 0.3.1、意味解決は `mercurio-sysml` 0.86.0) で検証する。
経緯・コマンド・実測ログのような構造化しにくい内容は、該当要素の
`doc /* ... */` コメントに記載する。緊急時は `SYSML_KB_ENFORCE=off`
で検査を無効化できるが、既定値は `strict` である。

## レガシーのベクターストアパスの制限

v3.0 以前のフロー (`_handoff_*` 行をベクターストアに書き込む) は、
カーネルのエントリポイント (`/core/knowledge/upsert` および
`/core/knowledge/delete`) で拒否する。旧来の行はそのまま凍結状態で
保持しており、ロールバック時に読み出せるが、新規書き込みは
`/core/handoff/*` エンドポイントへの切り替えを促すエラーを返す。

## 関連ドキュメント

- [`docs/operations/knowledge-base-migration.md`](../operations/knowledge-base-migration.md) —
  既存のベクターストア知識ベースからの移行手順。
