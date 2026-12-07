# 変更履歴

書式は [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) に準拠する。
バージョン番号は [Semantic Versioning](https://semver.org/spec/v2.0.0.html) に従う。

## [v4.0] — 2026-12

### ドキュメントの全面日本語化

- `README.md`、`CHANGELOG.md`、`docs/` 配下、および各コンポーネント下の
  `README.md` を日本語に書き直した。`LICENSE` (Apache-2.0 原文) と
  `NOTICE` (著作権表示) は英語のまま維持する。
- 固有名詞 (OpenSpoke、Fleet、Nuxt 3、Keycloak、Milvus、
  Valkey、OpenSearch、Rust、Trivy 等) およびプログラム内のシンボル名、
  コマンド、ファイルパス、URL は英語表記のまま残している。

### ハブ側の構成追加

- **`hub/manifests/secret-share`** — Shamir の秘密分散により値を
  3 つのシェアに分割し、ハブ側で分割処理を行う。各シェアの保持は
  `spoke/kubernetes/template/secret-share-holder` が担当する。
- **`hub/source`** — ハブのコンテナイメージのビルドコンテキストを
  まとめた。`install.sh` は、ここからクラスターの中でイメージを作る。
- **`install.sh`** — 任意の Kubernetes クラスターにハブを入れる
  インストーラー。手順は [`docs/installation/hub.md`](docs/installation/hub.md)。

### スポーク側の構成追加

- **`spoke/kubernetes/template/secret-share-holder`** — ハブの
  `secret-share` と対になるスポーク側のシェア保持コンポーネント。
  Fleet バンドルで配信する。PV は `overlays/example/` を参考に差し替える。
- **`spoke/kubernetes/template/installer`** — スポーク設置用の
  `bootstrap.yaml` 1 枚。Namespace、ServiceAccount、ClusterRole、
  ClusterRoleBinding、Job を宣言する。Job は digest 固定の
  `openspoke-spoke-installer` イメージを使用する。
- **`spoke/images/spoke-installer`** — 上記 Job で使用するイメージの
  Go 実装と Dockerfile。スポーク側で実行する install.sh を同梱する。

### 削除

- **`rancher/`** — OpenSpoke は Standalone Rancher Fleet 単独で動作し、
  Rancher UI は対象外とする。Rancher UI のインストール参考資料を削除した。
- **`hub/images/`** — ビルドコンテキストは `hub/source/` に移した。
- **`fleet/`** — Fleet は install.sh が Helm で入れる。手作業のブートストラップ、
  Fleet UI、GitRepo の一式を削除した。
- **`examples/`** — install.sh で置き換えた。
- **ネイティブスポーク** — `spoke/native/`、ハブ側の受け口、MCP の道具
  (`cluster_nsm_*`、`nsmdm_*`)、モバイルアプリの検査 (`hub/manifests/security-mobile/`) を削除した。
- **`hub/manifests/security-builder/`** — 検査のイメージは `hub/source/vuln-scanner/` から
  install.sh が作る。

## [v3.0] — 2026-11

### ハブのオペレーター向けフロントエンド

- **Nuxt 3 オペレーターフロントエンド (`openspoke-frontend`)** —
  [`hub/source/kernel-frontend2/`](hub/source/kernel-frontend2/) に
  Nuxt 3 アプリケーション `openspoke-frontend` を収録。 Keycloak 認証は
  サイドカーの `oauth2-proxy` が処理する。 [`hub/manifests/kernel-frontend/`](hub/manifests/kernel-frontend/)
  のバンドル (Nuxt アプリと `oauth2-proxy` の Deployment、
  `llm.example.com` 向け Ingress) が、 オペレーター向けの画面
  (プロジェクト、 spawn、 クラスター、 チャット、 コスト、
  セキュリティ、 kubectl、 ナレッジベース、 Git クレデンシャル) を提供する。
  プレースホルダーのイメージ参照 (`your-registry.example.com/openspoke-frontend:latest`、
  `quay.io/oauth2-proxy/oauth2-proxy:v7.15.2`) と、
  ホスト名 (`llm.example.com` / `keycloak.example.com`) は、
  導入先の環境に合わせて差し替える。

### ハブカーネル

- **カーネル ConfigMap の分割 (`kernel` + `kernel2`)** — Fleet の
  バンドル 1 本の上限 (1 MiB) に収めるため、 ハブカーネルのモジュール別
  ConfigMap を 2 つの Fleet バンドルに分割した。 ホットパス
  (`rag-backend-kernel`、 `rag-backend-kernel-fleet-credentials`、
  Deployment、 PDB) は [`hub/manifests/kernel/`](hub/manifests/kernel/) に、
  エンドポイント単位の ConfigMap は
  [`hub/manifests/kernel2/`](hub/manifests/kernel2/) に置かれ、 兄弟関係の
  `GitRepo` から配信する。Deployment は両バンドルを mount する。

- **知識ベース (OpenSearch)** — ハブの知識ベースは OpenSearch の
  専用インデックスに Brief、Topic、Tag の各ドキュメントとして
  保持する。カーネルは
  `/core/handoff/*` の 7 本のエンドポイント (brief の get / upsert、
  topic 一覧、 topic の get / upsert / delete、 migrate) を提供し、
  MCP ツール (`system_brief`、 `system_topics`、 `system_lookup`、
  `upsert_knowledge`、 `delete_knowledge`、 `upsert_knowledge_batch`) が
  id で振り分ける。
  [`docs/concepts/knowledge-base.md`](docs/concepts/knowledge-base.md) 参照。

- **topic の自動タグ付け** — `/core/handoff/topic/upsert` エンドポイントは
  バックグラウンドタスクを起動し、ローカル LLM (既定は `OLLAMA_URL`
  にある Ollama 上の `gemma2:9b`) が 1〜3 個のタグ案を生成し、
  `Topic` ノードの `tags` 属性と `Tag` ノードへの `HAS_TAG`
  関係として書き戻す。upsert 自体は常に成功する。`gemma2` は任意であり、
  Ollama に接続できない場合は tags が空のまま残るが、
  ナレッジベース画面はタグマップなしで動作する。

- **知識ベース本文の SysML v2 化** — `SYSML_KB_CUTOFF` 以降に
  書き込まれる topic 本文は、SysML v2 のテキスト記法として
  解析可能である必要がある。検査は `backends.py` の
  `topic_upsert` が `sysml-validator`
  サービスに向けて 2 段階 (構文は `sysml2` 0.3.1、 意味解決 (型、 redefine、
  式の中の名前) は `mercurio-sysml` 0.86.0) で検証する。経緯・コマンド・
  実測ログのような構造化しにくい内容は、 該当要素の `doc /* ... */`
  コメントに記載する。緊急時は `SYSML_KB_ENFORCE=off` で検査を無効化できるが、
  既定値は `strict` である。

- **SysML v2 検証サービス (`sysml-validator`)** —
  [`hub/source/sysml-validator/`](hub/source/sysml-validator/) に収録した
  Rust 製の HTTP サービス。 `sysml2` の構文チェッカーと `mercurio-sysml`
  の意味解決バリデーターを 1 本の `POST /validate` でまとめる。
  Validator の退行を検知するため、 `src/main.rs` にミューテーションを
  使った陰性コントロールを同梱する。
  [`.openspoke/build.json`](hub/source/sysml-validator/.openspoke/build.json)
  でインクラスタ CI に `manifest_bump` 付きで組み込む。Deployment は
  既定で `maxUnavailable: 0` の 2 レプリカ構成。 バンドルは
  [`hub/manifests/sysml-validator/`](hub/manifests/sysml-validator/)。

- **チャットエンドポイント (`/core/chat/*`)** — `chat_endpoints.py` が
  ブラウザ側チャット画面を駆動する。モデル選択 (Claude 系または
  `gemma2` オーケストレーター)、会話の転送、メッセージ単位の
  トークン数・コスト記録を行い、ダッシュボードで参照可能とする。
  応答には `user_report` フィールドがストリーム本文と併せて含まれる。
  [`docs/concepts/chat.md`](docs/concepts/chat.md) 参照。

- **Git クレデンシャルストア (組織スコープの PAT)** —
  `rag-backend-kernel-git-credentials.yaml` が `git_credentials.py` を
  配信し、`/core/git_credentials/*` を公開する。 GitHub、 GitLab、
  Anthropic、 TypeSafe の PAT は、 `{scope_type}:{provider}:{scope_id}` を
  キーに OpenSearch の `git_credentials` インデックスに
  1 ドキュメント 1 本で保存する。
  `github_account.resolve_github_token(user_id, owner)` は環境変数
  `GITHUB_TOKEN` へのフォールバック前に、組織スコープのトークンを
  このストアから検索する。
  [`docs/operations/git-credentials.md`](docs/operations/git-credentials.md) 参照。

- **中央 kubectl (スポーク別 kubeconfig)** —
  `rag-backend-kernel-kubectl.yaml` が `kubectl_endpoints.py` を配信する。
  ハブカーネルは各スポークの admin kubeconfig を OpenSearch の
  `kubeconfigs` インデックスに格納し、`POST /core/kubectl/execute` 経由で
  登録済みの任意のスポークに対してリバーストンネル越しに `kubectl` を
  実行できる。`kubectl` バイナリは初回実行時に `emptyDir` キャッシュに
  取得し、kubeconfig はファイルに書かず stdin 経由で渡す。
  実行したコマンドは `kubectl_audit` インデックスに全件記録する。
  [`docs/operations/kubectl-centralization.md`](docs/operations/kubectl-centralization.md) 参照。

- **Git ミラーのエンドポイント** —
  `rag-backend-kernel-git-mirror.yaml` が `git_mirror.py` を配信し、
  `/core/git_mirror/*` 経由で `git clone --mirror` と `git push --mirror` を
  非同期ジョブとして実行する。ジョブの状態とログは OpenSearch の
  `git_mirror_jobs` インデックスに保存する。

- **GitLab アカウントとリポジトリのエンドポイント** —
  `rag-backend-kernel-gitlab-account.yaml` と
  `rag-backend-kernel-gitlab-ops.yaml` が `gitlab_account.py` と
  `gitlab_ops.py` を追加する。両者で `/core/gitlab-account/*`
  (ユーザー別 PAT、複数ホスト対応、クレデンシャルストアから解決) と
  `/core/gitlab/*` (GitLab v4 REST API によるファイル・
  ディレクトリ・ブランチの読み書き) を提供する。

### v3.0 で追加されたスポーク

- **アプリケーションスポーク** — より軽量な別種のスポーク。 アプリケーション
  1 つに対して 1 つ動かし、 `SPOKE_ID` のプレフィクスは `app-`、
  中身は `tunnel-client` と `kernel-proxy` サイドカーの組です。 クラスター
  スポークとアプリケーションスポークは同じクラスター上で共存でき、
  `spoke_clusters` インデックスの `kind` フィールド
  (`cluster` / `application`) でトポロジ画面での表現を
  切り替える。`tunnel-server` は `kind: application` の呼び出し元に
  対し、 パスのアローリストを強制する。リバーストンネルの
  ワイヤーフォーマットに `HttpRequest` / `HttpResponse` フレーム
  (タグ 40) を追加した。
  [`docs/concepts/application-spoke.md`](docs/concepts/application-spoke.md) 参照。

### 脆弱性スキャン

- **脆弱性スキャン** — `rag-backend-kernel-security.yaml` が
  `/core/vuln/*` を公開し、OSS 依存関係のスキャンを実行する。 イベントは
  `vuln_events` に、 アプリ別の検出結果は `vuln_findings_mobile` に蓄積され、
  Kubernetes の CronJob が週次スキャンを駆動する。既定のスキャナー
  イメージは `ghcr.io/openspoke/openspoke-vuln-scanner:0.1.0` (CronJob の
  環境変数で差し替え可)。
  [`docs/operations/security-scanning.md`](docs/operations/security-scanning.md) 参照。

### インクラスター CI

- **CI のディスパッチャー + ランナー (`builder`)** —
  [`hub/manifests/builder/`](hub/manifests/builder/) に、 各ビルド対象
  リポジトリの `.openspoke/build.json` を読み取って Kubernetes `Job` を
  動的に作るディスパッチャーとランナーを追加した。ディスパッチャーは
  `CronJob` (既定 5 分間隔) として動作し、`ci-requests` ConfigMap 経由の
  手動ビルド要求にも対応する。insecure レジストリの指定は
  `CI_INSECURE_REGISTRIES` 環境変数で行う。`targets.json` は空の状態で
  収録しており、ビルド対象リポジトリは導入時に設定する。
  [`hub/manifests/builder/ConfigMaps/ci-dispatcher-config.yaml`](hub/manifests/builder/ConfigMaps/ci-dispatcher-config.yaml) 参照。

- **参照チェック CI** —
  [`hub/manifests/builder/ConfigMaps/reference-check-config.yaml`](hub/manifests/builder/ConfigMaps/reference-check-config.yaml) は、
  対象リポジトリを clone し、 `harness/` をビルドし、 正例を実行してから
  陰性コントロールを実行して、 harness が実際の欠陥を捕まえられることを
  確認する汎用検証器を配信する。対象リポジトリの URL とブランチは
  `Job` の環境変数で指定するため、同一の ConfigMap を複数対象で再利用できる。

### Fleet の運用

- **Fleet GitRepo のポーリング戦略** — gitcloner の輻輳 (多数の GitRepo が
  毎分 0 秒に同時にポーリングするときに起きる) を避けるため、
  既定の `pollingInterval` をモジュールごとに選定する。ホットパスは 1m、
  一般的なアプリケーションは 5m、 安定しているモジュールは 15m です。
  [`docs/operations/fleet-polling-strategy.md`](docs/operations/fleet-polling-strategy.md) 参照。

### Milvus (ベクターストア)

- **Milvus 2.6 のトポロジー** — ハブの Milvus は v2.6.20 固定、
  mixCoord 統合トポロジー、 `pulsar/data` は固定の `bookieId` と
  Service 側の bookie ポート 3181 を持つ PVC、 etcd は 3 レプリカの
  HA StatefulSet で、 定期的な自動 compaction を動作させる。
  [`docs/operations/milvus-stabilization.md`](docs/operations/milvus-stabilization.md) 参照。

### ドキュメント

- [`docs/concepts/`](docs/concepts/) — アーキテクチャの解説
  (`reverse-tunnel.md`、 `mcp-endpoints.md`、 `spawn.md`、
  `knowledge-base.md`、 `application-spoke.md`、 `native-spoke.md`、
  `chat.md`)。
- [`docs/installation/`](docs/installation/) — ハブ、 Standalone Fleet、
  リバーストンネルの導入、 Kubernetes スポーク、 ノードラベルの設置ガイド。
- [`docs/operations/`](docs/operations/) — 知識ベースの移行、 Milvus の
  安定運用、 Fleet のポーリング、 Git クレデンシャル、 中央 kubectl、
  脆弱性スキャン、 ユーザー ACL の運用手順。

## [v2.0] — 2026-08

### 追加

- **リバーストンネル (spoke → hub)** —
  [`hub/manifests/tunnel-server/`](hub/manifests/tunnel-server/) と
  [`spoke/kubernetes/template/tunnel-client/`](spoke/kubernetes/template/tunnel-client/) に、
  トンネルのトランスポートを収録する。イメージのビルドコンテキストは
  [`hub/source/tunnel-server/`](hub/source/tunnel-server/) と
  [`spoke/images/tunnel-client/`](spoke/images/tunnel-client/) にあり、
  いずれも Rust (tonic 0.12 + prost 0.13 + tokio 1 + rustls +
  webpki-roots) で、 ランタイムイメージは
  `gcr.io/distroless/cc-debian12:nonroot` です。
  `tunnel-server.yaml` は、 クラスター内部のハブカーネルを指す
  `KERNEL_URL` 環境変数を持つ。スポークの追加は Secret 1 本
  (`tunnel-client-secret`) と Fleet target の追加のみで、 スポークに
  公開ホスト名を用意する必要はない。
  [`docs/concepts/reverse-tunnel.md`](docs/concepts/reverse-tunnel.md)、
  [`docs/installation/reverse-tunnel.md`](docs/installation/reverse-tunnel.md) 参照。

- **MCP エンドポイント (`/sse` と `/mcp`)** — ハブの MCP サーバーが
  `/sse` (SSE トランスポート) と `/mcp` (Streamable HTTP、 MCP プロトコル
  リビジョン 2025-03-26) を同じポートで提供する。Streamable HTTP の
  セッション状態は Valkey 経由で Pod の再起動をまたいで永続化され、
  アイドル セッションは 30 分でタイムアウトする。
  [`docs/concepts/mcp-endpoints.md`](docs/concepts/mcp-endpoints.md) 参照。

- **ユーザー ACL と管理者ロール** — `is_admin()` は Keycloak レルム
  ロール `openspoke_admin` を参照する。ユーザー単位のスコープは
  OpenSearch の `user_acl` インデックスに永続化されており、 フロントエンドと
  MCP サーバーは同じポリシーソースを共有する。
  [`docs/operations/user-acl.md`](docs/operations/user-acl.md) 参照。

- **spawn フレームワーク (非同期の バックグラウンド LLM タスク)** —
  `task-worker` Deployment ([`hub/manifests/task-worker/`](hub/manifests/task-worker/))
  が非同期のバックグラウンド LLM タスクを実行する。カーネルは
  `/core/spawn/*` と `/core/project/*` のエンドポイントを公開し、
  裏側は OpenSearch の `spawns`、 `projects`、 `spawn_counter` インデックスで
  支える。対話セッションからの作業の引き渡しは MCP ツール
  (`spawn`、 `list_spawns`、 `get_spawn_result`、 `cancel_spawn`、
  `answer_spawn`、 `list_spawn_questions`、 `force_spawn_state`、
  `create_project`、 `list_projects`、 `get_project`、 `update_project`、
  `archive_project`、 `delete_project`、 `add_project_member`、
  `remove_project_member`) を経由する。オーケストレーターモードの
  振り分け (`gemma2` → Claude のエスカレーション) と、 spawn 単位の
  使用量追跡にも対応する。
  [`docs/concepts/spawn.md`](docs/concepts/spawn.md) 参照。

- **`spoke/images/`** — スポーク側のコンテナイメージのビルドコンテキストを
  収めるトップレベルのディレクトリで、 既存の `hub/images/` に対応する。
  `tunnel-client/` を収録する。
