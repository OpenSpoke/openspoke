# docs/concepts/

設計と概念の解説。

- [reverse-tunnel.md](reverse-tunnel.md) — スポークからハブへの
  リバーストンネル (`tunnel-server` + `tunnel-client`) の設計と動作。
- [mcp-endpoints.md](mcp-endpoints.md) — MCP の 2 つのトランスポート
  (`/sse` と `/mcp` Streamable HTTP) の仕様、使い分け、セッション状態の
  永続化。
- [spawn.md](spawn.md) — spawn の枠組み: 非同期バックグラウンド LLM
  タスク、プロジェクト、オーケストレーターモード、使用量の追跡。
- [knowledge-base.md](knowledge-base.md) — OpenSearch 上の知識ベース
  (brief、topic、タグ)。6 本の MCP ツールと 7 本のカーネルエンドポイント
  による読み書き。
- [application-spoke.md](application-spoke.md) — application spoke:
  アプリケーション 1 本に対し 1 本のサイドカー構成。`SPOKE_ID`
  プレフィクスは `app-`。`kind` フィールド、トンネルパスの
  アローリスト、ワイヤーフォーマットの `HttpRequest` / `HttpResponse`
  フレーム (タグ 40)。
- [chat.md](chat.md) — ブラウザ内チャット: `/core/chat/*`
  エンドポイント、`gemma2` によるトリアージを用いたオーケストレーター
  モード、ターンごとの `user_report`、コスト画面での使用量集計。
