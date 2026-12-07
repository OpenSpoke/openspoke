//  外部から到達できるイメージを求める。
//
//  脆弱性の深刻度 (CVSS) には「外部から届くかどうか」が入っていない。
//  クラスターの中だけで動くコンテナの緊急と、公開している入口の緊急が
//  同じ扱いになるため、画面で区別できるようにこちらで到達性を出す。
//
//  判定の筋道:
//    1. cloudflared のトンネル設定に載っているホスト名を読む。
//       この環境で外から入る口を決めるのはトンネルであって Ingress では
//       ない。Ingress はトンネルが流し込んだ先の分岐にすぎない。
//    2. そのホスト名を持つ Ingress が指している Service
//       トンネルに経路が無いホスト名の Ingress は数えない。
//    3. type が NodePort / LoadBalancer の Service
//       ノードが私有アドレスしか持たないなら社内からのみ届くとする。
//    4. 上の Service の Endpoints に載っている Pod  … 実際に受けている Pod
//    5. その Pod のイメージ                        … 到達経路に乗っている
//    6. 加えて、受け口そのもの (ingress コントローラーと cloudflared) の
//       Pod のイメージ。これらは Service を介さず外向きの接続で外と接する。
//
//  Pod 名では照合しない。検査の記録は過去の走行のもので、そのときの Pod は
//  もう存在しないため。イメージ (リポジトリー:タグ) で照合する。
//
//  使い方: GET /api/exposure?cluster=rag
//    { ok, cluster, images: [...], reasons: { "<image>": ["...", ...] } }

import { getRequestHeaders, getQuery, createError } from "h3";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

//  受け口そのもの。Service を介さず外と接するので、名前で拾う。
const EDGE_NAMESPACES = ["cloudflared"];
const EDGE_NAME_HINTS = ["ingress-nginx", "cloudflared"];

interface Exec {
  ok: boolean;
  stdout: string;
  stderr: string;
}

async function kubectl(
  kernelUrl: string,
  cluster: string,
  args: string[],
  timeout = 60,
): Promise<Exec> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), (timeout + 15) * 1000);
  try {
    const res = await fetch(`${kernelUrl.replace(/\/$/, "")}/core/kubectl/execute`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ cluster_name: cluster, args, timeout }),
      signal: ctrl.signal,
    });
    if (!res.ok) {
      return { ok: false, stdout: "", stderr: `status ${res.status}` };
    }
    const out = (await res.json()) as any;
    return {
      ok: (out?.exit_code ?? -1) === 0,
      stdout: String(out?.stdout || ""),
      stderr: String(out?.stderr || ""),
    };
  } catch (err: unknown) {
    return {
      ok: false,
      stdout: "",
      stderr: err instanceof Error ? err.message : String(err),
    };
  } finally {
    clearTimeout(timer);
  }
}

function parseJson(text: string): any {
  try {
    return JSON.parse(text || "{}");
  } catch {
    return {};
  }
}

//  私有アドレスかどうか。ノードのポートが開いていても、ノードが私有
//  アドレスしか持たないなら、社内からは届くがインターネットからは届かない。
//  ホスト名など IP でないものは判断できないので私有側に寄せる。
function isPrivateAddr(a: string): boolean {
  const s = (a || "").trim().toLowerCase();
  if (!s) return true;
  if (s.startsWith("127.") || s.startsWith("10.") || s.startsWith("192.168.")) return true;
  if (/^172\.(1[6-9]|2[0-9]|3[01])\./.test(s)) return true;
  if (s.startsWith("169.254.")) return true;
  if (s === "::1" || s.startsWith("fc") || s.startsWith("fd") || s.startsWith("fe80:")) {
    return true;
  }
  //  IPv4 でも IPv6 でもない文字列 (ホスト名) は判断しない。
  if (!/^[0-9.]+$/.test(s) && !s.includes(":")) return true;
  return false;
}

//  cloudflared のトンネル設定に載っているホスト名を読む。
//
//  この環境で外から入る口を決めるのはトンネルの設定であって Ingress では
//  ない。Ingress はトンネルが流し込んだ先の分岐にすぎない。トンネルに
//  載っていないホスト名の Ingress は、クラスターの中からしか届かない。
//  これを見ていなかったため、2026-11-03 に mcp-app.example.com を
//  「外部から到達できる」と誤判定した (実際はトンネルに経路が無かった)。
async function readTunnelHosts(
  kernelUrl: string,
  cluster: string,
): Promise<{ hosts: Set<string>; ok: boolean; note: string }> {
  const hosts = new Set<string>();

  for (const ns of EDGE_NAMESPACES) {
    for (const kind of ["secret", "configmap"]) {
      const out = await kubectl(kernelUrl, cluster, ["get", kind, "-n", ns, "-o", "json"]);
      if (!out.ok) continue;

      for (const item of parseJson(out.stdout).items || []) {
        for (const [key, raw] of Object.entries(item?.data || {})) {
          if (!/config\.ya?ml$/i.test(key)) continue;

          let text = String(raw || "");
          if (kind === "secret") {
            try {
              text = Buffer.from(text, "base64").toString("utf8");
            } catch {
              continue;
            }
          }
          //  トンネルの設定でないものを拾わないよう ingress: の有無を見る。
          if (!/^\s*ingress\s*:/m.test(text)) continue;

          for (const m of text.matchAll(/^\s*-?\s*hostname\s*:\s*"?([^"\s#]+)"?/gm)) {
            hosts.add(m[1].trim().toLowerCase());
          }
        }
      }
    }
  }

  if (hosts.size === 0) {
    //  読めなかったときは安全側に倒す。Ingress をすべて公開として数え、
    //  その事実を画面に返す。黙って「到達なし」にしてはいけない。
    return {
      hosts,
      ok: false,
      note:
        "cloudflared のトンネル設定を読めませんでした。" +
        "Ingress をすべてインターネットに公開しているものとして数えています。",
    };
  }
  return { hosts, ok: true, note: "" };
}

//  ノードに公開アドレスが付いているか。NodePort の到達範囲を決める。
async function readNodePublic(
  kernelUrl: string,
  cluster: string,
): Promise<{ isPublic: boolean; publicAddrs: string[] }> {
  const out = await kubectl(kernelUrl, cluster, [
    "get",
    "nodes",
    "-o",
    'jsonpath={range .items[*]}{range .status.addresses[*]}{.type}{"="}{.address}{" "}{end}{end}',
  ]);

  const publicAddrs: string[] = [];
  for (const pair of (out.ok ? out.stdout : "").split(/\s+/).filter(Boolean)) {
    const i = pair.indexOf("=");
    if (i < 0) continue;
    const type = pair.slice(0, i);
    const addr = pair.slice(i + 1);
    if (type !== "ExternalIP" && type !== "InternalIP") continue;
    if (!isPrivateAddr(addr)) publicAddrs.push(addr);
  }

  return { isPublic: publicAddrs.length > 0, publicAddrs };
}

export default defineEventHandler(async (event) => {
  const cfg = useRuntimeConfig();
  const headers = getRequestHeaders(event);

  const pick = (...names: string[]): string => {
    for (const name of names) {
      const v = headers[name.toLowerCase()];
      if (v) return String(v);
    }
    return "";
  };

  const email = pick("x-auth-request-email", "x-forwarded-email");
  const roles = (pick("x-forwarded-groups", "x-auth-request-groups") || "")
    .split(",")
    .map((r) => r.trim().replace(/^role:/, ""))
    .filter(Boolean);
  const isAdmin =
    roles.includes(ADMIN_ROLE) || ADMIN_EMAILS.has(email.toLowerCase());

  if (!isAdmin) {
    throw createError({ statusCode: 403, statusMessage: "この操作は管理者のみです。" });
  }

  const q = getQuery(event);
  const cluster = String(q.cluster || useRuntimeConfig().public.hubCluster);
  if (!/^[a-z0-9][a-z0-9-]*$/.test(cluster)) {
    throw createError({ statusCode: 400, statusMessage: "クラスター名が不正です。" });
  }

  const kernel = cfg.kernelUrl;
  const reasons: Record<string, Set<string>> = {};
  const add = (image: string, why: string): void => {
    const key = String(image || "").trim();
    if (!key) return;
    if (!reasons[key]) reasons[key] = new Set<string>();
    reasons[key].add(why);
  };

  //  ---- Pod とイメージの対応表 ----
  //  -o json は 200 Pod 近くあると重いので、必要な 3 項目だけ取る。
  const podsOut = await kubectl(kernel, cluster, [
    "get",
    "pods",
    "-A",
    "-o",
    "custom-columns=NS:.metadata.namespace,NAME:.metadata.name,IMAGES:.spec.containers[*].image",
    "--no-headers",
  ]);
  if (!podsOut.ok) {
    return { ok: false, cluster, error: `Pod 一覧を取れません: ${podsOut.stderr}` };
  }

  const podImages = new Map<string, string[]>();
  for (const line of podsOut.stdout.split("\n")) {
    const cols = line.trim().split(/\s+/);
    if (cols.length < 3) continue;
    const [ns, name] = cols;
    const images = cols.slice(2).join(",").split(",").filter(Boolean);
    podImages.set(`${ns}/${name}`, images);
  }

  //  ---- 受け口そのもの ----
  for (const [key, images] of podImages) {
    const [ns, name] = key.split("/");
    const isEdge =
      EDGE_NAMESPACES.includes(ns) ||
      EDGE_NAME_HINTS.some((h) => name.includes(h));
    if (isEdge) {
      for (const im of images) add(im, `外と接する受け口 (${ns}/${name})`);
    }
  }

  //  ---- トンネルの設定とノードのアドレスを先に読む ----
  const tunnel = await readTunnelHosts(kernel, cluster);
  const nodes = await readNodePublic(kernel, cluster);

  //  ---- Ingress が指す Service ----
  const targets: { ns: string; name: string; why: string }[] = [];
  //  トンネルに載っていない Ingress。数えない理由を画面に出せるよう控える。
  const notRouted: string[] = [];

  const ingOut = await kubectl(kernel, cluster, ["get", "ingress", "-A", "-o", "json"]);
  if (ingOut.ok) {
    for (const item of parseJson(ingOut.stdout).items || []) {
      const ns = String(item?.metadata?.namespace || "");
      const name = String(item?.metadata?.name || "");
      const hosts = (item?.spec?.rules || [])
        .map((r: any) => String(r?.host || ""))
        .filter(Boolean);

      //  トンネルに載っているホスト名だけを公開として数える。
      //  設定が読めなかったときは安全側に倒して全部通す。
      const routed = tunnel.ok
        ? hosts.filter((h: string) => tunnel.hosts.has(h.toLowerCase()))
        : hosts;

      if (hosts.length > 0 && routed.length === 0) {
        notRouted.push(`${ns}/${name} (${hosts.join(", ")})`);
        continue;
      }

      //  ホスト名の無い Ingress は、ノードに公開アドレスが無ければ
      //  インターネットからは届かない。
      if (hosts.length === 0 && !nodes.isPublic) {
        notRouted.push(`${ns}/${name} (ホスト名なし)`);
        continue;
      }

      const label = routed.length > 0 ? routed.join(", ") : name;
      const names = new Set<string>();
      const def = item?.spec?.defaultBackend?.service?.name;
      if (def) names.add(String(def));
      for (const rule of item?.spec?.rules || []) {
        for (const p of rule?.http?.paths || []) {
          const n = p?.backend?.service?.name;
          if (n) names.add(String(n));
        }
      }
      for (const n of names) {
        targets.push({ ns, name: n, why: `インターネットに公開している入口 (${label})` });
      }
    }
  }

  //  ---- ノードのポートが開く Service ----
  //
  //  NodePort はノードのアドレスで届く。ノードが私有アドレスしか持たない
  //  なら、社内ネットワークからは届くがインターネットからは届かない。
  //  この区別をしないと、社内しか届かないものを外部到達ありとして
  //  最優先の表に出してしまう。
  //  LoadBalancer は割り当てられたアドレスで決まる。
  const svcOut = await kubectl(kernel, cluster, ["get", "svc", "-A", "-o", "json"]);
  if (svcOut.ok) {
    for (const item of parseJson(svcOut.stdout).items || []) {
      const type = String(item?.spec?.type || "");
      if (type !== "NodePort" && type !== "LoadBalancer") continue;

      let why: string;
      if (type === "LoadBalancer") {
        const lbs = (item?.status?.loadBalancer?.ingress || [])
          .map((x: any) => String(x?.ip || x?.hostname || ""))
          .filter(Boolean);
        const pub = lbs.filter((a: string) => !isPrivateAddr(a));
        why =
          pub.length > 0
            ? `インターネットに公開している入口 (LoadBalancer ${pub.join(", ")})`
            : `社内ネットワークから到達 (LoadBalancer ${lbs.join(", ") || "アドレス未割り当て"})`;
      } else {
        //  ノードに公開アドレスがあっても、上流の経路と防火壁で止まって
        //  いれば外からは届かない。ここで分かるのは「アドレスは公開の
        //  ものである」ことだけなので、断定しない。
        why = nodes.isPublic
          ? `ノードに公開アドレスがある (NodePort。${nodes.publicAddrs.join(", ")}。経路が通っているかは未確認)`
          : "社内ネットワークから到達 (NodePort、ノードは私有アドレスのみ)";
      }

      targets.push({
        ns: String(item?.metadata?.namespace || ""),
        name: String(item?.metadata?.name || ""),
        why,
      });
    }
  }

  //  ---- Service が受けている Pod ----
  //
  //  1 段だけ辿ると、認証プロキシ (oauth2-proxy) までしか届かない。
  //  llm.example.com の Ingress が指しているのは oauth2-proxy で、
  //  実体はその後ろの openspoke-frontend なので、プロキシの設定に書かれた
  //  転送先 (--upstream=http://<service>.<namespace>.svc...) も辿る。
  //  循環や際限のない追跡を避けるため 3 段まで。
  const UPSTREAM_RE = /https?:\/\/([a-z0-9][a-z0-9-]*)\.([a-z0-9][a-z0-9-]*)\.svc/g;
  const seenService = new Set<string>();

  let queue = targets;
  for (let depth = 0; depth < 3 && queue.length > 0; depth++) {
    const next: typeof targets = [];

    for (const t of queue) {
      if (!t.ns || !t.name) continue;
      const svcKey = `${t.ns}/${t.name}`;
      if (seenService.has(svcKey)) continue;
      seenService.add(svcKey);

      const epOut = await kubectl(kernel, cluster, [
        "get",
        "endpoints",
        t.name,
        "-n",
        t.ns,
        "-o",
        "json",
      ]);
      if (!epOut.ok) continue;

      for (const subset of parseJson(epOut.stdout).subsets || []) {
        for (const addr of subset?.addresses || []) {
          const ref = addr?.targetRef;
          if (!ref || ref.kind !== "Pod") continue;
          const podNs = String(ref.namespace || t.ns);
          const podName = String(ref.name);

          for (const im of podImages.get(`${podNs}/${podName}`) || []) {
            add(im, t.why);
          }

          //  この Pod が他の Service へ転送しているなら、その先も辿る。
          const podOut = await kubectl(kernel, cluster, [
            "get",
            "pod",
            podName,
            "-n",
            podNs,
            "-o",
            "json",
          ]);
          if (!podOut.ok) continue;
          const spec = parseJson(podOut.stdout)?.spec || {};
          const text = JSON.stringify([
            ...(spec.containers || []).map((c: any) => [c.command, c.args, c.env]),
          ]);
          for (const m of text.matchAll(UPSTREAM_RE)) {
            const [, svc, ns] = m;
            if (`${ns}/${svc}` === svcKey) continue;
            next.push({
              ns,
              name: svc,
              why: `${t.why} の後ろ (${podNs}/${podName} が転送)`,
            });
          }
        }
      }
    }

    queue = next;
  }

  const out: Record<string, string[]> = {};
  for (const [im, set] of Object.entries(reasons)) out[im] = [...set].sort();

  return {
    ok: true,
    cluster,
    images: Object.keys(out).sort(),
    reasons: out,
    checkedPods: podImages.size,
    //  判定の根拠。何を見て決めたのかを画面でも示せるようにする。
    tunnelHosts: [...tunnel.hosts].sort(),
    tunnelOk: tunnel.ok,
    tunnelNote: tunnel.note,
    nodePublic: nodes.isPublic,
    nodePublicAddrs: nodes.publicAddrs,
    //  Ingress はあるがトンネルに経路が無いもの。クラスター内のみ。
    notRoutedIngress: notRouted.sort(),
  };
});
