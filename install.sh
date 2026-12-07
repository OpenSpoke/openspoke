#!/usr/bin/env bash
#
# OpenSpoke インストーラー
#
#   bash install.sh all
#
# 最初にドメイン名や Cloudflare のトークンなどを尋ね、openspoke.conf に保存する。
# 2 回目からは保存した値を表示するので、変えないものは Enter で進める (トークンは表示しない)。
# 尋ねずに進めたいときは OPENSPOKE_NONINTERACTIVE=1 を付ける (openspoke.conf を先に書いておく)。
#
# 段ごとに実行することもできる (途中で止まったら、その段からやり直せる)。
#   bash install.sh config      設定 (ドメイン名、トークン、クラスターの名前など) を尋ねて保存する
#   bash install.sh preflight   前提条件を確かめる (クラスター、StorageClass、Cloudflare、DNS)
#   bash install.sh namespaces  名前空間を作る
#   bash install.sh secrets     パスワードや鍵を作って Secret にする
#   bash install.sh gitea       Git サーバー兼コンテナレジストリ (Gitea) を立てる
#   bash install.sh cloudflare  Cloudflare Tunnel と DNS を作り、cloudflared を立てる
#   bash install.sh configure   マニフェストをこの環境向けに直して Gitea に push する
#   bash install.sh build       クラスターの中でイメージをビルドして Gitea に入れる
#   bash install.sh keycloak    Keycloak を立てて realm rag を取り込む
#   bash install.sh storage     データストアの PVC を作る
#   bash install.sh fleet       Fleet を入れて、Gitea のリポジトリからハブを配らせる
#   bash install.sh holders     secret-share の保管役を立てる
#   bash install.sh models      Ollama にモデルを取り込む
#   bash install.sh verify      すべての Pod の起動と外からの接続を確かめる
#   bash install.sh spoke       ハブのクラスターにスポークを入れ、ハブに登録する
#   bash install.sh info        URL と初期の認証情報を表示する
#
# 作業マシンに要るもの: bash、kubectl、helm、git、curl、openssl、python3
# (PyYAML が無ければ .openspoke/venv に自動で入れる)
#
# 生成したパスワードやトークンは .openspoke/state.env に保存する。
# このディレクトリは Git に入れないこと (.gitignore 済み)。失うとやり直しが面倒になるので保管しておく。

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_DIR="$ROOT/install"
CONF_FILE="${OPENSPOKE_CONF:-$ROOT/openspoke.conf}"
STATE_DIR="$ROOT/.openspoke"
STATE_FILE="$STATE_DIR/state.env"
WORK_REPO="$STATE_DIR/repo"
TOOL="$INSTALL_DIR/openspoke_tool.py"

# ---- 使う外部のイメージと chart (ここを変えれば版を上げられる)
GITEA_IMAGE="docker.gitea.com/gitea:1.25.3-rootless"
BUILDKIT_IMAGE="moby/buildkit:v0.32.2"
OAUTH2_PROXY_IMAGE="quay.io/oauth2-proxy/oauth2-proxy:v7.15.3"
GIT_IMAGE="alpine/git:2.45.2"
CURL_IMAGE="curlimages/curl:8.11.1"
FLEET_HELM_REPO="https://rancher.github.io/fleet-helm-charts/"

# ---- 固定の名前
GITEA_ORG="openspoke"
GITEA_REPO="openspoke"
GITEA_USER="openspoke-admin"
GITEA_SVC="gitea-http.gitea.svc.cluster.local:3000"
GITEA_PF_PORT="${GITEA_PF_PORT:-13000}"
PULL_SECRET_NAME="openspoke-registry"
KEYCLOAK_ADMIN_USER="kcadmin"

# Fleet で配るハブのモジュール (hub/manifests/ の下)
HUB_MODULES="rag-hub kernel kernel2 kernel-frontend mcp task-worker pdf-converter sysml-validator secret-share tunnel-server spoke-probe nodes-aggregator fleet-state-publisher builder security"

# ハブのクラスターに入れるスポーク (同居スポーク)。tunnel-server の口は
# install/openspoke_tool.py の LOCAL_SPOKE_* と揃えること。
LOCAL_SPOKE_ID="spoke-0001"
LOCAL_SPOKE_PORT=10001
LOCAL_SPOKE_API_PORT=10011

# Fleet のバンドルに入っておらず、先に作っておく PVC (hub/manifests.static/ の下)
STATIC_PVCS="
hub/manifests.static/milvus/PersistentVolumeClaims/minio-data-local.yaml
hub/manifests.static/opensearch/PersistentVolumeClaims/opensearch-data.yaml
hub/manifests.static/memgraph/PersistentVolumeClaims/memgraph-data.yaml
hub/manifests.static/rag/PersistentVolumeClaims/ollama-models-local.yaml
"

# 作る名前空間
NAMESPACES="rag-company1 mcp milvus opensearch valkey rag memgraph guardrails cloudflared pdf-converter secret-share keycloak gitea openspoke-build openspoke-installer builder security"

# クラスターの中でビルドするイメージ: 名前 ビルドの場所 Dockerfile
IMAGES="
rag-backend-cpu-offline hub/source/backend-frontend Dockerfile.backend.cpu
openspoke-frontend hub/source/kernel-frontend2 Dockerfile
rag-mcp-server hub/source/mcp Dockerfile
pdf-converter hub/source/pdf-converter Dockerfile
openspoke-secret-share hub/source/secret-share Dockerfile
sysml-validator hub/source/sysml-validator Dockerfile
silo-rust hub/source/silo-rust Dockerfile.build
mc-rust hub/source/mc-rust Dockerfile.build
openspoke-tunnel-server hub/source/tunnel-server Dockerfile
openspoke-tunnel-client spoke/images/tunnel-client Dockerfile
openspoke-vuln-scanner hub/source/vuln-scanner Dockerfile
openspoke-spoke-installer spoke-installer Dockerfile
"

# macOS の tar が ._ ファイルを混ぜないように
export COPYFILE_DISABLE=1

# ------------------------------------------------------------------ 表示

if [ -t 1 ]; then
  C_B=$'\033[1m'; C_G=$'\033[32m'; C_Y=$'\033[33m'; C_R=$'\033[31m'; C_0=$'\033[0m'
else
  C_B=""; C_G=""; C_Y=""; C_R=""; C_0=""
fi
step() { printf '\n%s== %s ==%s\n' "$C_B" "$*" "$C_0"; }
info() { printf '   %s\n' "$*"; }
ok()   { printf '   %s✓%s %s\n' "$C_G" "$C_0" "$*"; }
warn() { printf '   %s!%s %s\n' "$C_Y" "$C_0" "$*" >&2; }
die()  { printf '\n%s✗ %s%s\n' "$C_R" "$*" "$C_0" >&2; exit 1; }

# ------------------------------------------------------------------ 設定と状態

load_conf() {
  [ -f "$CONF_FILE" ] || die "設定ファイルがありません: $CONF_FILE
   bash install.sh config で設定してください"
  # shellcheck disable=SC1090
  . "$CONF_FILE"
  DOMAIN="${DOMAIN:-}"
  CLOUDFLARE_API_TOKEN="${CLOUDFLARE_API_TOKEN:-}"
  [ -n "$DOMAIN" ] || die "ドメイン名が設定されていません。bash install.sh config で設定してください"
  [ -n "$CLOUDFLARE_API_TOKEN" ] || die "Cloudflare のトークンが設定されていません。bash install.sh config で設定してください"
  printf '%s' "$DOMAIN" | grep -Eq '^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$' \
    || die "DOMAIN の形が正しくありません: $DOMAIN (小文字のドメイン名を書いてください)"
  HOST_PREFIX="${HOST_PREFIX:-openspoke}"
  printf '%s' "$HOST_PREFIX" | grep -Eq '^[a-z0-9]([a-z0-9-]*[a-z0-9])?$' \
    || die "HOST_PREFIX の形が正しくありません: $HOST_PREFIX"
  # ハブのクラスターの名前 (ハブの台帳と kubeconfig の登録に使う)
  HUB_CLUSTER_NAME="${HUB_CLUSTER_NAME:-$HOST_PREFIX-hub}"
  printf '%s' "$HUB_CLUSTER_NAME" | grep -Eq '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$' \
    || die "HUB_CLUSTER_NAME の形が正しくありません: $HUB_CLUSTER_NAME (小文字の英数字とハイフン、63 文字まで)"
  STORAGE_CLASS="${STORAGE_CLASS:-}"
  ADMIN_USERNAME="${ADMIN_USERNAME:-admin}"
  ADMIN_EMAIL="${ADMIN_EMAIL:-admin@$DOMAIN}"
  FLEET_VERSION="${FLEET_VERSION:-0.15.1}"
  CLOUDFLARE_ACCOUNT_ID="${CLOUDFLARE_ACCOUNT_ID:-}"

  # Cloudflare の無料の証明書が守るのは 1 段目のサブドメインまでなので、
  # llm.openspoke.example.com ではなく openspoke-llm.example.com の形にする。
  LLM_HOST="$HOST_PREFIX-llm.$DOMAIN"
  AUTH_HOST="$HOST_PREFIX-auth.$DOMAIN"
  MCP_HOST="$HOST_PREFIX-mcp.$DOMAIN"
  GIT_HOST="$HOST_PREFIX-git.$DOMAIN"
  HUB_HOST="$HOST_PREFIX-hub.$DOMAIN"
  REGISTRY="$GIT_HOST/$GITEA_ORG"

  mkdir -p "$STATE_DIR"
  chmod 700 "$STATE_DIR"
  [ -f "$STATE_FILE" ] || : > "$STATE_FILE"
  chmod 600 "$STATE_FILE"
  # shellcheck disable=SC1090
  . "$STATE_FILE"
}

state_get() { eval "printf '%s' \"\${$1:-}\""; }

state_set() {
  local key="$1" value="$2" tmp
  tmp="$(mktemp "$STATE_DIR/state.XXXXXX")"
  grep -v "^$key=" "$STATE_FILE" > "$tmp" || true
  printf "%s='%s'\n" "$key" "$value" >> "$tmp"
  mv "$tmp" "$STATE_FILE"
  chmod 600 "$STATE_FILE"
  printf -v "$key" '%s' "$value"
}

gen_hex() { openssl rand -hex "${1:-24}"; }

ensure_state() {
  local k
  for k in S3_SECRET_KEY MCP_API_KEY OAUTH2_CLIENT_SECRET MCP_CLIENT_SECRET ADMIN_API_CLIENT_SECRET \
           KEYCLOAK_ADMIN_PASSWORD KC_DB_PASSWORD ADMIN_PASSWORD GITEA_ADMIN_PASSWORD; do
    [ -n "$(state_get "$k")" ] || state_set "$k" "$(gen_hex 24)"
  done
  # oauth2-proxy の cookie の鍵は 16 / 24 / 32 バイトのどれか
  [ -n "$(state_get OAUTH2_COOKIE_SECRET)" ] || state_set OAUTH2_COOKIE_SECRET "$(gen_hex 16)"
  # 同居スポークのトンネルのトークンと、スポークの MCP と node-shell の間の鍵
  [ -n "$(state_get SPOKE_TUNNEL_TOKEN)" ] || state_set SPOKE_TUNNEL_TOKEN "$(gen_hex 32)"
  [ -n "$(state_get NODE_SHELL_API_KEY)" ] || state_set NODE_SHELL_API_KEY "$(gen_hex 24)"
}

need_state() {
  local k
  for k in "$@"; do
    [ -n "$(state_get "$k")" ] || die "$k がまだありません。前の段から順に実行してください (bash install.sh all)"
  done
}

# ------------------------------------------------------------------ Python の補助道具

PY=""
ensure_python() {
  [ -n "$PY" ] && return 0
  command -v python3 >/dev/null 2>&1 || die "python3 が見つかりません"
  if python3 -c 'import yaml' 2>/dev/null; then
    PY=python3
    return 0
  fi
  if [ ! -x "$STATE_DIR/venv/bin/python" ]; then
    info "PyYAML を入れるため、作業用の Python 環境を作ります ($STATE_DIR/venv)"
    if ! python3 -m venv "$STATE_DIR/venv" ||
       ! "$STATE_DIR/venv/bin/pip" install --quiet pyyaml; then
      rm -rf "$STATE_DIR/venv"
      die "PyYAML を用意できませんでした。Debian / Ubuntu なら sudo apt install python3-yaml、macOS なら pip3 install pyyaml で入れてから、やり直してください"
    fi
  fi
  PY="$STATE_DIR/venv/bin/python"
}

tool() {
  ensure_python
  REGISTRY="$REGISTRY" IMAGE_TAG="${IMAGE_TAG:-}" OAUTH2_PROXY_IMAGE="$OAUTH2_PROXY_IMAGE" \
  LLM_HOST="$LLM_HOST" AUTH_HOST="$AUTH_HOST" MCP_HOST="$MCP_HOST" GIT_HOST="$GIT_HOST" HUB_HOST="$HUB_HOST" \
  S3_SECRET_KEY="${S3_SECRET_KEY:-}" STORAGE_CLASS="$STORAGE_CLASS" ADMIN_USERNAME="$ADMIN_USERNAME" \
  PULL_SECRET_NAME="$PULL_SECRET_NAME" HUB_CLUSTER_NAME="$HUB_CLUSTER_NAME" \
    "$PY" "$TOOL" "$@"
}

# ------------------------------------------------------------------ Kubernetes

render() {
  sed -e "s|__DOMAIN__|$DOMAIN|g" \
      -e "s|__LLM_HOST__|$LLM_HOST|g" \
      -e "s|__AUTH_HOST__|$AUTH_HOST|g" \
      -e "s|__MCP_HOST__|$MCP_HOST|g" \
      -e "s|__GIT_HOST__|$GIT_HOST|g" \
      -e "s|__HUB_HOST__|$HUB_HOST|g" \
      -e "s|__REGISTRY__|$REGISTRY|g" \
      -e "s|__IMAGE_TAG__|${IMAGE_TAG:-}|g" \
      -e "s|__GITEA_IMAGE__|$GITEA_IMAGE|g" \
      -e "s|__BUILDKIT_IMAGE__|$BUILDKIT_IMAGE|g" \
      -e "s|__GIT_IMAGE__|$GIT_IMAGE|g" \
      -e "s|__CURL_IMAGE__|$CURL_IMAGE|g" \
      -e "s|__SECRET_SHARE_PUBKEY__|${SECRET_SHARE_PUBKEY:-}|g" \
      "$@"
}

storage_filter() {
  if [ -n "$STORAGE_CLASS" ]; then tool storage-class; else cat; fi
}

apply_tpl() {
  render "$1" | storage_filter | kubectl apply -f - >/dev/null
}

ksecret() {
  local ns="$1" name="$2"
  shift 2
  kubectl -n "$ns" create secret generic "$name" "$@" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
}

wait_rollout() {
  local ns="$1" res="$2" timeout="${3:-600s}"
  kubectl -n "$ns" rollout status "$res" --timeout="$timeout" >/dev/null 2>&1 \
    || die "$ns の $res が準備完了になりません。kubectl -n $ns describe $res と kubectl -n $ns get pods で原因を確かめてください"
}

# 指定した秒数のうちにリソースができるのを待つ
wait_exists() {
  local ns="$1" kind="$2" name="$3" limit="$4" waited=0
  set -- get "$kind" "$name"
  [ -n "$ns" ] && set -- -n "$ns" "$@"
  until kubectl "$@" >/dev/null 2>&1; do
    [ "$waited" -ge "$limit" ] && return 1
    sleep 5
    waited=$((waited + 5))
  done
}

# Job の完了を待つ。失敗したらログを出して止まる。
# job_state NS JOB → succeeded / failed / active / none (途中で止めた後の再開に使う)
job_state() {
  local s f
  if ! kubectl -n "$1" get job "$2" >/dev/null 2>&1; then
    printf 'none'
    return 0
  fi
  s="$(kubectl -n "$1" get job "$2" -o jsonpath='{.status.succeeded}' 2>/dev/null || true)"
  f="$(kubectl -n "$1" get job "$2" -o jsonpath='{.status.failed}' 2>/dev/null || true)"
  if [ "${s:-0}" -ge 1 ] 2>/dev/null; then printf 'succeeded'
  elif [ "${f:-0}" -ge 1 ] 2>/dev/null; then printf 'failed'
  else printf 'active'
  fi
}

wait_jobs() {
  local ns="$1" limit="$2" pending="$3" deadline next item job label s f
  deadline=$(( $(date +%s) + limit ))
  while [ -n "$pending" ]; do
    next=""
    for item in $pending; do
      job="${item%%:*}"
      label="${item#*:}"
      s="$(kubectl -n "$ns" get job "$job" -o jsonpath='{.status.succeeded}' 2>/dev/null || true)"
      f="$(kubectl -n "$ns" get job "$job" -o jsonpath='{.status.failed}' 2>/dev/null || true)"
      if [ "${s:-0}" -ge 1 ] 2>/dev/null; then
        ok "$label"
      elif [ "${f:-0}" -ge 1 ] 2>/dev/null; then
        kubectl -n "$ns" logs "job/$job" --all-containers --tail=80 >&2 || true
        die "$label が失敗しました (上のログ、または kubectl -n $ns logs job/$job --all-containers)"
      else
        next="$next $item"
      fi
    done
    pending="${next# }"
    [ -z "$pending" ] && break
    [ "$(date +%s)" -gt "$deadline" ] && die "時間内に終わりません: $pending"
    info "待っています: $(printf '%s' "$pending" | sed -e 's/[^ ]*://g')"
    sleep 20
  done
}

# ------------------------------------------------------------------ Gitea

PF_PID=""
cleanup() {
  if [ -n "$PF_PID" ]; then kill "$PF_PID" 2>/dev/null || true; fi
}
trap cleanup EXIT

GITEA_LOCAL="http://127.0.0.1:$GITEA_PF_PORT"

gitea_pf_start() {
  if [ -n "$PF_PID" ] && kill -0 "$PF_PID" 2>/dev/null; then return 0; fi
  kubectl -n gitea port-forward svc/gitea-http "$GITEA_PF_PORT:3000" > "$STATE_DIR/port-forward.log" 2>&1 &
  PF_PID=$!
  local i=0
  until curl -sf "$GITEA_LOCAL/api/healthz" >/dev/null 2>&1; do
    i=$((i + 1))
    [ "$i" -gt 30 ] && die "Gitea への port-forward がつながりません ($STATE_DIR/port-forward.log を確かめてください。ポート $GITEA_PF_PORT が使用中なら GITEA_PF_PORT=13001 のように変えて実行)"
    sleep 1
  done
}

# gitea_api METHOD PATH [JSON]  → HTTP の状態を返し、本文は $STATE_DIR/gitea.out に置く
gitea_api() {
  local method="$1" path="$2" data="${3:-}"
  if [ -n "$data" ]; then
    curl -sS -o "$STATE_DIR/gitea.out" -w '%{http_code}' -X "$method" \
      -H "Authorization: token $GITEA_TOKEN" -H 'Content-Type: application/json' \
      --data "$data" "$GITEA_LOCAL/api/v1$path"
  else
    curl -sS -o "$STATE_DIR/gitea.out" -w '%{http_code}' -X "$method" \
      -H "Authorization: token $GITEA_TOKEN" "$GITEA_LOCAL/api/v1$path"
  fi
}

gitea_cli() {
  kubectl -n gitea exec deploy/gitea -- gitea "$@"
}

# ------------------------------------------------------------------ Cloudflare

CF_API="https://api.cloudflare.com/client/v4"

cf() {
  local method="$1" path="$2" data="${3:-}" body
  if [ -n "$data" ]; then
    body="$(curl -sS -X "$method" -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" \
      -H 'Content-Type: application/json' --data "$data" "$CF_API$path")" \
      || die "Cloudflare API に届きません ($method $path)"
  else
    body="$(curl -sS -X "$method" -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" "$CF_API$path")" \
      || die "Cloudflare API に届きません ($method $path)"
  fi
  if [ "$(printf '%s' "$body" | tool json-get success)" != "true" ]; then
    die "Cloudflare API が失敗しました ($method $path): $(printf '%s' "$body" | tool json-get errors)"
  fi
  printf '%s' "$body"
}

CF_TOKEN_URL='https://dash.cloudflare.com/profile/api-tokens?permissionGroupKeys=%5B%7B%22key%22%3A%22argotunnel%22%2C%22type%22%3A%22edit%22%7D%2C%7B%22key%22%3A%22dns%22%2C%22type%22%3A%22edit%22%7D%2C%7B%22key%22%3A%22zone%22%2C%22type%22%3A%22read%22%7D%5D&accountId=%2A&zoneId=all&name=OpenSpoke'

# cf_ok METHOD PATH → Cloudflare API が成功を返せば 0 (止まらない。権限の確かめに使う)
cf_ok() {
  local body
  body="$(curl -sS -X "$1" -H "Authorization: Bearer $CLOUDFLARE_API_TOKEN" "$CF_API$2" 2>/dev/null)" || return 1
  [ "$(printf '%s' "$body" | tool json-get success)" = "true" ]
}

cf_account() {
  if [ -n "$CLOUDFLARE_ACCOUNT_ID" ]; then printf '%s' "$CLOUDFLARE_ACCOUNT_ID"; else printf '%s' "${CF_ACCOUNT_ID:-}"; fi
}

# DNS のレコードを調べる。check のときは確かめるだけ。
# 既にトンネル以外を指すレコードがあれば、利用者のものを壊さないよう止まる。
dns_upsert() {
  local host="$1" target="$2" mode="${3:-apply}" body id type content
  body="$(cf GET "/zones/$CF_ZONE_ID/dns_records?name=$host")"
  id="$(printf '%s' "$body" | tool json-get result.0.id)"
  type="$(printf '%s' "$body" | tool json-get result.0.type)"
  content="$(printf '%s' "$body" | tool json-get result.0.content)"
  if [ -n "$id" ]; then
    if [ "$type" != "CNAME" ] || ! printf '%s' "$content" | grep -q '\.cfargotunnel\.com$'; then
      die "$host には既に別の DNS レコード ($type $content) があります。
   openspoke.conf の HOST_PREFIX を変えるか、そのレコードを消してから実行してください"
    fi
  fi
  [ "$mode" = "check" ] && return 0
  if [ -z "$id" ]; then
    cf POST "/zones/$CF_ZONE_ID/dns_records" "$(tool dns-record "$host" "$target")" >/dev/null
    ok "DNS: $host を作成"
  else
    cf PUT "/zones/$CF_ZONE_ID/dns_records/$id" "$(tool dns-record "$host" "$target")" >/dev/null
    ok "DNS: $host を更新"
  fi
}

http_code() {
  curl -s -o /dev/null -w '%{http_code}' --max-time 15 "$1" || true
}

# 外から URL に届くまで待つ (DNS の反映とトンネルの接続に少しかかる)
wait_http() {
  local url="$1" want="$2" limit="${3:-300}" waited=0 code
  while :; do
    code="$(http_code "$url")"
    case " $want " in *" $code "*) return 0 ;; esac
    [ "$waited" -ge "$limit" ] && { warn "$url が $code を返しています (期待 $want)"; return 1; }
    sleep 10
    waited=$((waited + 10))
  done
}

# ------------------------------------------------------------------ 段

cmd_preflight() {
  step "前提条件の確認"
  local t ctx minor n cpu mem sc host
  for t in kubectl helm git curl openssl python3; do
    command -v "$t" >/dev/null 2>&1 || die "$t が見つかりません。作業マシンに入れてください"
  done
  ensure_python
  ok "作業マシンの道具 (Python: $PY)"

  kubectl get nodes >/dev/null 2>&1 || die "kubectl でクラスターにつながりません。KUBECONFIG と kubectl config current-context を確かめてください"
  ctx="$(kubectl config current-context 2>/dev/null || echo '(不明)')"
  minor="$(kubectl version -o json 2>/dev/null | tool json-get serverVersion.minor | tr -dc '0-9')"
  [ -n "$minor" ] && [ "$minor" -lt 28 ] && die "Kubernetes 1.28 以上が要ります (今は 1.$minor)"
  ok "クラスター: $ctx (Kubernetes 1.${minor:-?})"
  [ -n "$minor" ] && state_set K8S_MINOR "$minor"

  read -r n cpu mem < <(kubectl get nodes -o json | tool capacity)
  ok "使えるノード: $n 台、CPU $cpu コア、メモリ $mem GiB"
  if awk -v c="$cpu" -v m="$mem" 'BEGIN { exit !(c < 12 || m < 40) }'; then
    warn "CPU 12 コア、メモリ 40 GiB より少ないので、Pod の一部が配置されない恐れがあります"
  fi

  if [ -n "$STORAGE_CLASS" ]; then
    kubectl get storageclass "$STORAGE_CLASS" >/dev/null 2>&1 || die "StorageClass $STORAGE_CLASS がありません"
    ok "StorageClass: $STORAGE_CLASS (openspoke.conf で指定)"
  else
    sc="$(kubectl get storageclass -o json | tool default-sc)"
    [ -n "$sc" ] || die "既定の StorageClass がありません。用意するか、openspoke.conf の STORAGE_CLASS に名前を書いてください"
    ok "StorageClass: $sc (クラスターの既定)"
  fi

  cf_ok GET /user/tokens/verify \
    || die "Cloudflare の API トークンが有効ではありません。openspoke.conf の CLOUDFLARE_API_TOKEN を確かめてください (作り方: docs/installation/prerequisites.md)"
  local zones
  zones="$(cf GET "/zones?name=$DOMAIN")"
  CF_ZONE_ID="$(printf '%s' "$zones" | tool json-get result.0.id)"
  if [ -z "$CF_ZONE_ID" ]; then
    warn "トークンに「ゾーン / ゾーン / 読み取り」の権限が無いか、対象のゾーンに $DOMAIN が入っていません"
    die "Cloudflare に $DOMAIN のゾーンが見つかりません。トークンを作り直すときは次を開いてください: $CF_TOKEN_URL"
  fi
  state_set CF_ZONE_ID "$CF_ZONE_ID"
  state_set CF_ACCOUNT_ID "$(printf '%s' "$zones" | tool json-get result.0.account.id)"
  cf_ok GET "/zones/$CF_ZONE_ID/dns_records?per_page=1" \
    || die "トークンに「ゾーン / DNS / 編集」の権限がありません。トークンを作り直すときは次を開いてください: $CF_TOKEN_URL"
  cf_ok GET "/accounts/$(cf_account)/cfd_tunnel?per_page=1" \
    || die "トークンに「アカウント / Cloudflare Tunnel / 編集」の権限がありません。トークンを作り直すときは次を開いてください: $CF_TOKEN_URL"
  ok "Cloudflare: ゾーン $DOMAIN"
  for host in "$LLM_HOST" "$AUTH_HOST" "$MCP_HOST" "$GIT_HOST"; do
    dns_upsert "$host" "" check
  done
  ok "使うホスト名: $LLM_HOST $AUTH_HOST $MCP_HOST $GIT_HOST"
}

cmd_namespaces() {
  step "名前空間"
  local ns
  for ns in $NAMESPACES; do
    kubectl create namespace "$ns" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
  done
  ok "$NAMESPACES"
}

cmd_secrets() {
  step "Secret"
  ensure_state
  ksecret rag-company1 mcp-api-key --from-literal=api-key="$MCP_API_KEY"
  ksecret mcp mcp-api-key --from-literal=api-key="$MCP_API_KEY"
  ksecret mcp keycloak-client-secret --from-literal=client-secret="$MCP_CLIENT_SECRET"
  ksecret rag-company1 oauth2-proxy-secret \
    --from-literal=cookie-secret="$OAUTH2_COOKIE_SECRET" --from-literal=client-secret="$OAUTH2_CLIENT_SECRET"
  ksecret rag-company1 keycloak-admin-api-secret --from-literal=client-secret="$ADMIN_API_CLIENT_SECRET"
  ksecret keycloak keycloak-secret \
    --from-literal=KEYCLOAK_ADMIN="$KEYCLOAK_ADMIN_USER" --from-literal=KEYCLOAK_ADMIN_PASSWORD="$KEYCLOAK_ADMIN_PASSWORD" \
    --from-literal=KC_DB_USERNAME=keycloak --from-literal=KC_DB_PASSWORD="$KC_DB_PASSWORD"
  ksecret keycloak postgresql-secret \
    --from-literal=POSTGRES_USER=keycloak --from-literal=POSTGRES_PASSWORD="$KC_DB_PASSWORD" --from-literal=POSTGRES_DB=keycloak
  # tunnel-server が受け付けるスポーク。形式は spoke-id:口@行き先;口@行き先:トークン
  ksecret mcp tunnel-server-spokes \
    --from-literal=spokes="$LOCAL_SPOKE_ID:$LOCAL_SPOKE_PORT@default;$LOCAL_SPOKE_API_PORT@apiserver:$SPOKE_TUNNEL_TOKEN"
  ok "パスワードと鍵を作り、Secret にした (控えは $STATE_FILE)"
}

cmd_gitea() {
  step "Gitea (Git サーバー兼コンテナレジストリ)"
  need_state GITEA_ADMIN_PASSWORD
  apply_tpl "$INSTALL_DIR/manifests/gitea.yaml"
  wait_rollout gitea deploy/gitea 600s
  ok "Gitea が起動した"

  if ! gitea_cli admin user list 2>/dev/null | awk 'NR > 1 { print $2 }' | grep -qx "$GITEA_USER"; then
    gitea_cli admin user create --admin --username "$GITEA_USER" --password "$GITEA_ADMIN_PASSWORD" \
      --email "$GITEA_USER@$DOMAIN" --must-change-password=false >/dev/null
    ok "管理者 $GITEA_USER を作った"
  fi
  local t
  if [ -z "${GITEA_TOKEN:-}" ]; then
    t="$(gitea_cli admin user generate-access-token --username "$GITEA_USER" \
          --token-name "installer-$(date +%s)" --scopes all --raw | tail -n 1 | tr -d '\r')"
    [ -n "$t" ] || die "Gitea のトークンを作れませんでした"
    state_set GITEA_TOKEN "$t"
  fi
  if [ -z "${GITEA_PULL_TOKEN:-}" ]; then
    t="$(gitea_cli admin user generate-access-token --username "$GITEA_USER" \
          --token-name "pull-$(date +%s)" --scopes read:package --raw | tail -n 1 | tr -d '\r')"
    [ -n "$t" ] || die "Gitea の読み取り用トークンを作れませんでした"
    state_set GITEA_PULL_TOKEN "$t"
  fi

  gitea_pf_start
  local code
  code="$(gitea_api POST /orgs "{\"username\":\"$GITEA_ORG\",\"visibility\":\"private\"}")"
  case "$code" in 201|422) ;; *) die "Gitea に組織 $GITEA_ORG を作れません (HTTP $code: $(cat "$STATE_DIR/gitea.out"))" ;; esac
  code="$(gitea_api POST "/orgs/$GITEA_ORG/repos" "{\"name\":\"$GITEA_REPO\",\"private\":true,\"default_branch\":\"main\"}")"
  case "$code" in 201|409) ;; *) die "Gitea にリポジトリを作れません (HTTP $code: $(cat "$STATE_DIR/gitea.out"))" ;; esac
  ok "リポジトリ $GITEA_ORG/$GITEA_REPO"

  # ノードがイメージを取るときの認証情報 (読み取り専用のトークン) を各名前空間に置く
  local cfg ns
  cfg="$(mktemp "$STATE_DIR/pull.XXXXXX")"
  tool docker-config "$GIT_HOST" "$GITEA_USER" "$GITEA_PULL_TOKEN" > "$cfg"
  for ns in $NAMESPACES; do
    kubectl -n "$ns" create secret generic "$PULL_SECRET_NAME" --type=kubernetes.io/dockerconfigjson \
      --from-file=.dockerconfigjson="$cfg" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
  done
  rm -f "$cfg"
  ok "イメージ取得用の Secret $PULL_SECRET_NAME"
}

cmd_cloudflare() {
  step "Cloudflare Tunnel と DNS"
  need_state CF_ZONE_ID
  local acct name token target host code
  acct="$(cf_account)"
  [ -n "$acct" ] || die "Cloudflare のアカウント ID が分かりません (openspoke.conf に CLOUDFLARE_ACCOUNT_ID を書いてください)"
  name="openspoke-$HOST_PREFIX-$(printf '%s' "$DOMAIN" | tr '.' '-')"
  if [ -z "${CF_TUNNEL_ID:-}" ]; then
    CF_TUNNEL_ID="$(cf GET "/accounts/$acct/cfd_tunnel?name=$name&is_deleted=false" | tool json-get result.0.id)"
    if [ -z "$CF_TUNNEL_ID" ]; then
      CF_TUNNEL_ID="$(cf POST "/accounts/$acct/cfd_tunnel" "{\"name\":\"$name\",\"config_src\":\"cloudflare\"}" | tool json-get result.id)"
      ok "トンネル $name を作った"
    fi
    state_set CF_TUNNEL_ID "$CF_TUNNEL_ID"
  fi
  token="$(cf GET "/accounts/$acct/cfd_tunnel/$CF_TUNNEL_ID/token" | tool json-get result)"
  [ -n "$token" ] || die "トンネルのトークンを取れませんでした"
  cf PUT "/accounts/$acct/cfd_tunnel/$CF_TUNNEL_ID/configurations" "$(tool tunnel-config)" >/dev/null
  ok "トンネルの経路を登録した"

  target="$CF_TUNNEL_ID.cfargotunnel.com"
  for host in "$LLM_HOST" "$AUTH_HOST" "$MCP_HOST" "$GIT_HOST"; do
    dns_upsert "$host" "$target"
  done

  ksecret cloudflared cloudflared-token --from-literal=token="$token"
  apply_tpl "$INSTALL_DIR/manifests/cloudflared.yaml"
  wait_rollout cloudflared deploy/cloudflared 300s
  ok "cloudflared が接続した"

  # Gitea のレジストリの口は認証が要るので 401 が返れば外から届いている
  if wait_http "https://$GIT_HOST/v2/" "401" 300; then
    ok "https://$GIT_HOST/v2/ に外から届く"
  else
    die "https://$GIT_HOST/v2/ に届きません。Cloudflare のダッシュボードでトンネル $name の状態を確かめてください"
  fi
}

# イメージのタグは hub/source の中身 (Git の木の印) から決める。マニフェストや
# install.sh だけを直したときはタグが変わらないので、イメージを作り直さずに済む。
image_tag_of_checkout() {
  local tag tree
  if tree="$(git -C "$ROOT" rev-parse HEAD:hub/source 2>/dev/null)"; then
    tag="src-$(printf '%s' "$tree" | cut -c1-12)"
    if [ -n "$(git -C "$ROOT" status --porcelain -- hub/source 2>/dev/null)" ]; then
      # 手元に未コミットの変更がある。中身から短い印を作り、変更ごとに別のタグにする
      tag="$tag-$( { git -C "$ROOT" diff HEAD -- hub/source; git -C "$ROOT" ls-files --others --exclude-standard -- hub/source; } \
                   | openssl dgst -sha256 | awk '{ print $NF }' | cut -c1-8)"
    fi
  else
    tag="local-$(date +%Y%m%d%H%M%S)"
  fi
  printf '%s' "$tag"
}

# スポークのインストーラーのイメージを作る材料を $WORK_REPO/spoke-installer に置く。
# 中身はスポークのマニフェスト (この環境向けに直したもの) と、インストーラー本体と、
# Dockerfile (置き場所に合わせて COPY を直したもの)。認証情報の Secret は入れない
# (spoke の段でインストーラーに渡して作らせる)。
prepare_spoke_installer() {
  local dir="$WORK_REPO/spoke-installer" m
  rm -rf "$dir"
  mkdir -p "$dir/manifests"
  for m in rag-spoke node-shell kernel mcp tunnel-client; do
    cp -R "$ROOT/spoke/kubernetes/template/$m" "$dir/manifests/$m"
  done
  rm -rf "$dir"/manifests/*/Secrets
  tool transform-spoke "$dir/manifests" || die "スポークのマニフェストの変換に失敗しました"
  cp "$ROOT/spoke/images/spoke-installer/install.sh" "$dir/install.sh"
  sed -e "s|^ARG KUBECTL_VERSION=.*|ARG KUBECTL_VERSION=stable${K8S_MINOR:+-1.$K8S_MINOR}|" \
      -e 's|bin/linux/amd64/kubectl|bin/linux/${TARGETARCH:-amd64}/kubectl|' \
      "$ROOT/spoke/images/spoke-installer/Dockerfile" \
    | awk '{ print } /^FROM / { print "ARG TARGETARCH" }' > "$dir/Dockerfile"
  grep -q '^COPY manifests/ /manifests/$' "$dir/Dockerfile" && grep -q '^COPY install.sh ' "$dir/Dockerfile" \
    || die "spoke/images/spoke-installer/Dockerfile の COPY の行が想定と違います"
  # タグは材料の中身から決める (中身が同じなら作り直さない)
  state_set SPOKE_INSTALLER_TAG "inst-$( (cd "$dir" && find . -type f | LC_ALL=C sort | while read -r m; do
      printf '%s\n' "$m"; cat "$m"; done) | openssl dgst -sha256 | awk '{ print $NF }' | cut -c1-12)"
  ok "スポークのインストーラーの材料を用意した (タグ $SPOKE_INSTALLER_TAG)"
}

cmd_configure() {
  step "マニフェストをこの環境向けに直して Gitea に push"
  need_state GITEA_TOKEN S3_SECRET_KEY
  ensure_python
  # OPENSPOKE_IMAGE_TAG を与えると、そのタグのイメージを使う (既にビルドしたものを使い回すとき)
  state_set IMAGE_TAG "${OPENSPOKE_IMAGE_TAG:-$(image_tag_of_checkout)}"
  ok "イメージのタグ: $IMAGE_TAG"

  mkdir -p "$WORK_REPO"
  if [ ! -d "$WORK_REPO/.git" ]; then
    git -C "$WORK_REPO" init -q
    git -C "$WORK_REPO" symbolic-ref HEAD refs/heads/main
  fi
  (cd "$WORK_REPO" && find . -mindepth 1 -maxdepth 1 ! -name .git -exec rm -rf {} +)

  local paths m name ctx df
  paths="hub/manifests.static/keycloak $(printf '%s' "$STATIC_PVCS" | tr '\n' ' ')"
  for m in $HUB_MODULES; do paths="$paths hub/manifests/$m"; done
  while read -r name ctx df; do
    # spoke-installer はリポジトリに無く、下の prepare_spoke_installer が作る
    [ -n "$name" ] && [ -d "$ROOT/$ctx" ] && paths="$paths $ctx"
  done <<EOF
$IMAGES
EOF
  # shellcheck disable=SC2086
  (cd "$ROOT" && tar cf - $paths) | (cd "$WORK_REPO" && tar xf -)
  render "$INSTALL_DIR/manifests/cloudflared.yaml" > "$WORK_REPO/hub/manifests/rag-hub/cloudflared/Deployments/cloudflared.yaml"
  tool transform "$WORK_REPO" || die "マニフェストの変換に失敗しました"
  prepare_spoke_installer

  git -C "$WORK_REPO" add -A
  if ! git -C "$WORK_REPO" diff --cached --quiet; then
    git -C "$WORK_REPO" -c user.name="OpenSpoke installer" -c user.email="installer@$DOMAIN" \
      commit -q -m "install.sh configure ($IMAGE_TAG)"
  fi
  gitea_pf_start
  git -C "$WORK_REPO" push -q "http://$GITEA_USER:$GITEA_TOKEN@127.0.0.1:$GITEA_PF_PORT/$GITEA_ORG/$GITEA_REPO.git" main \
    || die "Gitea への push に失敗しました"
  ok "Gitea の $GITEA_ORG/$GITEA_REPO に push した"
}

cmd_build() {
  step "イメージのビルド (クラスターの中)"
  need_state GITEA_TOKEN IMAGE_TAG
  gitea_pf_start
  ksecret openspoke-build openspoke-build-git --from-literal=token="$GITEA_TOKEN"
  local cfg
  cfg="$(mktemp "$STATE_DIR/build.XXXXXX")"
  tool docker-config "$GITEA_SVC" "$GITEA_USER" "$GITEA_TOKEN" "$GIT_HOST" "$GITEA_USER" "$GITEA_TOKEN" > "$cfg"
  kubectl -n openspoke-build create secret generic openspoke-build-registry --type=kubernetes.io/dockerconfigjson \
    --from-file=.dockerconfigjson="$cfg" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
  # CI (名前空間 builder) が Gitea のレジストリーに push するときの認証情報
  kubectl -n builder create secret generic ci-registry --type=kubernetes.io/dockerconfigjson \
    --from-file=.dockerconfigjson="$cfg" --dry-run=client -o yaml | kubectl apply -f - >/dev/null
  # MCP の道具 cluster_spoke_install が使うスポークのインストーラーのイメージ
  if [ -n "${SPOKE_INSTALLER_TAG:-}" ]; then
    kubectl -n builder create configmap spoke-installer-image \
      --from-literal=digest="$REGISTRY/openspoke-spoke-installer:$SPOKE_INSTALLER_TAG" \
      --dry-run=client -o yaml | kubectl apply -f - >/dev/null
  fi
  rm -f "$cfg"

  local jobs="" name ctx df code job
  local tag
  while read -r name ctx df; do
    [ -n "$name" ] || continue
    tag="$IMAGE_TAG"
    [ "$name" = "openspoke-spoke-installer" ] && tag="${SPOKE_INSTALLER_TAG:?先に bash install.sh configure を実行してください}"
    code="$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: token $GITEA_TOKEN" \
            "$GITEA_LOCAL/api/v1/packages/$GITEA_ORG/container/$name/$tag")"
    if [ "$code" = "200" ]; then
      ok "$name:$tag は既にある"
      continue
    fi
    job="$(printf 'build-%s-%s' "$name" "$tag" | tr '[:upper:]' '[:lower:]' | cut -c1-63 | sed -e 's/-*$//')"
    if [ "$(job_state openspoke-build "$job")" = "active" ]; then
      # 前回の実行を途中で止めたときのビルドがまだ動いている。作り直さずに待つ
      info "ビルド中のものを待つ: $name"
    else
      kubectl -n openspoke-build delete job "$job" --ignore-not-found >/dev/null
      IMAGE_TAG="$tag" render "$INSTALL_DIR/manifests/build-job.yaml" \
        | sed -e "s|__JOB_NAME__|$job|g" -e "s|__NAME__|$name|g" -e "s|__CONTEXT__|$ctx|g" -e "s|__DOCKERFILE__|$df|g" \
        | kubectl apply -f - >/dev/null
      info "ビルド開始: $name"
    fi
    jobs="$jobs $job:$name"
  done <<EOF
$IMAGES
EOF
  [ -z "${jobs# }" ] && return 0
  info "すべてのイメージを並行してビルドしています。初回は 30 分から 1 時間ほどかかります"
  wait_jobs openspoke-build "${BUILD_TIMEOUT:-5400}" "${jobs# }"
}

cmd_keycloak() {
  step "Keycloak"
  need_state ADMIN_PASSWORD OAUTH2_CLIENT_SECRET MCP_CLIENT_SECRET ADMIN_API_CLIENT_SECRET KEYCLOAK_ADMIN_PASSWORD
  [ -d "$WORK_REPO/hub/manifests.static/keycloak" ] || die "先に bash install.sh configure を実行してください"

  local realm
  realm="$(mktemp "$STATE_DIR/realm.XXXXXX")"
  render "$INSTALL_DIR/keycloak/realm-rag.json" \
    | sed -e "s|__OAUTH2_CLIENT_SECRET__|$OAUTH2_CLIENT_SECRET|g" \
          -e "s|__MCP_CLIENT_SECRET__|$MCP_CLIENT_SECRET|g" \
          -e "s|__ADMIN_API_CLIENT_SECRET__|$ADMIN_API_CLIENT_SECRET|g" \
          -e "s|__ADMIN_USERNAME__|$ADMIN_USERNAME|g" \
          -e "s|__ADMIN_EMAIL__|$ADMIN_EMAIL|g" \
          -e "s|__ADMIN_PASSWORD__|$ADMIN_PASSWORD|g" > "$realm"
  ksecret keycloak keycloak-realm --from-file=rag-realm.json="$realm"
  rm -f "$realm"

  kubectl apply -R -f "$WORK_REPO/hub/manifests.static/keycloak" >/dev/null
  wait_rollout keycloak deploy/postgresql 600s
  wait_rollout keycloak deploy/keycloak 900s
  ok "Keycloak が起動し、realm rag を取り込んだ"

  wait_http "https://$AUTH_HOST/realms/rag/.well-known/openid-configuration" "200" 300 \
    || die "https://$AUTH_HOST に外から届きません"
  ok "https://$AUTH_HOST に外から届く"

  # ここから先は管理 API を使う設定。済んでいれば何もしない
  # (済んだ後は kcadmin のパスワードが変わっていることがあるので、要るときだけログインする)。
  if [ "${KC_SETUP_DONE:-}" = "1" ] && [ "${KC_CLAUDEAI_DONE:-}" = "3" ]; then
    ok "管理 API での設定は済んでいる"
    return 0
  fi
  local kc_cfg="/tmp/kcadm-openspoke.config" ids id uid pw
  kcadm() { kubectl -n keycloak exec deploy/keycloak -- /opt/keycloak/bin/kcadm.sh "$@" --config "$kc_cfg"; }
  kc_login() {
    printf '%s' "$1" | kubectl -n keycloak exec -i deploy/keycloak -- sh -c \
      'IFS= read -r p; /opt/keycloak/bin/kcadm.sh config credentials --config "$1" --server "$2" --realm master --user "$3" --password "$p"' \
      sh "$kc_cfg" "https://$AUTH_HOST" "$KEYCLOAK_ADMIN_USER" >/dev/null 2>&1
  }
  if ! kc_login "$KEYCLOAK_ADMIN_PASSWORD"; then
    # 初期パスワードを変えた後。端末からの実行なら、今のパスワードを尋ねる
    pw=""
    if [ -t 0 ] && [ "${OPENSPOKE_NONINTERACTIVE:-}" != "1" ]; then
      printf '   Keycloak の管理者 %s の今のパスワード (入力は表示されません。空のまま Enter を押すと、この設定を行わずに進みます): ' "$KEYCLOAK_ADMIN_USER"
      IFS= read -rs pw || pw=""
      printf '\n'
    fi
    if [ -z "$pw" ] || ! kc_login "$pw"; then
      warn "$KEYCLOAK_ADMIN_USER で Keycloak の管理 API にログインできないので、Claude の接続用の設定を行わずに進んだ"
      warn "(https://$AUTH_HOST/admin/ に一度ログインしてパスワードを決めてから、もう一度実行してください)"
      return 0
    fi
  fi

  if [ "${KC_SETUP_DONE:-}" != "1" ]; then
    # MCP の接続 (claude.ai など) はクライアントを動的に登録する。
    # Keycloak の既定は登録元のホストを制限するので、その規則 (Trusted Hosts) を外す。
    ids="$(kcadm get components -r rag -q 'name=Trusted Hosts' --fields id --format csv --noquotes 2>/dev/null \
            | tr -d '\r' || true)"
    for id in $ids; do
      kcadm delete "components/$id" -r rag >/dev/null
    done
    ok "MCP クライアントの動的登録を許可した"
  fi

  kc_claudeai_scope
  state_set KC_CLAUDEAI_DONE 3

  if [ "${KC_SETUP_DONE:-}" != "1" ]; then
    # 初期パスワードは一時的なもの。kcadmin も、最初のログインで変えさせる
    # (画面の admin は realm の取り込みで一時パスワードにしてある)。
    uid="$(kcadm get users -r master -q "username=$KEYCLOAK_ADMIN_USER" --fields id --format csv --noquotes 2>/dev/null \
            | tr -d '\r' | head -n 1)"
    [ -n "$uid" ] && kcadm update "users/$uid" -r master -s 'requiredActions=["UPDATE_PASSWORD"]' >/dev/null \
      && ok "$KEYCLOAK_ADMIN_USER は最初のログインでパスワードの変更を求められる"
    state_set KC_SETUP_DONE 1
  fi
}

# claude.ai は MCP の認可で scope「claudeai」を求める (MCP サーバーの
# /.well-known/oauth-protected-resource もこれを案内している)。realm に無いと、
# 動的登録と認可の要求が拒まれる。
# また、claude.ai が動的登録で作るクライアントには、求めた scope (claudeai) だけが付き、
# realm の既定の scope (roles、profile、email) は付かない。MCP サーバーはトークンの
# aud (account)、preferred_username、email、realm_access.roles を使うので、
# これらを claudeai の scope 自身がトークンに入れるようにする。
# cmd_keycloak の中から、kcadm にログインした後で呼ぶ。何度呼んでもよい。
kc_claudeai_scope() {
  local sid have
  sid="$(kcadm get client-scopes -r rag --fields id,name --format csv --noquotes 2>/dev/null \
          | tr -d '\r' | awk -F, '$2 == "claudeai" { print $1 }' | head -n 1)"
  if [ -z "$sid" ]; then
    kcadm create client-scopes -r rag -s name=claudeai -s protocol=openid-connect \
      -s 'attributes."include.in.token.scope"=true' -s 'attributes."display.on.consent.screen"=false' >/dev/null
    sid="$(kcadm get client-scopes -r rag --fields id,name --format csv --noquotes 2>/dev/null \
            | tr -d '\r' | awk -F, '$2 == "claudeai" { print $1 }' | head -n 1)"
  fi
  [ -n "$sid" ] || die "Keycloak に scope claudeai を作れませんでした"
  # 既に realm の既定に入っていると、Keycloak は 409 (Duplicate resource) を返す
  if ! kcadm get realms/rag/default-default-client-scopes --fields id --format csv --noquotes 2>/dev/null \
         | tr -d '\r' | grep -qx "$sid"; then
    kcadm update "realms/rag/default-default-client-scopes/$sid" >/dev/null
  fi

  have="$(kcadm get "client-scopes/$sid/protocol-mappers/models" -r rag --fields name --format csv --noquotes \
            2>/dev/null | tr -d '\r' || true)"
  # kc_mapper 名前 種類 設定 (config."キー"=値 を -s で渡す) ...
  kc_mapper() {
    local name="$1" type="$2"
    shift 2
    printf '%s\n' "$have" | grep -qx "$name" && return 0
    local kv args=()
    for kv in "$@"; do args+=(-s "config.\"${kv%%=*}\"=${kv#*=}"); done
    local out
    if ! out="$(kcadm create "client-scopes/$sid/protocol-mappers/models" -r rag -s "name=$name" \
                 -s protocol=openid-connect -s "protocolMapper=$type" "${args[@]}" 2>&1)"; then
      # 同じ名前のマッパーが既にある (一覧で見落とした) ときは、それでよい
      printf '%s' "$out" | grep -q 'Duplicate' || die "scope claudeai にマッパー $name を作れませんでした: $out"
    fi
  }
  kc_mapper aud-account oidc-audience-mapper \
    included.client.audience=account access.token.claim=true id.token.claim=false introspection.token.claim=true
  kc_mapper realm-roles oidc-usermodel-realm-role-mapper \
    claim.name=realm_access.roles multivalued=true jsonType.label=String \
    access.token.claim=true id.token.claim=false userinfo.token.claim=true introspection.token.claim=true
  kc_mapper username oidc-usermodel-attribute-mapper \
    user.attribute=username claim.name=preferred_username jsonType.label=String \
    access.token.claim=true id.token.claim=true userinfo.token.claim=true introspection.token.claim=true
  kc_mapper email oidc-usermodel-attribute-mapper \
    user.attribute=email claim.name=email jsonType.label=String \
    access.token.claim=true id.token.claim=true userinfo.token.claim=true introspection.token.claim=true
  kc_mapper given-name oidc-usermodel-attribute-mapper \
    user.attribute=firstName claim.name=given_name jsonType.label=String \
    access.token.claim=true id.token.claim=true userinfo.token.claim=true introspection.token.claim=true
  kc_mapper family-name oidc-usermodel-attribute-mapper \
    user.attribute=lastName claim.name=family_name jsonType.label=String \
    access.token.claim=true id.token.claim=true userinfo.token.claim=true introspection.token.claim=true

  # 動的登録のクライアントは「すべてのロールをトークンに入れる」(full scope) が切られている。
  # トークンに入るロールは、付いている scope のロールの対応付けで許したものだけになるので、
  # realm のロールをすべて claudeai に対応付ける (MCP サーバーが管理者を openspoke_admin で判定するのに使う)。
  local roles
  roles="$(kcadm get roles -r rag --fields id,name --format csv --noquotes 2>/dev/null | tr -d '\r' \
            | awk -F, 'NF == 2 { printf "%s{\"id\":\"%s\",\"name\":\"%s\"}", (n++ ? "," : ""), $1, $2 }')"
  [ -n "$roles" ] || die "realm rag のロールの一覧を取れませんでした"
  kcadm create "client-scopes/$sid/scope-mappings/realm" -r rag -b "[$roles]" >/dev/null
  ok "Claude の接続に使うクライアントスコープ claudeai を用意した"
}

cmd_storage() {
  step "データストアの PVC"
  local f
  for f in $STATIC_PVCS; do
    [ -f "$WORK_REPO/$f" ] || die "先に bash install.sh configure を実行してください ($f がありません)"
    kubectl apply -f "$WORK_REPO/$f" >/dev/null
  done
  ok "minio、opensearch、memgraph、ollama の PVC を作った"
}

cmd_fleet() {
  step "Fleet"
  need_state GITEA_TOKEN
  helm repo add fleet "$FLEET_HELM_REPO" >/dev/null 2>&1 || true
  helm repo update fleet >/dev/null
  helm upgrade --install fleet-crd fleet/fleet-crd -n cattle-fleet-system --create-namespace \
    --version "$FLEET_VERSION" --wait >/dev/null || die "fleet-crd を入れられませんでした"
  helm upgrade --install fleet fleet/fleet -n cattle-fleet-system --create-namespace \
    --version "$FLEET_VERSION" --wait >/dev/null || die "fleet を入れられませんでした"
  ok "Fleet $FLEET_VERSION を入れた"

  wait_exists "" namespace fleet-local 180 || die "Fleet が fleet-local 名前空間を作りません"
  kubectl -n fleet-local create secret generic openspoke-gitea --type=kubernetes.io/basic-auth \
    --from-literal=username="$GITEA_USER" --from-literal=password="$GITEA_TOKEN" \
    --dry-run=client -o yaml | kubectl apply -f - >/dev/null

  local paths m
  paths="$(mktemp "$STATE_DIR/paths.XXXXXX")"
  for m in $HUB_MODULES; do printf '    - hub/manifests/%s\n' "$m"; done > "$paths"
  render "$INSTALL_DIR/manifests/gitrepo.yaml" \
    | awk -v f="$paths" '$0 == "__PATHS__" { while ((getline l < f) > 0) print l; next } { print }' \
    | kubectl apply -f - >/dev/null
  rm -f "$paths"
  ok "GitRepo openspoke-hub を登録した"
}

cmd_holders() {
  step "secret-share の保管役"
  need_state IMAGE_TAG
  info "Fleet が secret-share を配るのを待っています"
  wait_exists secret-share deploy secret-share 1800 \
    || die "secret-share が配られません。kubectl -n fleet-local get gitrepo,bundles で状態を確かめてください"
  wait_rollout secret-share deploy/secret-share 900s
  local key
  key="$(kubectl -n secret-share logs deploy/secret-share --tail=-1 2>/dev/null | tool pubkey-from-log)"
  [ -n "$key" ] || die "secret-share の窓口役の公開鍵がログに見つかりません"
  state_set SECRET_SHARE_PUBKEY "$key"
  apply_tpl "$INSTALL_DIR/manifests/secret-share-holders.yaml"
  wait_rollout secret-share deploy/secret-share-holder-1 600s
  wait_rollout secret-share deploy/secret-share-holder-2 600s
  ok "保管役 2 つが起動した"
}

cmd_models() {
  step "Ollama のモデル"
  info "Fleet が Ollama を配るのを待っています"
  wait_exists rag deploy ollama 1800 || die "Ollama が配られません"
  wait_rollout rag deploy/ollama 900s
  case "$(job_state rag ollama-pull-models)" in
    succeeded)
      ok "モデルは取り込み済み"
      return 0 ;;
    active)
      info "前回から続いている取り込みを待っています" ;;
    *)
      kubectl -n rag delete job ollama-pull-models --ignore-not-found >/dev/null
      apply_tpl "$INSTALL_DIR/manifests/ollama-pull-job.yaml"
      info "gemma2:9b と bge-m3 を取り込んでいます。数 GB あるので時間がかかります" ;;
  esac
  wait_jobs rag "${MODELS_TIMEOUT:-3600}" "ollama-pull-models:モデルの取り込み"
}

cmd_verify() {
  step "起動の確認"
  local deadline left ns
  deadline=$(( $(date +%s) + ${VERIFY_TIMEOUT:-1800} ))
  while :; do
    left=""
    for ns in $NAMESPACES; do
      left="$left$(kubectl -n "$ns" get deploy,statefulset -o json 2>/dev/null | tool not-ready)
"
    done
    left="$(printf '%s' "$left" | sed -e '/^$/d')"
    [ -z "$left" ] && break
    if [ "$(date +%s)" -gt "$deadline" ]; then
      printf '%s\n' "$left" >&2
      die "準備のできていないものが残っています (上の一覧)。kubectl -n <名前空間> describe pod で原因を確かめてください"
    fi
    info "準備中: $(printf '%s\n' "$left" | grep -c .) 件 (例: $(printf '%s' "$left" | head -n 1))"
    sleep 15
  done
  ok "すべての Deployment と StatefulSet が準備完了"

  local fail=0
  if wait_http "https://$LLM_HOST/ping" "200" 120; then ok "画面: https://$LLM_HOST"; else fail=1; fi
  if wait_http "https://$AUTH_HOST/realms/rag/.well-known/openid-configuration" "200" 60; then ok "認証: https://$AUTH_HOST"; else fail=1; fi
  if wait_http "https://$MCP_HOST/.well-known/oauth-authorization-server" "200" 120; then ok "MCP: https://$MCP_HOST"; else fail=1; fi
  [ "$fail" -eq 0 ] || die "外から届かない口があります (上の警告)"
}

spoke_index_exists() {
  kubectl -n opensearch exec deploy/opensearch -c opensearch -- \
    curl -s -o /dev/null -w '%{http_code}' -I http://localhost:9200/spoke_clusters 2>/dev/null | grep -q 200
}

cmd_spoke() {
  step "ハブのクラスターのスポーク"
  need_state SPOKE_INSTALLER_TAG SPOKE_TUNNEL_TOKEN MCP_API_KEY MCP_CLIENT_SECRET NODE_SHELL_API_KEY GITEA_PULL_TOKEN
  local name="$HUB_CLUSTER_NAME" n node sc cfg phase log waited url code ca tok
  local ns=openspoke-installer

  info "Fleet が tunnel-server を配るのを待っています"
  wait_exists mcp deploy tunnel-server 1800 \
    || die "tunnel-server が配られません。kubectl -n fleet-local get bundles で状態を確かめてください"
  wait_rollout mcp deploy/tunnel-server 600s

  # スポークのボリュームを 1 台のノードに集めるための印 (インストーラーが 1 台だけを求める)
  n="$(kubectl get nodes -l spoke-node=enable -o name | grep -c . || true)"
  case "$n" in
    0)
      node="$(kubectl get nodes -o json | tool pick-node)"
      [ -n "$node" ] || die "スポークを置けるノードが見つかりません"
      kubectl label node "$node" spoke-node=enable >/dev/null
      ok "ノード $node にスポークの印 (spoke-node=enable) を付けた" ;;
    1)
      ok "スポークを置くノード: $(kubectl get nodes -l spoke-node=enable -o jsonpath='{.items[0].metadata.name}')" ;;
    *)
      die "spoke-node=enable が $n 台に付いています。1 台だけにしてください" ;;
  esac
  sc="$STORAGE_CLASS"
  [ -n "$sc" ] || sc="$(kubectl get storageclass -o json | tool default-sc)"

  if [ "${SPOKE_INSTALLED_TAG:-}" = "$SPOKE_INSTALLER_TAG" ]; then
    ok "スポークは導入済み ($LOCAL_SPOKE_ID、インストーラー $SPOKE_INSTALLER_TAG)"
  else
    apply_tpl "$INSTALL_DIR/manifests/spoke-installer.yaml"
    # インストーラーに渡す認証情報。イメージには入れない
    cfg="$(mktemp "$STATE_DIR/spoke.XXXXXX")"
    tool docker-config "$GIT_HOST" "$GITEA_USER" "$GITEA_PULL_TOKEN" > "$cfg"
    kubectl -n "$ns" create secret generic spoke-installer-env \
      --from-literal=TUNNEL_TOKEN="$SPOKE_TUNNEL_TOKEN" \
      --from-literal=MCP_API_KEY="$MCP_API_KEY" \
      --from-literal=KEYCLOAK_CLIENT_SECRET="$MCP_CLIENT_SECRET" \
      --from-literal=NODE_SHELL_API_KEY="$NODE_SHELL_API_KEY" \
      --from-file=PULL_SECRET_DOCKERCONFIG="$cfg" \
      --dry-run=client -o yaml | kubectl apply -f - >/dev/null
    rm -f "$cfg"

    phase="$(kubectl -n "$ns" get pod spoke-installer -o jsonpath='{.status.phase}' 2>/dev/null || true)"
    case "$phase" in
      Pending|Running)
        info "前回から続いているスポークの導入を待っています" ;;
      *)
        kubectl -n "$ns" delete pod spoke-installer --ignore-not-found --wait=true >/dev/null
        render "$INSTALL_DIR/manifests/spoke-installer-pod.yaml" \
          | sed -e "s|__SPOKE_ID__|$LOCAL_SPOKE_ID|g" -e "s|__STORAGE_CLASS__|$sc|g" \
                -e "s|__SPOKE_INSTALLER_TAG__|$SPOKE_INSTALLER_TAG|g" \
          | kubectl apply -f - >/dev/null
        info "スポークを入れています。初回は 10〜20 分かかります" ;;
    esac

    waited=0
    while :; do
      phase="$(kubectl -n "$ns" get pod spoke-installer -o jsonpath='{.status.phase}' 2>/dev/null || true)"
      case "$phase" in Succeeded|Failed) break ;; esac
      [ "$waited" -ge "${SPOKE_TIMEOUT:-2400}" ] \
        && die "スポークの導入が時間内に終わりません。kubectl -n $ns logs pod/spoke-installer で様子を確かめてください"
      sleep 20
      waited=$((waited + 20))
      [ $((waited % 120)) -eq 0 ] && info "待っています: スポークの導入 (${waited} 秒)"
    done
    log="$(kubectl -n "$ns" logs pod/spoke-installer 2>&1 || true)"
    if ! printf '%s\n' "$log" | grep -Eq '^workloads +: ready'; then
      printf '%s\n' "$log" | tail -n 60 >&2
      die "スポークが準備完了になりません (上のログ。全体は kubectl -n $ns logs pod/spoke-installer)"
    fi
    if printf '%s\n' "$log" | grep -q '^RESULT: installed\.'; then
      ok "スポーク $LOCAL_SPOKE_ID を入れた"
    else
      printf '%s\n' "$log" | sed -n '/^=== comparing/,/^=== result/p' >&2
      warn "スポークは動いているが、導入の間にクラスターの他の Pod に変化があった (上の一覧)。kubectl get pods -A で確かめてください"
    fi
    state_set SPOKE_INSTALLED_TAG "$SPOKE_INSTALLER_TAG"
  fi

  # ハブの台帳 (OpenSearch の spoke_clusters) に登録する
  url="http://tunnel-server.mcp.svc.cluster.local:$LOCAL_SPOKE_PORT"
  code="$(kubectl -n opensearch exec deploy/opensearch -c opensearch -- \
            curl -s -o /dev/null -w '%{http_code}' "http://localhost:9200/spoke_clusters/_doc/$name" 2>/dev/null || true)"
  case "$code" in
    200)
      ok "ハブに登録済み: $name" ;;
    404)
      # 索引はハブの MCP サーバーが起動時に作る。OpenSearch より先に起動して作りそこねて
      # いたら、MCP サーバーを起動し直して作らせる (索引の定義は MCP サーバーのものを使う)
      if ! spoke_index_exists; then
        printf '   ハブの台帳の索引が無いので、MCP サーバーを起動し直して作らせます\n'
        kubectl -n mcp rollout restart deploy/mcp-company1 >/dev/null
        kubectl -n mcp rollout status deploy/mcp-company1 --timeout=300s >/dev/null \
          || die "MCP サーバーが起動しません (kubectl -n mcp logs deploy/mcp-company1)"
        waited=0
        until spoke_index_exists; do
          [ "$waited" -ge 120 ] && die "ハブの台帳の索引 (spoke_clusters) ができません。kubectl -n mcp logs deploy/mcp-company1 で確かめてください"
          sleep 3
          waited=$((waited + 3))
        done
        ok "ハブの台帳の索引ができた"
      fi
      SPOKE_ID="$LOCAL_SPOKE_ID" tool spoke-doc "$name" "$url" \
        | kubectl -n opensearch exec -i deploy/opensearch -c opensearch -- \
            curl -s -o /dev/null -w '%{http_code}' -X PUT -H 'Content-Type: application/json' \
            --data-binary @- "http://localhost:9200/spoke_clusters/_doc/$name?refresh=true" | grep -Eq '^20[01]$' \
        || die "ハブの台帳に登録できませんでした"
      ok "ハブに登録した: $name → $url" ;;
    *)
      die "ハブの台帳を読めません (OpenSearch の応答 $code)" ;;
  esac

  # トンネル越しにスポークの MCP まで届くか。認証の前で止まっても、HTTP の応答が返れば届いている
  waited=0
  while :; do
    code="$(kubectl -n opensearch exec deploy/opensearch -c opensearch -- \
              curl -s -o /dev/null -w '%{http_code}' --max-time 10 "$url/" 2>/dev/null || true)"
    case "$code" in [1-5][0-9][0-9]) break ;; esac
    [ "$waited" -ge 300 ] && die "ハブからスポークに届きません。kubectl -n rag-spoke logs deploy/tunnel-client と kubectl -n mcp logs deploy/tunnel-server を確かめてください"
    sleep 10
    waited=$((waited + 10))
  done
  ok "ハブからトンネル越しにスポークへ届く (HTTP $code)"

  # ハブがこのクラスターに kubectl を使えるよう (cluster_kubectl など)、kubeconfig を登録する。
  # ハブと同じクラスターなので、トンネルを通さずクラスターの中の API に直接つなぐ。
  apply_tpl "$INSTALL_DIR/manifests/hub-kubectl.yaml"
  waited=0
  while :; do
    tok="$(kubectl -n mcp get secret openspoke-hub-kubectl-token -o jsonpath='{.data.token}' 2>/dev/null || true)"
    ca="$(kubectl -n mcp get secret openspoke-hub-kubectl-token -o jsonpath='{.data.ca\.crt}' 2>/dev/null || true)"
    [ -n "$tok" ] && [ -n "$ca" ] && break
    [ "$waited" -ge 60 ] && die "ServiceAccount のトークンが作られません (kubectl -n mcp describe secret openspoke-hub-kubectl-token)"
    sleep 2
    waited=$((waited + 2))
  done
  code="$(CA_B64="$ca" TOKEN_B64="$tok" tool kubeconfig-body "$name" "v1.${K8S_MINOR:?先に bash install.sh preflight を実行してください}" \
            "https://kubernetes.default.svc" \
          | kubectl -n rag-company1 exec -i deploy/rag-backend-kernel -- python3 -c '
import sys, urllib.request, urllib.error
req = urllib.request.Request("http://localhost:8000/core/kubeconfig", data=sys.stdin.buffer.read(),
                             headers={"Content-Type": "application/json"}, method="POST")
try:
    r = urllib.request.urlopen(req, timeout=60)
    print(r.status)
except urllib.error.HTTPError as e:
    print(e.code, e.read().decode()[:300])
' 2>/dev/null || true)"
  case "$code" in
    200*) ok "ハブに $name の kubeconfig を登録した" ;;
    *) die "kubeconfig を登録できませんでした (カーネルの応答: ${code:-なし})。kubectl -n rag-company1 logs deploy/rag-backend-kernel で確かめてください" ;;
  esac
}

cmd_info() {
  step "OpenSpoke"
  cat <<EOF
   画面          https://$LLM_HOST
                 ユーザー $ADMIN_USERNAME / パスワード ${ADMIN_PASSWORD:-(未作成)}
   MCP           https://$MCP_HOST/mcp
   Keycloak 管理 https://$AUTH_HOST/admin
                 ユーザー $KEYCLOAK_ADMIN_USER / パスワード ${KEYCLOAK_ADMIN_PASSWORD:-(未作成)}
   Gitea         kubectl -n gitea port-forward svc/gitea-http $GITEA_PF_PORT:3000 で http://127.0.0.1:$GITEA_PF_PORT
                 ユーザー $GITEA_USER / パスワード ${GITEA_ADMIN_PASSWORD:-(未作成)}
   クラスター    $HUB_CLUSTER_NAME (ハブと同じクラスター。スポーク $LOCAL_SPOKE_ID、名前空間 rag-spoke)

   画面と Keycloak 管理のパスワードは一時的なもので、最初のログインで変更を求められます。
   Claude を使うには、画面の設定から Anthropic API キーを入れてください。

   claude.ai から使うには、コネクターの URL に https://$MCP_HOST/mcp を入れて追加し、
   OpenSpoke の利用者でログインしてください。手順は docs/installation/hub.md の
   「Claude につなぐ」にあります。
   パスワードなどの控えは $STATE_FILE にあります。安全な場所に保管してください。
EOF
}

# ---- 設定を尋ねる ----

# conf_set KEY VALUE → openspoke.conf の KEY を書き換える (無ければ足す)。値は単一引用符で囲む。
conf_set() {
  local q tmp
  q="$(printf '%s' "$2" | sed "s/'/'\\\\''/g")"
  tmp="$CONF_FILE.tmp.$$"
  KEY="$1" LINE="$1='$q'" awk '
    BEGIN { k = ENVIRON["KEY"]; l = ENVIRON["LINE"]; done = 0 }
    !done && ($0 ~ "^" k "=" || $0 ~ "^#" k "=") { print l; done = 1; next }
    { print }
    END { if (!done) print l }
  ' "$CONF_FILE" > "$tmp"
  chmod 600 "$tmp"
  mv "$tmp" "$CONF_FILE"
}

# ask VAR 見出し 既定値 正規表現 説明 → 尋ねて VAR に入れる。Enter なら既定値。
ask() {
  local var="$1" label="$2" def="$3" re="$4" hint="$5" ans
  while :; do
    if [ -n "$def" ]; then
      printf '%s [%s]: ' "$label" "$def"
    else
      printf '%s: ' "$label"
    fi
    IFS= read -r ans || die "入力が途切れました"
    [ -n "$ans" ] || ans="$def"
    if [ -z "$ans" ]; then
      printf '  空にはできません\n'
    elif ! printf '%s' "$ans" | grep -Eq "$re"; then
      printf '  形が正しくありません (%s)\n' "$hint"
    else
      break
    fi
  done
  eval "$var=\$ans"
}

# 導入した後に変えると壊れる値を変えようとしたら、確かめる
confirm_change() {
  local name="$1" old="$2" new="$3" note="$4" ans
  [ -n "${CF_TUNNEL_ID:-}" ] && [ -n "$old" ] && [ "$old" != "$new" ] || return 0
  printf '  %s を %s から %s に変えます。%s\n' "$name" "$old" "$new" "$note"
  printf '  本当に変えますか [y/N]: '
  IFS= read -r ans || ans=""
  case "$ans" in y|Y|yes) return 0 ;; *) return 1 ;; esac
}

cmd_config() {
  local d p c u e t old
  step "設定"
  if [ ! -f "$CONF_FILE" ]; then
    cp "$ROOT/openspoke.conf.example" "$CONF_FILE"
    chmod 600 "$CONF_FILE"
  fi
  # shellcheck disable=SC1090
  . "$CONF_FILE"
  [ -f "$STATE_FILE" ] && . "$STATE_FILE"
  printf '  [ ] の中は今の値。変えないときは Enter を押す。\n\n'

  # openspoke.conf.example の例の値は、今の値として出さない
  [ "${DOMAIN:-}" = "example.com" ] && DOMAIN=""
  old="${DOMAIN:-}"
  while :; do
    ask d "ドメイン名 (Cloudflare で管理しているもの。例 example.com)" "$old" \
      '^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$' "小文字のドメイン名"
    confirm_change "ドメイン名" "$old" "$d" "導入した後に変えると、トンネルや DNS、認証の設定を作り直すことになります。" && break
  done
  conf_set DOMAIN "$d"

  old="${HOST_PREFIX:-openspoke}"
  while :; do
    ask p "ホスト名の接頭辞 (画面は <接頭辞>-llm.$d になる)" "$old" \
      '^[a-z0-9]([a-z0-9-]*[a-z0-9])?$' "小文字の英数字とハイフン"
    confirm_change "ホスト名の接頭辞" "$old" "$p" "導入した後に変えると、トンネルや DNS、認証の設定を作り直すことになります。" && break
  done
  conf_set HOST_PREFIX "$p"

  old="${HUB_CLUSTER_NAME:-}"
  while :; do
    ask c "ハブのクラスターの名前 (画面や道具でこのクラスターを指す名前)" "${old:-$p-hub}" \
      '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$' "小文字の英数字とハイフン、63 文字まで"
    confirm_change "ハブのクラスターの名前" "${old:-$p-hub}" "$c" "新しい名前で登録し直し、古い名前の登録はハブに残ります (画面から消せます)。" && break
  done
  conf_set HUB_CLUSTER_NAME "$c"

  ask u "画面の管理者のユーザー名" "${ADMIN_USERNAME:-admin}" '^[a-z0-9][a-z0-9._-]*$' "小文字の英数字と . _ -"
  conf_set ADMIN_USERNAME "$u"
  ask e "管理者のメールアドレス" "${ADMIN_EMAIL:-admin@$d}" '^[^@ ]+@[^@ ]+\.[^@ ]+$' "メールアドレス"
  conf_set ADMIN_EMAIL "$e"

  # トークンは表示しない
  t=""
  if [ -n "${CLOUDFLARE_API_TOKEN:-}" ]; then
    printf 'Cloudflare の API トークン [設定済み。変えるときだけ入力]: '
  else
    printf '\nCloudflare の API トークンを作ります。次の URL を開くと、要る権限が選ばれた画面になります。\n'
    printf '対象のゾーンの欄 (Zone Resources) で %s を選び、「Continue to summary」→「Create Token」と押して、\n表示されたトークンを貼り付けてください (詳しくは docs/installation/prerequisites.md)。\n' "$d"
    printf '  %s\n\n' "$CF_TOKEN_URL"
    printf 'Cloudflare の API トークン (入力は表示されません): '
  fi
  while :; do
    IFS= read -rs t || die "入力が途切れました"
    printf '\n'
    [ -n "$t" ] || t="${CLOUDFLARE_API_TOKEN:-}"
    if [ -z "$t" ]; then
      printf 'トークンを入力してください: '
      continue
    fi
    if [ "$(curl -sS -H "Authorization: Bearer $t" "$CF_API/user/tokens/verify" 2>/dev/null \
           | python3 -c 'import json,sys
try: print(json.load(sys.stdin).get("success"))
except Exception: print("")' 2>/dev/null)" = "True" ]; then
      break
    fi
    printf '  Cloudflare がこのトークンを受け付けません。もう一度入力してください: '
    t=""
  done
  conf_set CLOUDFLARE_API_TOKEN "$t"
  ok "設定を $CONF_FILE に保存した"
}

cmd_all() {
  cmd_preflight
  cmd_namespaces
  cmd_secrets
  cmd_gitea
  cmd_cloudflare
  cmd_configure
  cmd_build
  cmd_keycloak
  cmd_storage
  cmd_fleet
  cmd_holders
  cmd_models
  cmd_verify
  cmd_spoke
  cmd_info
}

usage() {
  sed -n '2,/^$/p' "$0" | sed -e 's/^# \{0,1\}//'
  exit "${1:-0}"
}

main() {
  local cmd="${1:-}"
  case "$cmd" in
    ""|-h|--help|help) usage 0 ;;
  esac
  case "$cmd" in
    config) cmd_config; exit 0 ;;
    all)
      # 端末から実行していれば、設定を尋ねる (保存済みの値は Enter でそのまま)
      if [ -t 0 ] && [ "${OPENSPOKE_NONINTERACTIVE:-}" != "1" ]; then
        cmd_config
      fi ;;
  esac
  load_conf
  case "$cmd" in
    all|preflight|namespaces|secrets|gitea|cloudflare|configure|build|keycloak|storage|fleet|holders|models|verify|spoke|info)
      "cmd_$cmd" ;;
    *) printf '知らない段です: %s\n\n' "$cmd" >&2; usage 1 ;;
  esac
}

# 検査のために関数だけを読み込むとき (OPENSPOKE_SOURCE_ONLY=1) は実行しない
[ "${OPENSPOKE_SOURCE_ONLY:-}" = "1" ] || main "$@"
