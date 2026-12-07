# 前提条件

OpenSpoke のハブを `install.sh` で導入する前に、次の 3 つを用意する。

1. Kubernetes クラスター
2. Cloudflare のドメインと API トークン
3. 作業マシン (install.sh を実行するマシン)

nginx-ingress、cert-manager、外部の Git サービス、外部のコンテナレジストリは要らない。
外部への公開は Cloudflare Tunnel が、Git とコンテナレジストリはクラスターの中の
Gitea が受け持つ。clone したこのリポジトリは、install.sh が作業用の写しをクラスターの
中の Gitea に push し、Fleet はそこから配るので、導入したハブが GitHub に触れることはない。
Anthropic API キーも導入には要らない (導入後に画面から設定する)。

## 1. Kubernetes クラスター

### 共通の要件

| 項目 | 要件 |
|------|------|
| Kubernetes | 1.28 以上 |
| 種類 | RKE2、GKE (Standard)、EKS、AKS、LKE のいずれか |
| CNI | 問わない (各環境の既定でよい) |
| StorageClass | 既定の StorageClass があること (無ければ openspoke.conf の `STORAGE_CLASS` で指定) |
| privileged の Pod | 許すこと。イメージのビルド (BuildKit) に使う。GKE Autopilot は許さないので使えない |
| 外向きの通信 | 下の「外向きの通信」を参照。内向きのポートを開ける必要はない |

### 大きさ

ハブの Pod が予約する量の合計は、CPU 約 10 コア、メモリ約 33 GiB。
install.sh の preflight は、割り当てできる量が CPU 12 コア、メモリ 40 GiB を
下回ると警告を出す。

| 構成 | ノード |
|------|--------|
| 最小 | 8 vCPU / 32 GB のノードを 2 台 (または 16 コア / 64 GB を 1 台) |
| 推奨 | 8 vCPU / 32 GB のノードを 3 台 |

GPU は要らない。ローカル LLM (Ollama の gemma2) は CPU で動く。

### ディスク

PVC の合計はおよそ 380 GiB になる。

| PVC | 大きさ | 用途 |
|-----|--------|------|
| minio-data-local | 100 GiB | Milvus のベクターデータ (silo-rust) |
| opensearch-data | 64 GiB | 知識ベース、全文検索、監査 |
| memgraph-data | 50 GiB | グラフ |
| ollama-models-local | 50 GiB | ローカル LLM のモデル |
| gitea-data | 50 GiB | Git リポジトリとコンテナイメージ |
| etcd-data (3 つ) | 各 10 GiB | Milvus のメタデータ |
| pulsar-data-local | 20 GiB | Milvus のメッセージ |
| postgresql | 10 GiB | Keycloak |
| secret-share | 1 GiB × 3 | 秘密分散の断片 |

このほか、イメージのビルド中に各ノードの一時領域を 20 GB ほど使う。

### 外向きの通信

クラスターのノードと Pod から、次へ HTTPS (443) で出られること。

- コンテナイメージ: `docker.io`、`quay.io`、`gcr.io`、`docker.gitea.com`
- ビルドの材料: `pypi.org`、`files.pythonhosted.org`、`download.pytorch.org`、
  `huggingface.co`、`registry.npmjs.org`、`crates.io`、`static.crates.io`、
  `deb.debian.org`、`dl-cdn.alpinelinux.org`
- モデル: `registry.ollama.ai`
- Cloudflare: cloudflared が Cloudflare に向けて TCP の **7844 番** で接続する。
  ファイアウォールで 7844 番の外向きを止めていると、トンネルがつながらない

### 環境ごとの準備

#### RKE2 (自前のマシン)

```sh
curl -sfL https://get.rke2.io | sh -
systemctl enable --now rke2-server
mkdir -p ~/.kube && cp /etc/rancher/rke2/rke2.yaml ~/.kube/config
export PATH=$PATH:/var/lib/rancher/rke2/bin
```

RKE2 には既定の StorageClass が無いので、local-path-provisioner を入れて既定にする。

```sh
kubectl apply -f https://raw.githubusercontent.com/rancher/local-path-provisioner/master/deploy/local-path-storage.yaml
kubectl patch storageclass local-path \
  -p '{"metadata":{"annotations":{"storageclass.kubernetes.io/is-default-class":"true"}}}'
```

local-path はノードのディスクに置くので、ノードが壊れるとデータも失う。
本番で耐障害性が要るなら Longhorn などに替える。

作業マシンが RKE2 のマシンとは別なら、`rke2.yaml` を写し、`server:` の
`127.0.0.1` をそのマシンの IP アドレスに書き換えて使う。

#### GKE

Standard クラスターを使う (Autopilot は privileged の Pod を許さないので使えない)。

```sh
gcloud container clusters create openspoke \
  --region asia-northeast1 --num-nodes 1 \
  --machine-type e2-standard-8 --disk-size 200
gcloud container clusters get-credentials openspoke --region asia-northeast1
```

`--num-nodes 1` はゾーンごとの台数なので、リージョンクラスターでは 3 台になる。
既定の StorageClass (`standard-rwo`) がそのまま使える。

#### EKS

```sh
eksctl create cluster --name openspoke --region ap-northeast-1 \
  --node-type m6i.2xlarge --nodes 2 --node-volume-size 200
eksctl create addon --cluster openspoke --name aws-ebs-csi-driver
```

EKS は EBS CSI ドライバーのアドオンが無いと PVC が作れない。アドオンに
EBS を操作する IAM の権限を付けることも忘れないこと (eksctl の
`--service-account-role-arn`、または Pod Identity)。既定の StorageClass が
無い場合は gp3 の StorageClass を作って既定にする。

#### AKS

```sh
az aks create -g openspoke-rg -n openspoke \
  --node-vm-size Standard_D8s_v5 --node-count 2 --node-osdisk-size 200
az aks get-credentials -g openspoke-rg -n openspoke
```

既定の StorageClass (`managed-csi`) がそのまま使える。

#### LKE (Linode / Akamai Cloud)

```sh
linode-cli lke versions-list            # 使える Kubernetes の版を確かめる
linode-cli lke cluster-create --label openspoke --region jp-osa \
  --k8s_version <上で確かめた版> \
  --node_pools.type g6-standard-8 --node_pools.count 2
linode-cli lke kubeconfig-view <クラスター ID> --text --no-headers | base64 -d > ~/.kube/openspoke
export KUBECONFIG=~/.kube/openspoke
```

`g6-standard-8` は 8 vCPU / 32 GB。CPU を専有させたいときは `g6-dedicated-16`
(16 vCPU / 32 GB) を使う。`g6-dedicated-8` はメモリーが 16 GB しかないので足りない。

既定の StorageClass (`linode-block-storage-retain`) がそのまま使える。
ブロックストレージは PVC ごとに課金されるので、上の「ディスク」の量を見込んでおく。

## 2. Cloudflare

### ドメイン

DNS を Cloudflare で管理しているドメイン (Cloudflare の「ゾーン」) が 1 つ要る。
持っていなければ Cloudflare Registrar で取得すると、そのまま使える。

install.sh は次のホスト名を作る (`HOST_PREFIX` が既定の `openspoke` のとき)。

| ホスト名 | 用途 |
|----------|------|
| `openspoke-llm.<ドメイン>` | 画面 |
| `openspoke-auth.<ドメイン>` | 認証 (Keycloak) |
| `openspoke-mcp.<ドメイン>` | MCP エンドポイント |
| `openspoke-git.<ドメイン>` | コンテナレジストリ (ノードがイメージを取りに来る口) |

`llm.openspoke.<ドメイン>` のような 2 段のサブドメインにしないのは、Cloudflare の
無料の証明書が 1 段目のサブドメインまでしか守らないため。
同じ名前の DNS レコードが既にあると、install.sh は壊さないように止まる。

### API トークン

次の 3 つの権限を持つトークンを作る。

| 種類 | 対象 | 権限 |
|------|------|------|
| アカウント (Account) | Cloudflare Tunnel | 編集 (Edit) |
| ゾーン (Zone) | DNS | 編集 (Edit) |
| ゾーン (Zone) | ゾーン (Zone) | 読み取り (Read) |

作り方:

1. Cloudflare にログインした状態で、次のリンクを開く。3 つの権限が入った状態で
   トークンの作成画面が開く。

   <https://dash.cloudflare.com/profile/api-tokens?permissionGroupKeys=%5B%7B%22key%22%3A%22argotunnel%22%2C%22type%22%3A%22edit%22%7D%2C%7B%22key%22%3A%22dns%22%2C%22type%22%3A%22edit%22%7D%2C%7B%22key%22%3A%22zone%22%2C%22type%22%3A%22read%22%7D%5D&accountId=%2A&zoneId=all&name=OpenSpoke>

2. 権限の欄 (Permissions) に、上の表の 3 行がそろっているか確かめる。
   Cloudflare は分からない項目を黙って捨てるので、足りない行があれば
   「+ Add more」で足す。
3. 対象のゾーンの欄 (Zone Resources) で「Specific zone」を選び、使うドメインを選ぶ
   (「All zones」のままでも動くが、絞っておくほうが安全)。
4. 「Continue to summary」→「Create Token」の順に押す。
5. 表示されたトークンを、`bash install.sh all` が尋ねたときに貼り付ける。
   トークンはこの画面でしか表示されない。

リンクが開けないときは、ダッシュボードの右上の人の形のアイコンから
「My Profile」→「API Tokens」→「Create Token」→「Create Custom Token」と進み、
上の表の 3 行を自分で選ぶ (画面を日本語にしている場合は、同じ位置の項目を選ぶ)。

権限が足りないと、install.sh の最初の確認 (preflight) が、どの権限が足りないかを
表示して止まる。

## 3. 作業マシン

install.sh を実行するマシン。Linux、macOS、Windows の WSL のどれでもよい。
クラスターに kubectl でつながればよく、クラスターの中にある必要はない。

| 道具 | 用途 |
|------|------|
| bash | install.sh (macOS 標準の bash 3.2 でも動く) |
| kubectl | クラスターの操作 |
| helm | Fleet の導入 |
| git | 作業用の写しを Gitea に push |
| curl | Cloudflare API と動作確認 |
| openssl | パスワードと鍵の生成 |
| python3 | マニフェストの変換 (PyYAML が無ければ install.sh が仮想環境に入れる) |

Docker は要らない。イメージはクラスターの中でビルドする。

### Debian / Ubuntu

```sh
sudo apt update
sudo apt install -y git curl openssl python3 python3-yaml ca-certificates

# kubectl (apt には無いので公式の配布元から入れる)
ARCH=$(dpkg --print-architecture)
curl -LO "https://dl.k8s.io/release/$(curl -Ls https://dl.k8s.io/release/stable.txt)/bin/linux/$ARCH/kubectl"
sudo install -m 0755 kubectl /usr/local/bin/kubectl && rm kubectl

# helm
curl -fsSL https://raw.githubusercontent.com/helm/helm/main/scripts/get-helm-3 | bash
```

`python3-yaml` を入れておくこと。入れないと install.sh が仮想環境を作ろうとするが、
Debian と Ubuntu は `python3-venv` が無いと仮想環境を作れないので止まる。

### macOS

```sh
brew install kubectl helm git python
```

### Windows

install.sh は bash で書いてあるので、PowerShell では動かない。WSL2 に Ubuntu を
入れ (`wsl --install -d Ubuntu`)、その中で上の「Debian / Ubuntu」の手順を行う。
clone は必ず WSL の中 (ホームディレクトリの下) で行うこと。Windows 側
(`/mnt/c/...`) で clone すると改行が CRLF に変わり、bash が読めなくなる。

### クラスターにつながるか確かめる

kubeconfig を `~/.kube/config` に置き (別の場所なら `KUBECONFIG` で指す)、
次の 2 つを確かめる。

```sh
kubectl get nodes          # ノードがすべて Ready か
kubectl get storageclass   # (default) が付いたものがあるか
```
