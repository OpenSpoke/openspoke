//  脆弱性検査が走らせられるクラスターの一覧を返す。
//
//  spoke_clusters インデックスからクラスターの素性を、
//  kernel /core/kubeconfig から 「kubeconfig が登録されているか」 を取り、
//  突き合わせて 「検査の走らせ先に選べるか」 を判定する。
//
//  使い方: GET /api/vuln_scan_clusters
//    {
//      ok,
//      clusters: [
//        { name, env, distribution, status, rancher, isHub, canTarget, note },
//        ...
//      ]
//    }
//
//  canTarget:
//    - isHub (= rag) は既存の vuln-scanner CronJob で週次に走っている。
//      手動の 1 回きりはハブタブ側の 「今すぐ実行」 を使う。
//    - isHub 以外で kubeconfig が登録済みのクラスターが canTarget=true。
//
//  管理者限定。

import { getRequestHeaders, createError } from "h3";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

const HUB_CLUSTER = process.env.NUXT_PUBLIC_HUB_CLUSTER || "hub";

//  /api/os のプロキシと同じハブ中央の OpenSearch。
const OS_URL = "http://opensearch.opensearch.svc.cluster.local:9200";

interface ClusterOut {
  name: string;
  env: string;
  distribution: string;
  status: string;
  rancher: boolean;
  isHub: boolean;
  canTarget: boolean;
  note: string;
}

function pick(obj: any, ...names: string[]): string {
  for (const n of names) {
    const v = obj?.[n];
    if (v !== undefined && v !== null && v !== "") return String(v);
  }
  return "";
}

async function osSearchRaw(
  index: string,
  body: any,
  timeout: number,
): Promise<{ ok: boolean; hits: any[]; error: string }> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), (timeout + 5) * 1000);
  try {
    const res = await fetch(`${OS_URL}/${index}/_search`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
      signal: ctrl.signal,
    });
    if (res.status === 404) return { ok: true, hits: [], error: "" };
    if (!res.ok) {
      return {
        ok: false,
        hits: [],
        error: `OpenSearch HTTP ${res.status}`,
      };
    }
    const out = (await res.json()) as any;
    const hits = (out?.hits?.hits || []).map((h: any) => ({
      _id: h._id,
      ...(h._source || {}),
    }));
    return { ok: true, hits, error: "" };
  } catch (err: unknown) {
    return {
      ok: false,
      hits: [],
      error: err instanceof Error ? err.message : String(err),
    };
  } finally {
    clearTimeout(timer);
  }
}

async function kernelGetKubeconfigs(
  kernelUrl: string,
): Promise<{ ok: boolean; names: Set<string>; error: string }> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 30_000);
  try {
    const res = await fetch(
      `${kernelUrl.replace(/\/$/, "")}/core/kubeconfig`,
      { signal: ctrl.signal },
    );
    if (!res.ok) {
      return {
        ok: false,
        names: new Set(),
        error: `kernel /core/kubeconfig HTTP ${res.status}`,
      };
    }
    const out = (await res.json()) as any;
    //  kernel /core/kubeconfig GET は { count, entries: [...] } を返す。
    //  念のため items / clusters も見る (将来の拡張や他エンドポイントに備え)。
    const items = (out?.entries || out?.items || out?.clusters || []) as any[];
    const names = new Set<string>();
    for (const r of items) {
      const nm = pick(r, "cluster_name", "name");
      if (nm) names.add(nm);
    }
    return { ok: true, names, error: "" };
  } catch (err: unknown) {
    return {
      ok: false,
      names: new Set(),
      error: err instanceof Error ? err.message : String(err),
    };
  } finally {
    clearTimeout(timer);
  }
}

export default defineEventHandler(async (event) => {
  const cfg = useRuntimeConfig();
  const headers = getRequestHeaders(event);

  const pickHeader = (...names: string[]): string => {
    for (const name of names) {
      const v = headers[name.toLowerCase()];
      if (v) return String(v);
    }
    return "";
  };

  const email = pickHeader("x-auth-request-email", "x-forwarded-email");
  const roles = (pickHeader("x-forwarded-groups", "x-auth-request-groups") || "")
    .split(",")
    .map((r) => r.trim().replace(/^role:/, ""))
    .filter(Boolean);
  const isAdmin =
    roles.includes(ADMIN_ROLE) || ADMIN_EMAILS.has(email.toLowerCase());

  if (!isAdmin) {
    throw createError({ statusCode: 403, statusMessage: "この操作は管理者のみです。" });
  }

  const [spokesGot, kcGot] = await Promise.all([
    osSearchRaw("spoke_clusters", { size: 200 }, 30),
    kernelGetKubeconfigs(cfg.kernelUrl),
  ]);

  if (!spokesGot.ok) {
    return {
      ok: false,
      error: `クラスター一覧を取得できません: ${spokesGot.error}`,
    };
  }

  const haveKubeconfig = kcGot.names;

  const clusters: ClusterOut[] = spokesGot.hits
    .map((c: any) => {
      const name = pick(c, "cluster_name", "name", "_id");
      const isHub = name === HUB_CLUSTER;
      const status = pick(c, "status") || "unknown";
      const canTarget = !isHub && haveKubeconfig.has(name);
      let note = "";
      if (isHub) {
        note = "ハブ。 ハブタブの 「今すぐ実行」 で発火します。";
      } else if (!haveKubeconfig.has(name)) {
        note = "kubeconfig が登録されていないので検査できません。";
      }
      return {
        name,
        env: pick(c, "env", "environment"),
        distribution: pick(c, "k8s_distribution", "distribution", "distro"),
        status,
        rancher: Boolean(c.rancher_managed ?? c.rancher),
        isHub,
        canTarget,
        note,
      };
    })
    .filter((c) => c.name)
    .sort((a, b) => {
      if (a.isHub !== b.isHub) return a.isHub ? -1 : 1;
      if (a.canTarget !== b.canTarget) return a.canTarget ? -1 : 1;
      return a.name.localeCompare(b.name);
    });

  return {
    ok: true,
    clusters,
    kubeconfigWarning: kcGot.ok ? "" : kcGot.error,
  };
});
