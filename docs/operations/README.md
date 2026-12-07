# docs/operations/

運用手順。

- [user-acl.md](user-acl.md) — Keycloak レルムロール
  `openspoke_admin` による管理者ロール、OpenSearch 上のユーザー単位
  ACL、緊急時のフォールバック、v1 → v2 移行チェックリスト。
- [knowledge-base-migration.md](knowledge-base-migration.md) —
  ベクターストアの `_handoff_*` 形式の知識ベースから OpenSearch への
  無停止移行。検証、ロールバック、移行後のタグバックフィル。
- [fleet-polling-strategy.md](fleet-polling-strategy.md) —
  Fleet `GitRepo` のポーリング間隔 (1m / 5m / 15m) の使い分け、
  gitcloner の輻輳回避、GitRepo の昇格・降格の判断基準。
- [milvus-stabilization.md](milvus-stabilization.md) — Milvus 2.6
  の標準構成に対する 3 つの変更 (mixCoord 統合、Pulsar の 3 点修正、
  etcd HA) によるノード再起動耐性の確保。
- [git-credentials.md](git-credentials.md) — ハブのクレデンシャル
  ストア: OpenSearch インデックスに組織スコープの GitHub、GitLab、
  Anthropic、TypeSafe の PAT を格納する。カーネルでのトークン
  解決順序と管理画面。
- [kubectl-centralization.md](kubectl-centralization.md) —
  スポーク別の admin kubeconfig を OpenSearch に格納し、ハブカーネル
  からリバーストンネル経由で `kubectl` を実行する。実行した全コマンド
  を `kubectl_audit` インデックスに記録する。
- [security-scanning.md](security-scanning.md) — 脆弱性スキャンの
  枠組み: OSS 依存関係スキャンとモバイルアプリのバイナリスキャン、
  `vuln_events` / `vuln_findings_mobile` インデックス、
  `openspoke-vuln-scanner` イメージ、セキュリティ画面。
