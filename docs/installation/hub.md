# ハブの導入

`install.sh` で、任意の Kubernetes クラスターに OpenSpoke のハブを導入する。
準備は [prerequisites.md](prerequisites.md) を先に済ませておく。

## 手順

### 1. clone して実行する

```sh
git clone https://github.com/OpenSpoke/openspoke.git
cd openspoke
bash install.sh all
```

最初に次の項目を尋ねるので、答える。`[ ]` の中は既定値で、そのままでよければ Enter を押す。

| 項目 | 例 |
|---|---|
| ドメイン名 (Cloudflare で管理しているもの) | `example.com` |
| ホスト名の接頭辞 | `openspoke` (画面は `openspoke-llm.example.com` などになる) |
| ハブのクラスターの名前 | `openspoke-hub` (画面や道具でこのクラスターを指す名前) |
| 画面の管理者のユーザー名とメールアドレス | `admin`、`admin@example.com` |
| Cloudflare の API トークン | 入力は表示されない。まだ無ければ、作るための URL が表示される |

答えは `openspoke.conf` に保存する。2 回目からは保存した値を表示するので、
変えないものは Enter で進める (トークンは表示しない)。導入した後にドメイン名などを
変えようとすると、確かめてから変える。設定だけをやり直すときは `bash install.sh config`。

StorageClass など、尋ねない項目は `openspoke.conf` を直接書き換える
(`openspoke.conf.example` の説明を参照)。尋ねずに進めたいときは、`openspoke.conf` を
書いておいて `OPENSPOKE_NONINTERACTIVE=1 bash install.sh all` で実行する。

初回は 1 時間から 1 時間半ほどかかる。ほとんどはイメージのビルドと、
モデルや依存パッケージの取得にかかる時間。

### 2. ログインする

最後に URL と初期のパスワードが表示される。後から見るときは:

```sh
bash install.sh info
```

画面 (`https://openspoke-llm.<ドメイン>`) に管理者でログインする。初期パスワードは
一時的なもので、最初のログインで新しいパスワードを決める。

キーを入れなくても、ローカル LLM (gemma2) だけで動く。Claude を使うときは、
Anthropic API キーを次の手順で入れる。

1. メニューの「管理」→「認証情報」を開き、提供元で「Anthropic」を選ぶ。
2. 「登録・差し替え」で、範囲を「組織」にし、組織名 (例: `anthropic`、会社名など) を
   決め、鍵に API キーを貼り付けて保存する。
3. 画面のチャットで Claude のモデルを選んで送り、返事が来ることを確かめる。

画面のチャットは、同じ画面の「既定のスコープ」で選んだ組織名のキーを使う。
未指定のときは、組織名 `anthropic` のキーを使う。どちらも無く、Anthropic の組織の
キーが 1 つだけなら、それを既定のスコープに自動で設定する。キーを 2 つ以上登録して
使い分けるときは、「既定のスコープ」でチャットに使うものを選んで保存する。

### 3. Claude につなぐ

claude.ai (と Claude のデスクトップ版) から OpenSpoke の道具を使うには、OpenSpoke を
「カスタムコネクター」として足す。MCP の URL は次のとおり。

```
https://openspoke-mcp.<ドメイン>/mcp
```

ログインは OpenSpoke の利用者 (Keycloak の realm rag の利用者) で行う。OAuth の
クライアント ID とシークレットは入れなくてよい (claude.ai が Keycloak に自分で登録する)。
Claude の画面の項目名は英語表示のときのもの。

**Pro / Max / Free のとき** (自分のアカウントに足す)

1. 「Customize」→「Connectors」を開き、「Add custom connector」を押す。
2. 名前 (例: OpenSpoke) と、上の URL を入れて「Add」を押す。
3. 一覧に出た OpenSpoke の「Connect」を押す。OpenSpoke のログイン画面が開くので、
   OpenSpoke の利用者でログインする。

**Team / Enterprise のとき**

組織のオーナーが先に組織へ足し、そのあと各メンバーが自分でつなぐ。

1. オーナー: 「Organization settings」→「Connectors」で「Add」→「Custom」→「Web」を
   選び、名前と上の URL を入れて「Add」を押す。
2. 各メンバー: 「Customize」→「Connectors」の一覧で、「Custom」の印が付いた OpenSpoke
   の「Connect」を押し、OpenSpoke の利用者でログインする。

ログインの後に「Grant Access to Claude」(Offline Access) の画面が出たら、「Yes」を押す。
ログインし直さなくても接続を続けられるようにするための許可で、利用者ごとに最初の 1 回だけ出る。

**つながったかを確かめる**

Claude の会話で次のように頼み、結果を見る (コネクター名は自分で付けたものに替える)。

| 頼み方 | 正常なときの結果 |
|--------|------------------|
| OpenSpoke の whoami を呼んで、結果をそのまま見せてください。 | 自分のユーザー名が出て、`realm_access.roles` に `openspoke_admin` (管理者のとき) が入っている |
| OpenSpoke の list_clusters を呼んで、結果をそのまま見せてください。 | ハブのクラスター (`HUB_CLUSTER_NAME`) が、ステータス active で出る |
| OpenSpoke の cluster_kubectl を、cluster="<ハブのクラスターの名前>"、args="get nodes" で呼んで、結果をそのまま見せてください。 | ハブのクラスターのノードの一覧が出る |

Keycloak の設定を変えた後 (`bash install.sh keycloak` を実行した後など) は、コネクターを
一度切断してからつなぎ直す。Claude が前に取ったトークンには、変更が入っていないため。

### 4. 導入の直後に出る表示

導入の直後は、次の表示が出ることがある。時間がたてば消えるので、異常ではない。

| 表示 | 消えるまで |
|------|------------|
| 画面のスポークで「接続状態を取得できません: no such index [spoke_health]」 | 約 1 分。死活監視 (spoke-probe) が毎分動いて作る |
| 画面のノードで「ノード一覧を取得できません: no such index [nodes_aggregated]」 | 約 5 分。ノードの集計 (nodes-aggregator) が 5 分ごとに動いて作る |

待たずに集計させるときは、`kubectl -n rag-company1 create job --from=cronjob/nodes-aggregator nodes-aggregator-now`
を実行する。

spoke の段では、スポークのカーネルが最初の起動で torch や埋め込みモデルを取り込むので、
10〜20 分かかる。進み具合は `kubectl -n rag-spoke logs deploy/rag-backend-kernel -c download-models -f`
で見られる。「Download complete」が出れば取り込みは終わり。

### 5. CI を使う

画面の「CI」は、クラスターの中でイメージを作る仕組み (名前空間 `builder` の
CronJob `ci-dispatcher`) の状態を表示する。ci-dispatcher は 5 分ごとに起動し、対象の
リポジトリーの先頭のコミットを調べる。まだビルドしていないコミットがあれば、そのコミットの
`.openspoke/build.json` に従ってイメージを作り、レジストリーに push する。

1. 画面の「認証情報」で、対象のリポジトリーを読めるトークンを登録する。範囲は「組織」に
   する。組織名には、GitHub ならリポジトリーの owner を、GitLab なら `<ホスト名>:<owner>` を入れる。
2. 対象のリポジトリーに `.openspoke/build.json` を置く。

   ```json
   {
     "version": 1,
     "name": "my-app",
     "branch": "main",
     "jobs": [
       {
         "name": "image",
         "workdir": ".",
         "dockerfile": "Dockerfile",
         "image_push": "gitea-http.gitea.svc.cluster.local:3000/openspoke/my-app"
       }
     ]
   }
   ```

   `image_push` に、クラスターの中の Gitea のレジストリーを書くと、install.sh が用意した
   認証情報 (名前空間 `builder` の Secret `ci-registry`) で push する。タグは
   ビルドした時刻とコミットから付く。Pod からは `openspoke-git.<ドメイン>/openspoke/my-app:<タグ>` で取れる。
3. clone したこのリポジトリーの `hub/manifests/builder/ConfigMaps/ci-dispatcher-config.yaml` の
   `targets.json` に、対象を足す。

   ```json
   {
     "targets": [
       {"name": "my-app", "repo": "https://github.com/<owner>/my-app.git", "branch": "main"}
     ]
   }
   ```

4. `bash install.sh configure` を実行する。Fleet が配った後、最初のビルドは 5 分以内に始まる。
   すぐに始めるときは、画面の「CI」から手動で実行する。

targets.json は Gitea の写しを直接書き換えず、clone したリポジトリーで直す。configure は
実行するたびに、clone したリポジトリーから写しを作り直すため。

### 6. 脆弱性の検査

画面の「セキュリティ」は、ハブのクラスターで動いている Pod のイメージを Trivy で調べた結果を
表示する。検査は名前空間 `security` の CronJob `vuln-scanner` が毎日 03:00 (日本時間) に行う。
導入の直後は結果が無いので、画面の「今すぐ実行」から 1 回動かす。終わるまでに 1 時間ほど
かかる。

検査の予定を変えるときは、clone したリポジトリーの
`hub/manifests/security/CronJobs/vuln-scanner.yaml` の `schedule` を直し、`bash install.sh configure`
を実行する。install.sh で入れたモジュールのイメージを新しい版に替えるときも同じで、
画面の「修正を当てる」は GitHub にあるマニフェストだけを書き換える。

## install.sh がすること

`bash install.sh all` は次の段を順に実行する。途中で止まったときは、
原因を直してから止まった段 (または `all`) をもう一度実行すればよい。
どの段も、2 回目以降は既にあるものを作り直さない。

| 段 | すること | 目安 |
|----|----------|------|
| preflight | 道具、クラスター、Kubernetes の版、ノードの大きさ、StorageClass、Cloudflare のトークンとゾーン、DNS の重なりを確かめる | 数秒 |
| namespaces | 名前空間を作る | 数秒 |
| secrets | パスワードや鍵を生成し、Secret にする | 数秒 |
| gitea | Gitea (Git サーバー兼コンテナレジストリ) を立て、管理者、トークン、リポジトリを作る | 1〜2 分 |
| cloudflare | Cloudflare Tunnel を作り、ホスト名と Service の対応を登録し、DNS を作り、cloudflared を立てる | 1〜3 分 |
| configure | マニフェストをこの環境向けに直し、Gitea に push する | 数秒 |
| build | クラスターの中でイメージを 11 個ビルドし、Gitea のレジストリに入れる | 30〜60 分 |
| keycloak | Keycloak を立て、realm rag (クライアント、ロール、初期管理者) を取り込む | 2〜5 分 |
| storage | データストアの PVC を作る | 数秒 |
| fleet | Fleet を入れ、Gitea のリポジトリを監視する GitRepo を登録する。以後のハブの配布は Fleet が行う | 2〜5 分 |
| holders | secret-share の保管役を立てる | 数分 |
| models | Ollama に gemma2:9b と bge-m3 を取り込む | 5〜20 分 |
| verify | すべての Deployment と StatefulSet の準備と、外からの接続を確かめる | 数分 |
| spoke | ハブのクラスターにスポークを入れ、ハブに登録し、トンネル越しに届くか確かめる | 10〜20 分 |
| info | URL と初期の認証情報を表示する | — |

### configure がマニフェストに加える直し

このリポジトリのマニフェストには、例の値のレジストリとホスト名 (`registry.example.com`、
`llm.example.com` など) が書いてあるので、そのままでは動かない。configure は、作業用の写し (`.openspoke/repo`) を次のように直してから
Gitea に push する。clone したリポジトリそのものは書き換えない。

- 自前のイメージの参照先を、クラスター内の Gitea のレジストリに替える
- 例の値のホスト名を、openspoke.conf から作ったホスト名に替える
- 特定のノードへの固定 (nodeSelector、ノードラベルの必須条件、hostPort) を外す
- StorageClass の指定を外す (または `STORAGE_CLASS` に替える)
- 連携用の Secret (Google、Slack など) が無くても起動するよう、Secret の参照を省略可にする
- Ollama を CPU で動かす (Intel GPU 前提の指定を外す)
- S3 (silo-rust) の固定のパスワードを、生成したものに替える
- secret-share の保管役を、ハブの中の 2 つに向ける
- Ingress を外す (外からの接続は Cloudflare Tunnel から各 Service へ直接つなぐ)
- tunnel-server の口を、ハブのクラスターのスポーク (spoke-0001) の分だけにする
- スポークのインストーラーのイメージの材料 (この環境向けに直したスポークのマニフェスト) を作る

### ハブのクラスターのスポーク

ハブもクラスターなので、ハブのクラスター自身をスポークとして扱う。spoke の段は、
スポークのインストーラー (`spoke/images/spoke-installer`) を Pod として動かして
名前空間 `rag-spoke` にスポークを入れ、ハブの台帳にこのクラスターを登録する。登録の名前は
`openspoke.conf` の `HUB_CLUSTER_NAME` で決まり、書かなければ `<HOST_PREFIX>-hub`
(既定では `openspoke-hub`) になる。ハブの画面や道具でこのクラスターを指すときは、この名前を使う。
スポークの tunnel-client は、クラスターの中の tunnel-server
(`tunnel-server.mcp.svc.cluster.local:8080`) に直接つなぐので、Cloudflare は通らない。

インストーラーは、スポークのボリュームを 1 台のノードに集めるため、
`spoke-node=enable` の印が付いたノードを 1 台だけ求める。印が無ければ、spoke の段が
割り当てできるメモリーの最も多いノードに付ける。トンネルのトークン、MCP の鍵などは
インストーラーのイメージには入れず、Secret で渡す。

あわせて、ハブがこのクラスターに kubectl を使えるよう (`cluster_kubectl` など)、
ServiceAccount `mcp/openspoke-hub-kubectl` (cluster-admin) のトークンで kubeconfig を作り、
同じ名前でハブに登録する。kubeconfig の本体は secret-share に分けて預けられる。

直しきれずに残った例の値は一覧で表示する。イメージの参照が残っていた
ときだけ、configure は止まる。

## できあがるもの

| 名前空間 | 中身 |
|----------|------|
| rag-company1 | kernel、画面 (Nuxt)、oauth2-proxy、task-worker、sysml-validator、スポークの死活監視 (spoke-probe、毎分) とノードの集計 (nodes-aggregator、5 分ごと) |
| mcp | MCP サーバー、tunnel-server |
| milvus | Milvus、etcd、pulsar、silo-rust (S3) |
| opensearch | OpenSearch |
| valkey | Valkey、キャッシュ |
| rag | Ollama |
| memgraph | Memgraph |
| guardrails | NeMo Guardrails |
| pdf-converter | PDF 変換 |
| secret-share | 秘密分散の窓口役と保管役 2 つ |
| keycloak | Keycloak、PostgreSQL |
| gitea | Gitea |
| cloudflared | Cloudflare Tunnel のコネクター |
| openspoke-build | イメージのビルド (Job) |
| builder | CI (ci-dispatcher と、そこから作るビルドの Job) |
| security | 脆弱性の検査 (CronJob vuln-scanner) |
| openspoke-installer | スポークのインストーラー (Pod) |
| rag-spoke | ハブのクラスターのスポーク (kernel、MCP、node-shell、tunnel-client、OpenSearch、Qdrant、Memgraph、Valkey) |
| cattle-fleet-system | Fleet |

## 生成した認証情報

パスワード、トークン、Cloudflare のトンネル ID などは `.openspoke/state.env` に
保存する。このファイルを失うと、同じ環境に対して install.sh をやり直すのが
難しくなる。安全な場所に控えておくこと。Git には入らない (.gitignore 済み)。

## 新しい版に更新するとき

```sh
git pull
bash install.sh all
```

configure が新しい写しを Gitea に push する。イメージのタグは `hub/source` の中身から
決まるので、ソースが変わったときだけ build がイメージを作り直す。Fleet は 1 分ごとに
Gitea を見ているので、push の後は自動で反映される。

カーネルや MCP サーバーのコードの多くは ConfigMap にあり、Pod が起動するときにだけ
読み込まれる。ConfigMap が変わったときは、Fleet が配った後に Pod を起動し直す。

```sh
kubectl -n rag-company1 rollout restart deploy/rag-backend-kernel
kubectl -n mcp rollout restart deploy/mcp-company1
```

Keycloak の管理者 (kcadmin) のパスワードを変えた後に実行すると、keycloak の段で
今のパスワードを尋ねられることがある。空のまま Enter を押すと、その設定を行わずに進む。

## うまくいかないとき

| 症状 | 確かめること |
|------|--------------|
| preflight で DNS のレコードがあると言われる | 同じホスト名が使われている。`HOST_PREFIX` を変える |
| port-forward がつながらない | ポート 13000 が使用中。`GITEA_PF_PORT=13001 bash install.sh all` |
| ビルドが失敗する | 表示されたログ。`kubectl -n openspoke-build get pods` と `kubectl -n openspoke-build logs <Pod> --all-containers` |
| Pod が Pending のまま | `kubectl -n <名前空間> describe pod <Pod>`。資源不足なら、ノードを足す |
| Pod が ImagePullBackOff | `https://openspoke-git.<ドメイン>/v2/` に届くか。`kubectl -n cloudflared logs deploy/cloudflared` |
| Fleet が配らない | `kubectl -n fleet-local get gitrepo,bundles`。`kubectl -n fleet-local describe gitrepo openspoke-hub` |
| spoke の段で「スポークが準備完了になりません」 | 表示されたインストーラーのログ。`kubectl -n rag-spoke get pods` と `kubectl -n rag-spoke describe pod <Pod>` |
| spoke の段で「ハブからスポークに届きません」 | `kubectl -n rag-spoke logs deploy/tunnel-client` と `kubectl -n mcp logs deploy/tunnel-server` |
| 画面でログインできない | `kubectl -n rag-company1 logs deploy/oauth2-proxy`。Keycloak の realm rag にクライアント rag-frontend1 があるか |
| Claude のコネクターで「サインインサービスが接続リクエストを拒否しました」と出る | Keycloak の realm rag に scope `claudeai` があるか。無ければ `bash install.sh keycloak` |
| Claude のコネクターでログイン画面が出ない | `https://openspoke-mcp.<ドメイン>/.well-known/oauth-protected-resource/mcp` が開けるか。`kubectl -n mcp logs deploy/mcp-company1` |
| Claude のコネクターでログインの後に「Claude のリクエストが拒否されました」と出る | `kubectl -n mcp logs deploy/mcp-company1 \| grep JWT`。`Token is missing the "aud" claim` なら scope `claudeai` の設定が足りない。`bash install.sh keycloak` の後、コネクターを切断してつなぎ直す |
| whoami で `realm_access.roles` に `openspoke_admin` が無い | 同上。`bash install.sh keycloak` の後、コネクターを切断してつなぎ直す |
| 画面のチャットで Claude の返事が来ない | `kubectl -n rag-company1 logs deploy/rag-backend-kernel \| grep CLAUDE`。`credentials store has no anthropic entry` なら、認証情報の画面で Anthropic のキーと「既定のスコープ」を確かめる |
| スポークのカーネルが `Init:CrashLoopBackOff` になる | `kubectl -n rag-spoke logs deploy/rag-backend-kernel -c download-models --previous` |

## 今の制約

- secret-share の保管役 2 つは、ハブのクラスターの中に置く。断片がすべて同じ
  クラスターにあるので、クラスターを丸ごと読まれると値が戻る。
- GKE Autopilot のように privileged の Pod を許さないクラスターでは、
  イメージのビルドができない。
- install.sh が入れるスポークは、ハブのクラスター自身の 1 つだけ。別のクラスターを
  スポークとして足す手順は [spoke-kubernetes.md](spoke-kubernetes.md) と
  [reverse-tunnel.md](reverse-tunnel.md) を参照。

## 消すとき

```sh
kubectl -n fleet-local delete gitrepo openspoke-hub
helm -n cattle-fleet-system uninstall fleet fleet-crd
kubectl delete namespace rag-company1 mcp milvus opensearch valkey rag memgraph \
  guardrails cloudflared pdf-converter secret-share keycloak gitea openspoke-build \
  openspoke-installer builder security rag-spoke
# 名前空間に属さないもの (スポークのインストーラーと、ハブの kubectl 用の権限)
kubectl delete clusterrole,clusterrolebinding -l openspoke.jp/installed-by=spoke-installer
kubectl delete clusterrole/spoke-installer clusterrolebinding/spoke-installer \
  clusterrolebinding/openspoke-hub-kubectl --ignore-not-found
```

ハブのクラスターのスポークだけを消すときは、上の `rag-spoke` と、ラベルで消す行だけを
実行し、ハブの台帳からも消す (画面のスポークの一覧、または MCP の道具 `spoke_delete`)。

PVC が消えるとデータも消える。Cloudflare のトンネルと DNS レコードは
ダッシュボードから消す (トンネル名は `openspoke-<HOST_PREFIX>-<ドメインの . を - にしたもの>`)。
