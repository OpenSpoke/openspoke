# Fleet GitRepo のポーリング戦略

Standalone Fleet は各 `GitRepo` のリポジトリをクローンし、Bundle グラフを
再構築して reconcile する。多数の `GitRepo` が同一の短いポーリング間隔を
共有すると、クローンが Fleet コントローラ上で滞留し、低速な `git clone`
ジョブの背後に新しい Bundle がキューイングされて reconcile が進まなく
なる。これが「gitcloner hang」であり、以前は数週間ごとに発生していた。

v3.0 での対処はバックグラウンドデーモンやキューの追加ではなく、
`GitRepo` ごとに適切なポーリング間隔を選定することである。高速な
フィードバックが必要なパスのみを短い間隔でポーリングし、それ以外は
5 分または 15 分間隔とする。

## 3 段階のポーリング間隔

追加する `GitRepo` ごとに以下の 3 段階から 1 つを選択する。

**1m — ホットパス (少数に限定)**

開発のフィードバックループに直結する GitRepo に使用する。
`/core/*` エンドポイントの開発中のハブ RAG カーネル、画面の開発中の
フロントエンド、ツールルーティングの調整中の MCP サーバ等、1 分以内の
反映が必要なもの。

この対象は少数に限定する。1m の GitRepo は 2〜3 本が適切であり、
15 本は多すぎる。

**5m — 一般的なアプリケーション**

大半のアプリケーション用 GitRepo の既定値。1 日に数回コミットがあり、
5 分以内の reconcile で十分な速度が得られるもの。ほぼすべての GitRepo は
ここから開始する。

**15m — 安定したモジュール**

変更が少なく、Fleet コントローラがポーリングよりアイドル状態であることを
優先する GitRepo に使用する。Milvus の静的トポロジ、OpenSearch、
Keycloak 等、直近 6 か月で 1 回程度
しか変更がないもの。

## 記述方法

```yaml
apiVersion: fleet.cattle.io/v1alpha1
kind: GitRepo
metadata:
  name: hub-kernel
  namespace: fleet-default
spec:
  repo: ...
  paths:
    - hub/manifests/kernel
  pollingInterval: 1m0s      # ホットパス
```

```yaml
  pollingInterval: 5m0s      # 一般
```

```yaml
  pollingInterval: 15m0s     # 安定
```

目安として、ハブのカーネルは 1m、大半は 5m、安定したモジュールは 15m とする。

## GitRepo のポーリング間隔の昇格

`5m` の GitRepo を `1m` に昇格するのは、編集→コミット→待機のサイクルで
5 分が開発速度を明確に妨げている場合とする。作業が完了したら `5m` に
戻す。昇格と降格は Fleet CR の値変更のみであり、コストは低い。

重要なのは降格を忘れないことである。6 か月前の障害対応で一時的に `1m` に
した GitRepo がそのまま残ることがある。

## 避けるべき構成

- 全 GitRepo を `1m` にしない。20 本以上の 1m GitRepo が gitcloner hang
  の原因となった。
- 全 GitRepo を `15m` にしない。Fleet のフィードバックループが機能しなく
  なる。
- ポーリング間隔を自動変更するバックグラウンドジョブを追加しない。
  3 段階の仕組みがそのジョブを不要にしている。

