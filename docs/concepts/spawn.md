# spawn の枠組み

v2.0 で導入。

## 概要

**spawn** は非同期のバックグラウンド LLM タスクである。対話中の
Claude セッションが作業を spawn に引き渡し、ユーザーとの対話を
継続したまま、後から結果を受け取る。長時間の分析、大規模な ConfigMap
の一括書き換え、移行処理、複数スポークへのファンアウト読み出し等、
対話を数分間中断させるような処理に使用する。

## 構成

- **カーネル** — `rag-backend-kernel` が OpenSearch 上の 3 つの
  インデックス (`spawns`、`projects`、`spawn_counter`) を管理する。
  spawn 1 件につき `spawns` インデックスに 1 ドキュメントを格納し、
  状態フィールド (`queued`、`running`、`waiting_user`、`done`、
  `failed`、`cancelled`) で進行を追跡する。
- **ワーカー** — 別 Pod (`task-worker`) がカーネルに対してキュー内の
  spawn をポーリングし、実行し、カーネルの HTTP API 経由で結果を
  書き戻す。二重取得は OpenSearch の楽観的排他制御
  (`if_seq_no` + `if_primary_term`) で防止する。
- **対話セッション** — MCP ツール `spawn`、`list_spawns`、
  `get_spawn_result`、`cancel_spawn`、`answer_spawn` を使い、
  ユーザーまたは Claude セッションが spawn の投入と管理を行う。

## モード

spawn の投入時に `mode` を指定し、実行方式を決定する。

- `mode="claude"` (既定) — ワーカーが対話セッションと同じ Claude
  で実行する。高度な推論やマルチステップのツール使用が必要な
  タスクに適する。
- `mode="orchestrator"` — ワーカーがまず小型のトリアージモデル
  (ローカルの `gemma2:9b` がリファレンス実装) でタスクを分類し、
  (a) 単純であれば `gemma2` のみで回答、(b) 複雑であれば Claude に
  エスカレーション、(c) 非常に複雑であればより上位の Claude に
  エスカレーション、の 3 段階で処理する。

## 使用量の追跡

spawn のドキュメントには `usage` フィールドが付与される。

```
usage:
  claude_input_tokens: ...
  claude_output_tokens: ...
  claude_cost_usd: ...
  claude_tool_calls: ...
  gemma2_calls: ...
  gemma2_input_tokens: ...
  gemma2_output_tokens: ...
  gemma2_elapsed_ms: ...
```

フロントエンドの spawn 一覧にこれらがカラムとして表示されるため、
管理者は実行コストを一覧で確認でき、Claude の使用量が想定以上に
増加した場合に検知できる。

## 永続化

spawn の状態は Valkey ではなく OpenSearch に格納する。OpenSearch は
OpenSpoke の全構成でディスクベースの永続ストレージを持つ。Valkey は
セッション Cookie やレートリミッタのカウンタ等の一時的なデータに
使用しており、Pod 再起動時にこれらが失われても許容される。spawn の
キューが失われることは許容されないため、永続性が保証される
OpenSearch を使用する。

## プロジェクト

**プロジェクト**は関連する spawn を軽量にグループ化する仕組みである。
オーナー / メンバーのロールを持ち、すべての spawn はいずれか 1 つの
プロジェクトに属する。プロジェクトにより管理者は施策単位で
ダッシュボードを参照でき、複数ユーザーがハブを共有する環境での
使用量の帰属が明確になる。

## 関連ファイル

- `hub/manifests/kernel/` — カーネルの Deployment とインデックス設定
- `hub/manifests/task-worker/` — spawn を実行するワーカー
- MCP ツール `spawn` の仕様は接続済みの MCP クライアントから参照可能
