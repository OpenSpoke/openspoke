# docs/installation/

ハブの導入は `install.sh` で行う。次の 2 つを順に読めばよい。

- [prerequisites.md](prerequisites.md) — 前提条件 (Kubernetes クラスター、
  Cloudflare のドメインと API トークン、作業マシン、リポジトリを読む権限)。
  RKE2、GKE、EKS、AKS、LKE ごとのクラスターの用意のしかた
- [hub.md](hub.md) — `bash install.sh all` による導入、各段の中身、
  更新のしかた、うまくいかないとき

別のクラスターをスポークとして足すとき:

- [spoke-kubernetes.md](spoke-kubernetes.md) — Kubernetes スポークの導入
- [reverse-tunnel.md](reverse-tunnel.md) — ハブとスポークをつなぐリバーストンネル
