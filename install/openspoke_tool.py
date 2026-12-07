#!/usr/bin/env python3
"""OpenSpoke インストーラーの補助道具。install.sh から呼ぶ。

このリポジトリのマニフェストには、例の値のレジストリとホスト名 (registry.example.com、
llm.example.com など)、ノードの固定、固定のパスワードが入っている。transform はそれを
この環境向けに直す。clone したリポジトリそのものは書き換えず、作業用の写し
(.openspoke/repo) だけを直す。

    openspoke_tool.py transform <tree>   作業用の写しをこの環境向けに直し、残った例の値を報告する
    openspoke_tool.py transform-spoke <dir>  スポークのインストーラーに詰めるマニフェストを直す
    openspoke_tool.py json-get <path>    標準入力の JSON から値を 1 つ取り出す (例 result.0.id)
    openspoke_tool.py capacity           kubectl get nodes -o json から割り当て可能な CPU とメモリの合計
    openspoke_tool.py default-sc         kubectl get sc -o json から既定の StorageClass 名
    openspoke_tool.py pick-node          kubectl get nodes -o json からスポークを置くノードを 1 台選ぶ
    openspoke_tool.py spoke-doc <name> <url>  ハブの台帳 (spoke_clusters) に書くスポークの 1 件
    openspoke_tool.py kubeconfig-body <name> <version> <server>  ハブに登録する kubeconfig の JSON
                                         (CA_B64 と TOKEN_B64 は環境変数で渡す)
    openspoke_tool.py pubkey-from-log    secret-share のログから窓口役の公開鍵
    openspoke_tool.py tunnel-config      cloudflared トンネルの経路設定の JSON
    openspoke_tool.py dns-record <host> <target>  DNS の CNAME レコードの JSON
    openspoke_tool.py json-str <value>   JSON 文字列として書き出す
    openspoke_tool.py docker-config <host> <user> <password> [...]  レジストリの認証情報 (.dockerconfigjson)
    openspoke_tool.py storage-class      標準入力のマニフェストの PVC に STORAGE_CLASS を当てる
    openspoke_tool.py not-ready          kubectl get deploy,sts -o json から準備のできていないものを並べる

Python 3.8 以上と PyYAML (transform のみ) を使う。
"""

import json
import os
import re
import sys

# ---------------------------------------------------------------- 共通

def env(name, default=None, required=False):
    value = os.environ.get(name, default)
    if required and not value:
        sys.exit("openspoke_tool: 環境変数 %s が空です" % name)
    return value


def die(msg, code=1):
    sys.stderr.write("openspoke_tool: %s\n" % msg)
    sys.exit(code)


# ---------------------------------------------------------------- transform

# クラスターの中でビルドするイメージ。名前は内部のレジストリでの名前と同じにする。
SELF_BUILT = [
    "rag-backend-cpu-offline",
    "openspoke-frontend",
    "rag-mcp-server",
    "pdf-converter",
    "openspoke-secret-share",
    "sysml-validator",
    "silo-rust",
    "mc-rust",
    "openspoke-tunnel-server",
    "openspoke-tunnel-client",
    "openspoke-vuln-scanner",
]

# ハブと同じクラスターに入れるスポーク (同居スポーク) の ID と、tunnel-server の口。
# 口は 2 つ (default がスポークの MCP、apiserver がスポークの kube-apiserver)。
LOCAL_SPOKE_ID = "spoke-0001"
LOCAL_SPOKE_PORT = 10001
LOCAL_SPOKE_API_PORT = 10011

# 製品では使わないファイル。cloudflared から各 Service へ直接つなぐので Ingress は要らない。
DROP_FILES = [
    "hub/manifests/rag-hub/cloudflared/Secrets/cloudflared-bundle.yaml",
    "hub/manifests/kernel-frontend/Ingresses/",
    "hub/manifests/mcp/Ingress/",
    "hub/manifests/tunnel-server/Ingress/",
    "hub/manifests.static/keycloak/Services/keycloak-nodeport.yaml",
    # 1 回きりの検査の Job。Fleet が配ると、イメージが変わるたびに作り直せず止まる。
    # 同じ検査は CronJob vuln-scanner と画面の「今すぐ実行」で行える。
    "hub/manifests/security/Jobs/",
]

# 変換後に残っていたら報告する例の値。
MARKERS = re.compile(
    r"(?<![A-Za-z0-9.-])registry\.example\.com|(?<![A-Za-z0-9.-])(?:llm|mcp1|keycloak|hub)\.example\.com(?![A-Za-z0-9-])"
    r"|192\.168\.\d+\.\d+|\brke2-\d+\b"
)

WORKLOAD_KINDS = ("Deployment", "StatefulSet", "DaemonSet", "Job", "CronJob")

SECRET_SHARE_HOLDERS = (
    "http://secret-share-holder-1.secret-share.svc.cluster.local:8700,"
    "http://secret-share-holder-2.secret-share.svc.cluster.local:8700"
)


def text_rules():
    registry = env("REGISTRY", required=True)
    tag = env("IMAGE_TAG", required=True)
    rules = []
    rules.append((
        re.compile(r"(?<![A-Za-z0-9.-])registry\.example\.com/oauth2-proxy:[A-Za-z0-9._-]+"),
        env("OAUTH2_PROXY_IMAGE", required=True),
    ))
    for name in SELF_BUILT:
        rules.append((
            re.compile(r"(?<![A-Za-z0-9.-])registry\.example\.com/" + re.escape(name) + r":[A-Za-z0-9._-]+"),
            "%s/%s:%s" % (registry, name, tag),
        ))
    hosts = [
        ("llm.example.com", env("LLM_HOST", required=True)),
        ("mcp1.example.com", env("MCP_HOST", required=True)),
        ("keycloak.example.com", env("AUTH_HOST", required=True)),
        ("hub.example.com", env("HUB_HOST", required=True)),
    ]
    for old, new in hosts:
        rules.append((re.compile(r"(?<![A-Za-z0-9.-])" + re.escape(old) + r"(?![A-Za-z0-9-])"), new))
    rules.append((re.compile(r"minioadminpassword"), env("S3_SECRET_KEY", required=True)))
    # スポークのカーネルのマニフェストは GPU 用のイメージを指しているが、中身の Python と
    # pip は同じなので、ハブと同じ CPU 用のイメージを使う (torch は起動時に CPU 版を入れる)。
    rules.append((
        re.compile(r"(?<![A-Za-z0-9.-])registry\.example\.com/rag-backend-gpu-offline:[A-Za-z0-9._-]+"),
        "%s/rag-backend-cpu-offline:%s" % (registry, tag),
    ))
    return rules


def load_yaml():
    try:
        import yaml  # noqa: F401
    except ImportError:
        die("PyYAML がありません (install.sh が用意する仮想環境で実行してください)")
    import yaml

    class LiteralDumper(yaml.SafeDumper):
        pass

    def str_presenter(dumper, data):
        if "\n" in data:
            return dumper.represent_scalar("tag:yaml.org,2002:str", data, style="|")
        return dumper.represent_scalar("tag:yaml.org,2002:str", data)

    LiteralDumper.add_representer(str, str_presenter)
    return yaml, LiteralDumper


def pod_specs(doc):
    kind = doc.get("kind")
    spec = doc.get("spec") or {}
    if kind in ("Deployment", "StatefulSet", "DaemonSet", "Job"):
        tpl = (spec.get("template") or {}).get("spec")
        if tpl is not None:
            yield tpl
    elif kind == "CronJob":
        tpl = (((spec.get("jobTemplate") or {}).get("spec") or {}).get("template") or {}).get("spec")
        if tpl is not None:
            yield tpl


def containers_of(pod):
    for key in ("initContainers", "containers"):
        for c in pod.get(key) or []:
            yield c


def unpin_pod(pod, pull_secret):
    """内部のノード構成への固定を外す。"""
    pod.pop("nodeSelector", None)
    aff = pod.get("affinity")
    if isinstance(aff, dict):
        aff.pop("nodeAffinity", None)
        anti = aff.get("podAntiAffinity")
        if isinstance(anti, dict):
            anti.pop("requiredDuringSchedulingIgnoredDuringExecution", None)
            if not anti:
                aff.pop("podAntiAffinity")
        if not aff:
            pod.pop("affinity")
    for t in pod.get("topologySpreadConstraints") or []:
        if t.get("whenUnsatisfiable") == "DoNotSchedule":
            t["whenUnsatisfiable"] = "ScheduleAnyway"
    # 自前でビルドしたイメージは Gitea のレジストリから取る。
    pod["imagePullSecrets"] = [{"name": pull_secret}]
    for c in containers_of(pod):
        for p in c.get("ports") or []:
            p.pop("hostPort", None)
        # 連携用の Secret (Google、Slack など) が無くても起動できるようにする。
        for e in c.get("env") or []:
            ref = (e.get("valueFrom") or {}).get("secretKeyRef")
            if isinstance(ref, dict):
                ref["optional"] = True


def set_env(container, name, value):
    envs = container.setdefault("env", [])
    for e in envs:
        if e.get("name") == name:
            e.pop("valueFrom", None)
            e["value"] = value
            return
    envs.append({"name": name, "value": value})


def drop_env(container, names):
    container["env"] = [e for e in container.get("env") or [] if e.get("name") not in names]


def special_rules(doc):
    """特定のリソースだけに当てる直し。"""
    kind = doc.get("kind")
    meta = doc.get("metadata") or {}
    name, ns = meta.get("name"), meta.get("namespace")

    if kind == "Deployment" and (name, ns) == ("ollama", "rag"):
        # Intel GPU (/dev/dri の Vulkan) 前提を外し、CPU で動かす。
        pod = doc["spec"]["template"]["spec"]
        pod["volumes"] = [v for v in pod.get("volumes") or [] if v.get("name") != "dev-dri"]
        for c in pod.get("containers") or []:
            c["volumeMounts"] = [m for m in c.get("volumeMounts") or [] if m.get("name") != "dev-dri"]
            sc = c.get("securityContext") or {}
            sc.pop("privileged", None)
            if not sc:
                c.pop("securityContext", None)
            drop_env(c, {"OLLAMA_VULKAN"})

    elif kind == "Deployment" and (name, ns) == ("secret-share", "secret-share"):
        # 保管役はスポークではなくハブの中の 2 つ (install.sh が立てる)。
        for c in doc["spec"]["template"]["spec"].get("containers") or []:
            set_env(c, "HOLDERS", SECRET_SHARE_HOLDERS)
            set_env(c, "HOLDER_NAMES", "local-1,local-2")
            set_env(c, "SELF_NAME", "hub")

    elif kind == "ConfigMap" and (name, ns) == ("secret-share-trusted-issuers", "secret-share"):
        # 他クラスターの ServiceAccount は受け付けない (自クラスターの TokenReview だけ)。
        doc["data"] = {"trusted-issuers.json": '{"sources": []}\n'}

    elif kind == "Deployment" and (name, ns) == ("opensearch", "opensearch"):
        # 本体はボリュームの data を subPath で使う。subPath の置き場は本体が起動するときに
        # kubelet が root の持ち物として作るので、fix-permissions の chown の後にできて
        # 書けなくなる (新しいボリュームのとき)。先に作ってから持ち主を直す。
        for c in doc["spec"]["template"]["spec"].get("initContainers") or []:
            if c.get("name") == "fix-permissions":
                c["command"] = ["sh", "-c", "mkdir -p /data/data\nchown -R 1000:1000 /data\n"]

    elif kind == "Deployment" and (name, ns) == ("pulsar", "milvus"):
        # Pulsar は uid 10000 で動く。新しいボリュームは root の持ち物なので書けない。
        # opensearch と同じく、起動前に root の init コンテナーで持ち主を直す。
        pod = doc["spec"]["template"]["spec"]
        inits = [c for c in pod.get("initContainers") or [] if c.get("name") != "fix-permissions"]
        inits.insert(0, {
            "name": "fix-permissions",
            "image": "busybox:1.36",
            "command": ["sh", "-c", "chown -R 10000:0 /pulsar/data\nchmod -R g+rwX /pulsar/data\n"],
            "securityContext": {"runAsUser": 0},
            "volumeMounts": [{"name": "pulsar-data-local", "mountPath": "/pulsar/data"}],
        })
        pod["initContainers"] = inits

    elif kind == "Deployment" and (name, ns) == ("tunnel-server", "mcp"):
        # マニフェストにあるそのほかのスポークの口を外し、同居スポークの口だけにする。
        ports = [
            {"containerPort": 8080, "name": "grpc", "protocol": "TCP"},
            {"containerPort": 9090, "name": "metrics", "protocol": "TCP"},
            {"containerPort": LOCAL_SPOKE_PORT, "name": LOCAL_SPOKE_ID, "protocol": "TCP"},
            {"containerPort": LOCAL_SPOKE_API_PORT, "name": LOCAL_SPOKE_ID + "-api", "protocol": "TCP"},
        ]
        for c in doc["spec"]["template"]["spec"].get("containers") or []:
            c["ports"] = ports

    elif kind == "Service" and (name, ns) == ("tunnel-server", "mcp"):
        doc["spec"]["ports"] = [
            {"name": "grpc", "port": 8080, "targetPort": "grpc", "protocol": "TCP"},
            {"name": "metrics", "port": 9090, "targetPort": "metrics", "protocol": "TCP"},
            {"name": LOCAL_SPOKE_ID, "port": LOCAL_SPOKE_PORT,
             "targetPort": LOCAL_SPOKE_PORT, "protocol": "TCP"},
            {"name": LOCAL_SPOKE_ID + "-api", "port": LOCAL_SPOKE_API_PORT,
             "targetPort": LOCAL_SPOKE_API_PORT, "protocol": "TCP"},
        ]

    elif kind == "Deployment" and (name, ns) == ("openspoke-frontend", "rag-company1"):
        # 画面の CI や脆弱性検査が kubectl で見に行くハブのクラスターの名前。
        for c in doc["spec"]["template"]["spec"].get("containers") or []:
            if c.get("name") == "frontend":
                set_env(c, "NUXT_PUBLIC_HUB_CLUSTER", env("HUB_CLUSTER_NAME", "hub"))
                set_env(c, "NUXT_PUBLIC_IMAGE_REGISTRY", env("REGISTRY", required=True) + "/")

    elif kind == "Deployment" and (name, ns) in (("rag-backend-kernel", "rag-company1"),
                                                ("mcp-company1", "mcp")):
        # ハブのクラスターの名前 (脆弱性検査の記録、スポークを外す処理、スポークの導入の道具が使う)。
        for c in doc["spec"]["template"]["spec"].get("containers") or []:
            set_env(c, "HUB_CLUSTER_NAME", env("HUB_CLUSTER_NAME", "hub"))
        if name == "mcp-company1":
            admin = env("ADMIN_USERNAME", "admin")
            for c in doc["spec"]["template"]["spec"].get("containers") or []:
                set_env(c, "BOOTSTRAP_ADMINS", admin + ",service-account-mcp-server")
                drop_env(c, {"APPLOG_URL", "APPLOG_TOKEN", "NSMDM_URL", "NSMDM_TOKEN"})

    elif kind == "CronJob" and (name, ns) == ("fleet-state-publisher", "rag-company1"):
        # Fleet の管理側はハブのクラスター (install.sh が Fleet を入れる場所)。
        for pod in pod_specs(doc):
            for c in pod.get("containers") or []:
                set_env(c, "FLEET_CLUSTER", env("HUB_CLUSTER_NAME", "hub"))

    elif kind == "ConfigMap" and (name, ns) == ("vuln-scan-cluster-env", "security"):
        doc["data"] = {"SCAN_TARGET_CLUSTER": env("HUB_CLUSTER_NAME", "hub")}

    elif kind == "ServiceAccount" and (name, ns) == ("vuln-scanner", "security"):
        # 検査の Pod が、クラスターの中のレジストリーから検査のイメージを取れるようにする。
        doc["imagePullSecrets"] = [{"name": env("PULL_SECRET_NAME", "openspoke-registry")}]

    elif kind in WORKLOAD_KINDS and ns == "security":
        # 検査の記録に付けるクラスターの名前と、Trivy がイメージを取るときの認証情報。
        for pod in pod_specs(doc):
            for c in pod.get("containers") or []:
                if any(e.get("name") == "CLUSTER_NAME" for e in c.get("env") or []):
                    set_env(c, "CLUSTER_NAME", env("HUB_CLUSTER_NAME", "hub"))
                mounts = [m for m in c.get("volumeMounts") or [] if m.get("name") != "registry-auth"]
                mounts.append({"name": "registry-auth", "mountPath": "/root/.docker", "readOnly": True})
                c["volumeMounts"] = mounts
            vols = [v for v in pod.get("volumes") or [] if v.get("name") != "registry-auth"]
            vols.append({"name": "registry-auth", "secret": {
                "secretName": env("PULL_SECRET_NAME", "openspoke-registry"), "optional": True,
                "items": [{"key": ".dockerconfigjson", "path": "config.json"}]}})
            pod["volumes"] = vols

    elif kind == "Deployment" and (name, ns) == ("keycloak", "keycloak"):
        pod = doc["spec"]["template"]["spec"]
        auth_host = env("AUTH_HOST", required=True)
        for c in pod.get("containers") or []:
            args = [a for a in c.get("args") or [] if not a.startswith("--hostname-strict")]
            if "--import-realm" not in args:
                args.append("--import-realm")
            c["args"] = args
            set_env(c, "KC_HOSTNAME", "https://" + auth_host)
            set_env(c, "KC_HOSTNAME_BACKCHANNEL_DYNAMIC", "true")
            mounts = [m for m in c.get("volumeMounts") or [] if m.get("name") != "realm-import"]
            mounts.append({"name": "realm-import", "mountPath": "/opt/keycloak/data/import", "readOnly": True})
            c["volumeMounts"] = mounts
        vols = [v for v in pod.get("volumes") or [] if v.get("name") != "realm-import"]
        vols.append({"name": "realm-import", "secret": {"secretName": "keycloak-realm"}})
        pod["volumes"] = vols


def storage_rules(doc, storage_class):
    def fix(spec):
        if storage_class:
            spec["storageClassName"] = storage_class
        else:
            spec.pop("storageClassName", None)

    if doc.get("kind") == "PersistentVolumeClaim":
        fix(doc.setdefault("spec", {}))
    elif doc.get("kind") == "StatefulSet":
        for t in (doc.get("spec") or {}).get("volumeClaimTemplates") or []:
            fix(t.setdefault("spec", {}))


NEEDS_STRUCT = re.compile(
    r"^kind:\s*(Deployment|StatefulSet|DaemonSet|Job|CronJob|PersistentVolumeClaim|PersistentVolume)\s*$"
    r"|name:\s*secret-share-trusted-issuers"
    r"|^  name:\s*tunnel-server\s*$"
    r"|^  name:\s*(vuln-scan-cluster-env|vuln-scanner)\s*$",
    re.M,
)


def transform(tree):
    yaml, Dumper = load_yaml()
    rules = text_rules()
    storage_class = env("STORAGE_CLASS", "")
    pull_secret = env("PULL_SECRET_NAME", "openspoke-registry")

    for rel in DROP_FILES:
        path = os.path.join(tree, rel)
        if rel.endswith("/"):
            if os.path.isdir(path):
                for f in os.listdir(path):
                    os.remove(os.path.join(path, f))
                os.rmdir(path)
        elif os.path.exists(path):
            os.remove(path)

    changed = 0
    findings = []
    for base in ("hub/manifests", "hub/manifests.static"):
        root = os.path.join(tree, base)
        for dirpath, _dirs, files in os.walk(root):
            for f in sorted(files):
                if not f.endswith((".yaml", ".yml")):
                    continue
                path = os.path.join(dirpath, f)
                rel = os.path.relpath(path, tree)
                with open(path, encoding="utf-8") as fh:
                    text = fh.read()
                new = text
                for pattern, repl in rules:
                    new = pattern.sub(repl, new)

                if NEEDS_STRUCT.search(new):
                    docs = [d for d in yaml.safe_load_all(new) if d is not None]
                    kept = []
                    for doc in docs:
                        if not isinstance(doc, dict):
                            kept.append(doc)
                            continue
                        # NFS を前提にした PersistentVolume は製品では使わない。
                        if doc.get("kind") == "PersistentVolume":
                            continue
                        for pod in pod_specs(doc):
                            unpin_pod(pod, pull_secret)
                        storage_rules(doc, storage_class)
                        special_rules(doc)
                        kept.append(doc)
                    body = yaml.dump_all(kept, Dumper=Dumper, sort_keys=False,
                                         allow_unicode=True, width=4096)
                    new = ("# このファイルは install.sh がこの環境向けに書き換えたもの。"
                           "元はリポジトリの %s。\n" % rel) + body

                if new != text:
                    with open(path, "w", encoding="utf-8") as fh:
                        fh.write(new)
                    changed += 1

                for i, line in enumerate(new.splitlines(), 1):
                    if MARKERS.search(line):
                        findings.append((rel, i, line.strip()))

    # .openspoke/build.json 内の例の値のレジストリを書き換える (CI ディスパッチャーが読む)。
    build_json_rules = [(
        re.compile(r"(?<![A-Za-z0-9.-])registry\.example\.com(?=/)"),
        env("REGISTRY", required=True),
    )]
    for base in ("hub/source", "spoke/images"):
        root = os.path.join(tree, base)
        if not os.path.isdir(root):
            continue
        for dirpath, _dirs, files in os.walk(root):
            if os.path.basename(dirpath) != ".openspoke":
                continue
            for f in sorted(files):
                if f != "build.json":
                    continue
                path = os.path.join(dirpath, f)
                rel = os.path.relpath(path, tree)
                with open(path, encoding="utf-8") as fh:
                    text = fh.read()
                new = text
                for pattern, repl in build_json_rules:
                    new = pattern.sub(repl, new)
                if new != text:
                    with open(path, "w", encoding="utf-8") as fh:
                        fh.write(new)
                    changed += 1
                for i, line in enumerate(new.splitlines(), 1):
                    if MARKERS.search(line):
                        findings.append((rel, i, line.strip()))

    errors = [x for x in findings if re.match(r"-?\s*image:", x[2]) or '"image_push"' in x[2]]
    print("transform: %d ファイルを書き換えた" % changed)
    if errors:
        for rel, i, line in errors:
            sys.stderr.write("transform: 置き換えられないイメージ: %s:%d: %s\n" % (rel, i, line))
        sys.exit(2)


DROP_KERNELS = "pip uninstall -y -q kernels >/dev/null 2>&1 || true\n"


def transform_spoke(root):
    """スポークのインストーラーに詰めるマニフェスト (root の下) を、この環境向けに直す。

    ハブ側の transform と違い、次の 3 つは変えない。
      - spoke-node=enable のノード指定: インストーラーが「ちょうど 1 台」を確かめ、
        ボリュームを同じノードに集めるのに使う
      - PVC の StorageClass: インストーラーが STORAGE_CLASS で書き換える
      - Secret の参照の必須: 認証情報はハブがインストーラーに渡して作らせる。
        省略可にすると、鍵の無い MCP が起動してしまう

    また、カーネル (rag-backend-cpu-offline) の各コンテナーは、起動の初めに
    イメージの kernels パッケージを外す。イメージには新しい transformers と一緒に
    kernels が入っているが、スポークのカーネルは PVC に入れた transformers 4.x を
    先に読み、その 4.x が kernels を見つけると読み込んで、huggingface_hub の版の
    違いで ImportError になるため (kernels は transformers にとって任意の部品)。
    """
    yaml, Dumper = load_yaml()
    rules = text_rules()
    pull_secret = env("PULL_SECRET_NAME", "openspoke-registry")
    changed = 0
    findings = []
    for dirpath, _dirs, files in os.walk(root):
        for f in sorted(files):
            if not f.endswith((".yaml", ".yml")):
                continue
            path = os.path.join(dirpath, f)
            rel = os.path.relpath(path, root)
            with open(path, encoding="utf-8") as fh:
                text = fh.read()
            new = text
            for pattern, repl in rules:
                new = pattern.sub(repl, new)
            if re.search(r"^kind:\s*(Deployment|StatefulSet|DaemonSet)\s*$", new, re.M):
                docs = [d for d in yaml.safe_load_all(new) if d is not None]
                for doc in docs:
                    if not isinstance(doc, dict):
                        continue
                    for pod in pod_specs(doc):
                        pod["imagePullSecrets"] = [{"name": pull_secret}]
                        for c in containers_of(pod):
                            for port in c.get("ports") or []:
                                port.pop("hostPort", None)
                            cmd = c.get("command") or []
                            if ("/rag-backend-cpu-offline:" in str(c.get("image", ""))
                                    and len(cmd) == 3 and cmd[:2] == ["bash", "-c"]
                                    and DROP_KERNELS not in cmd[2]):
                                cmd[2] = DROP_KERNELS + cmd[2]
                body = yaml.dump_all(docs, Dumper=Dumper, sort_keys=False,
                                     allow_unicode=True, width=4096)
                new = ("# このファイルは install.sh がこの環境向けに書き換えたもの。"
                       "元はリポジトリの spoke/kubernetes/template/%s。\n" % rel) + body
            if new != text:
                with open(path, "w", encoding="utf-8") as fh:
                    fh.write(new)
                changed += 1
            for i, line in enumerate(new.splitlines(), 1):
                if MARKERS.search(line):
                    findings.append((rel, i, line.strip()))
    errors = [x for x in findings if re.match(r"-?\s*image:", x[2])]
    print("transform-spoke: %d ファイルを書き換えた" % changed)
    if errors:
        for rel, i, line in errors:
            sys.stderr.write("transform-spoke: 置き換えられないイメージ: %s:%d: %s\n" % (rel, i, line))
        sys.exit(2)


# ---------------------------------------------------------------- 小道具

def json_get(path):
    data = json.load(sys.stdin)
    cur = data
    for part in [p for p in path.split(".") if p]:
        if isinstance(cur, list):
            try:
                cur = cur[int(part)]
            except (ValueError, IndexError):
                cur = None
        elif isinstance(cur, dict):
            cur = cur.get(part)
        else:
            cur = None
        if cur is None:
            break
    if cur is None:
        return
    if isinstance(cur, (dict, list)):
        print(json.dumps(cur))
    elif isinstance(cur, bool):
        print("true" if cur else "false")
    else:
        print(cur)


def parse_cpu(v):
    v = str(v)
    if v.endswith("m"):
        return float(v[:-1]) / 1000
    return float(v)


def parse_mem_gib(v):
    v = str(v)
    units = {"Ki": 2**10, "Mi": 2**20, "Gi": 2**30, "Ti": 2**40,
             "K": 10**3, "M": 10**6, "G": 10**9, "T": 10**12}
    for u in ("Ki", "Mi", "Gi", "Ti", "K", "M", "G", "T"):
        if v.endswith(u):
            return float(v[:-len(u)]) * units[u] / 2**30
    return float(v) / 2**30


def capacity():
    nodes = json.load(sys.stdin).get("items", [])
    cpu = mem = 0.0
    count = 0
    for n in nodes:
        spec = n.get("spec") or {}
        if spec.get("unschedulable"):
            continue
        taints = [t for t in spec.get("taints") or [] if t.get("effect") in ("NoSchedule", "NoExecute")]
        if taints:
            continue
        alloc = (n.get("status") or {}).get("allocatable") or {}
        cpu += parse_cpu(alloc.get("cpu", 0))
        mem += parse_mem_gib(alloc.get("memory", 0))
        count += 1
    print("%d %.1f %.1f" % (count, cpu, mem))


def pick_node():
    """スポークを置くノードを 1 台選ぶ。スケジュールでき、割り当てできるメモリが最も多いもの。"""
    best = None
    for n in json.load(sys.stdin).get("items", []):
        spec = n.get("spec") or {}
        if spec.get("unschedulable"):
            continue
        if [t for t in spec.get("taints") or [] if t.get("effect") in ("NoSchedule", "NoExecute")]:
            continue
        mem = parse_mem_gib(((n.get("status") or {}).get("allocatable") or {}).get("memory", 0))
        name = (n.get("metadata") or {}).get("name", "")
        if best is None or mem > best[0]:
            best = (mem, name)
    if best:
        print(best[1])


def spoke_doc(cluster_name, url):
    """ハブの台帳 (OpenSearch の spoke_clusters) に書く 1 件。ハブの spoke_register と同じ形。"""
    import datetime
    now = datetime.datetime.now(datetime.timezone.utc).isoformat()
    print(json.dumps({
        "cluster_name": cluster_name,
        "url": url,
        "description": "ハブと同じクラスターに入れたスポーク (install.sh が導入)",
        "env": env("SPOKE_ENV", ""),
        "k8s_distribution": env("SPOKE_DISTRIBUTION", ""),
        "cloudflare_tunnel_id": "",
        "purpose": "ハブのクラスター自身の運用",
        "owner": env("ADMIN_USERNAME", "admin"),
        "status": "active",
        "rancher_managed": False,
        "notes": "spoke_id=%s。tunnel-client はクラスターの中の tunnel-server に直接つなぐ。" % env("SPOKE_ID", ""),
        "created_at": now,
        "updated_at": now,
    }, ensure_ascii=False))


def kubeconfig_body(cluster_name, version, server):
    """カーネルの POST /core/kubeconfig に送る本文。ServiceAccount のトークンで作る kubeconfig。

    CA_B64 と TOKEN_B64 (Secret の data のまま、base64) は引数ではなく環境変数で受け取る
    (コマンドラインに出さないため)。
    """
    import base64
    ca_b64 = env("CA_B64", required=True)
    token = base64.b64decode(env("TOKEN_B64", required=True)).decode()
    kubeconfig = "\n".join([
        "apiVersion: v1",
        "kind: Config",
        "clusters:",
        "- name: %s" % cluster_name,
        "  cluster:",
        "    server: %s" % server,
        "    certificate-authority-data: %s" % ca_b64,
        "users:",
        "- name: openspoke-hub-kubectl",
        "  user:",
        "    token: %s" % token,
        "contexts:",
        "- name: %s" % cluster_name,
        "  context:",
        "    cluster: %s" % cluster_name,
        "    user: openspoke-hub-kubectl",
        "current-context: %s" % cluster_name,
        "",
    ])
    print(json.dumps({
        "cluster_name": cluster_name,
        "k8s_version": version,
        "kubeconfig_yaml": kubeconfig,
        "server_url_override": "",
        "notes": "install.sh が登録。ハブと同じクラスターなので、クラスターの中の API に直接つなぐ。"
                 "ServiceAccount mcp/openspoke-hub-kubectl (cluster-admin) のトークン。",
        "source": "auto",
    }, ensure_ascii=False))


def default_sc():
    for sc in json.load(sys.stdin).get("items", []):
        ann = (sc.get("metadata") or {}).get("annotations") or {}
        if ann.get("storageclass.kubernetes.io/is-default-class") == "true" or \
           ann.get("storageclass.beta.kubernetes.io/is-default-class") == "true":
            print(sc["metadata"]["name"])
            return


def pubkey_from_log():
    key = ""
    for line in sys.stdin:
        line = line.strip()
        if "front ready" not in line:
            continue
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        fields = obj.get("fields") or {}
        key = fields.get("public_key") or obj.get("public_key") or key
    if key:
        print(key)


def tunnel_config():
    rules = [
        {"hostname": env("LLM_HOST", required=True),
         "service": "http://oauth2-proxy.rag-company1.svc.cluster.local:4180"},
        {"hostname": env("AUTH_HOST", required=True),
         "service": "http://keycloak.keycloak.svc.cluster.local:8080"},
        {"hostname": env("MCP_HOST", required=True),
         "service": "http://mcp-company1.mcp.svc.cluster.local:8000"},
        # Gitea はコンテナレジストリの口 (/v2/) だけを外に出す。画面と Git は出さない。
        {"hostname": env("GIT_HOST", required=True), "path": "^/v2/",
         "service": "http://gitea-http.gitea.svc.cluster.local:3000"},
        {"service": "http_status:404"},
    ]
    print(json.dumps({"config": {"ingress": rules}}))


def dns_record(host, target):
    print(json.dumps({"type": "CNAME", "name": host, "content": target, "proxied": True,
                      "comment": "OpenSpoke (install.sh)"}))


def docker_config(args):
    import base64
    if not args or len(args) % 3:
        die("docker-config は host user password の組で指定します")
    auths = {}
    for i in range(0, len(args), 3):
        host, user, pw = args[i:i + 3]
        auths[host] = {"username": user, "password": pw,
                       "auth": base64.b64encode(("%s:%s" % (user, pw)).encode()).decode()}
    print(json.dumps({"auths": auths}))


def storage_class_filter():
    yaml, Dumper = load_yaml()
    sc = env("STORAGE_CLASS", "")
    docs = [d for d in yaml.safe_load_all(sys.stdin.read()) if d is not None]
    for d in docs:
        if isinstance(d, dict):
            storage_rules(d, sc)
    sys.stdout.write(yaml.dump_all(docs, Dumper=Dumper, sort_keys=False, allow_unicode=True, width=4096))


def not_ready():
    for item in json.load(sys.stdin).get("items", []):
        meta = item.get("metadata") or {}
        want = (item.get("spec") or {}).get("replicas", 1)
        if want == 0:
            continue
        have = (item.get("status") or {}).get("readyReplicas") or 0
        if have < want:
            print("%s/%s/%s %d/%d" % (meta.get("namespace"), item.get("kind"), meta.get("name"), have, want))


def main(argv):
    if len(argv) < 2:
        die(__doc__)
    cmd = argv[1]
    if cmd == "transform" and len(argv) == 3:
        transform(argv[2])
    elif cmd == "transform-spoke" and len(argv) == 3:
        transform_spoke(argv[2])
    elif cmd == "json-get" and len(argv) == 3:
        json_get(argv[2])
    elif cmd == "capacity":
        capacity()
    elif cmd == "default-sc":
        default_sc()
    elif cmd == "pick-node":
        pick_node()
    elif cmd == "spoke-doc" and len(argv) == 4:
        spoke_doc(argv[2], argv[3])
    elif cmd == "kubeconfig-body" and len(argv) == 5:
        kubeconfig_body(argv[2], argv[3], argv[4])
    elif cmd == "pubkey-from-log":
        pubkey_from_log()
    elif cmd == "tunnel-config":
        tunnel_config()
    elif cmd == "dns-record" and len(argv) == 4:
        dns_record(argv[2], argv[3])
    elif cmd == "json-str" and len(argv) == 3:
        print(json.dumps(argv[2]))
    elif cmd == "docker-config":
        docker_config(argv[2:])
    elif cmd == "storage-class":
        storage_class_filter()
    elif cmd == "not-ready":
        not_ready()
    else:
        die("使い方が違います: %s" % " ".join(argv[1:]))


if __name__ == "__main__":
    main(sys.argv)
