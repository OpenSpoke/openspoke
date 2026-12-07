//  カーネルへのプロキシ。
//
//  画面からカーネルを直接叩かせない。ブラウザーからは届かない場所に
//  あるのと、認証の情報を外に出さないため。
//
//  使い方: POST /api/kernel  { path, method, body, timeout }
//    path はカーネルのパス (例 "/core/kubectl/execute")。
//    許可する先は下の一覧に書いたものだけ。
//
//  アクセス制御 (2026-11-02 追加):
//    以前は ALLOW に載っているパスなら誰でも叩けた。画面側のフィルタは
//    ブラウザーの中にしかないので、開発者ツールからここを直接呼べば
//    絞り込みを回避できる状態だった。そこで
//      - ADMIN_ONLY に載るパスは管理者のみ
//      - CLUSTER_SCOPED に載るパスは user_acl の allowed_clusters で判定
//    を追加した。カーネル側にも同じ判定を置いて多層防御にするのが本筋で、
//    そちらは別途。

import { readBody, getRequestHeaders, createError } from "h3";

const OS_URL = "http://opensearch.opensearch.svc.cluster.local:9200";
const ACL_INDEX = "user_acl";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

//  プロキシを許可する先。前方一致で見る。
//  ここに無いパスは 403 で断る (画面から任意の場所を叩けないように)。
const ALLOW = [
  "/core/kubectl/",
  "/core/kubeconfig",
  "/core/clusters",
  "/core/k8s/",
  "/core/fleet/",
  "/core/ledger",
  "/core/module",
  "/core/bundle",
  "/core/nodes",
  "/core/spoke",
  "/core/handoff/",
  "/core/knowledge/",
  "/core/embedding/",
  "/core/git_credentials/",
  "/core/project/",
  "/core/spawn",
  "/core/chat/",
  "/core/usage/",
  "/core/user_acl",
  "/core/security/",
  "/core/jev/",
  "/core/orchestrate",
  "/core/claude/",
  "/core/graph/",
  "/core/sysml/",
];

//  カーネルには /core 以外にもエンドポイントがある。使用量はそちら。
const ALLOW_EXTRA = ["/api/usage/"];

//  管理者のみ。kubeconfig と Git の資格情報はそれ自体が秘密なので、
//  カーネル側でも弾くが、ここでも止めておく。
//  git_credentials はここに入れない。カーネル側の
//  _require_admin_or_self_user が「管理者なら全部、それ以外は
//  scope_type=user かつ scope_id が自分のログイン識別子と一致するときだけ」
//  を判定しており、一般ユーザーも自分の個人トークンを扱えるため。
//  ここで止めると自分の分まで触れなくなる。
const ADMIN_ONLY = [
  "/core/kubeconfig",
  "/core/user_acl",
  "/core/security/",
  "/core/usage/",
  "/api/usage/",
  //  知識ベースの一括分類 (SysML/Markdown 判別) は管理者のみ (2026-11-05)。
  "/core/handoff/classify_all_topics",
];

//  管理者以外には自分のものだけを返させるエンドポイント。
//  カーネル側が user_id での絞り込みに対応している (project/list は
//  owners または members、spawn/list は user_id で一致を見る) ので、
//  ここで user_id をログイン中のユーザーに固定する。
//  管理者は固定しないので全件見える。
const USER_SCOPED = [
  "/core/project/list",
  "/core/spawn/list",
  "/core/spawn/list_questions",
];

//  知識ベース (handoff) の読み出し先。 管理者ではないときに author を
//  ログイン中の利用者で強制固定する。 画面側でも同じ値を送るが、
//  ブラウザーを迂回して直接ここを叩かれるのを封じる守り。
//  カーネル側で同じ判定を持たせるのが本筋だが、 まずはここで止める。
const HANDOFF_AUTHOR_SCOPED = [
  "/core/handoff/topics/list",
  "/core/handoff/topics/search_text",
  "/core/handoff/topics/graph",
];

//  クラスター単位で判定するもの。body のどのキーに宛先が入るかを書く。
const CLUSTER_SCOPED: { prefix: string; keys: string[] }[] = [
  { prefix: "/core/kubectl/", keys: ["cluster_name", "cluster"] },
  { prefix: "/core/k8s/", keys: ["cluster_name", "cluster"] },
];

function asStrings(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.map((v) => String(v)).filter(Boolean);
}

//  user_acl から allowed_clusters を読む。読めなければ空 (= 何も許さない)。
async function allowedClustersOf(username: string): Promise<string[]> {
  if (!username) return [];
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 5000);
  try {
    const res = await fetch(
      `${OS_URL}/${ACL_INDEX}/_doc/${encodeURIComponent(username)}`,
      { signal: ctrl.signal },
    );
    if (!res.ok) return [];
    const doc = (await res.json()) as { _source?: Record<string, unknown> };
    return asStrings(doc?._source?.allowed_clusters);
  } catch {
    return [];
  } finally {
    clearTimeout(timer);
  }
}

//  アプリケーションスポークは、自分の名前ではなく載っているクラスターで
//  判定する (utils/acl.ts の isClusterAllowed と同じ規則)。
async function currentClusterOf(name: string): Promise<string> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 5000);
  try {
    const res = await fetch(
      `${OS_URL}/spoke_clusters/_doc/${encodeURIComponent(name)}`,
      { signal: ctrl.signal },
    );
    if (!res.ok) return "";
    const doc = (await res.json()) as { _source?: Record<string, unknown> };
    const src = doc?._source || {};
    if (String(src.kind || "") !== "application") return "";
    return String(src.current_cluster || "");
  } catch {
    return "";
  } finally {
    clearTimeout(timer);
  }
}

export default defineEventHandler(async (event) => {
  const cfg = useRuntimeConfig();
  const body = await readBody<{
    path?: string;
    method?: string;
    body?: any;
    query?: Record<string, string>;
    timeout?: number;
  }>(event);

  const path = (body?.path || "").trim();
  if (!path.startsWith("/")) {
    throw createError({ statusCode: 400, statusMessage: "path を /core/... の形で渡してください" });
  }
  if (!ALLOW.some((p) => path.startsWith(p)) && !ALLOW_EXTRA.some((p) => path.startsWith(p))) {
    throw createError({ statusCode: 403, statusMessage: `この先へのプロキシは許可していません: ${path}` });
  }

  const headers = getRequestHeaders(event);
  const pick = (...names: string[]): string => {
    for (const name of names) {
      const value = headers[name.toLowerCase()];
      if (value) return String(value);
    }
    return "";
  };

  const username = pick(
    "x-forwarded-preferred-username",
    "x-auth-request-preferred-username",
    "x-forwarded-email",
    "x-auth-request-email",
    "x-forwarded-user",
  );
  const email = pick("x-auth-request-email", "x-forwarded-email");
  const rawRoles = pick("x-forwarded-groups", "x-auth-request-groups");
  const roles = rawRoles
    ? rawRoles
        .split(",")
        .map((r) => r.trim().replace(/^role:/, ""))
        .filter(Boolean)
    : [];
  const isAdmin =
    roles.includes(ADMIN_ROLE) || ADMIN_EMAILS.has(email.toLowerCase());

  if (!isAdmin && ADMIN_ONLY.some((p) => path.startsWith(p))) {
    throw createError({
      statusCode: 403,
      statusMessage: "この操作は管理者のみです。",
    });
  }

  if (!isAdmin && USER_SCOPED.includes(path)) {
    if (!username) {
      throw createError({
        statusCode: 403,
        statusMessage: "ログイン中のユーザーを特定できません。",
      });
    }
    body.body = { ...(body.body || {}), user_id: username };
  }

  //  知識ベースの検索・表示は、 管理者以外なら author を強制固定する。
  //  画面側のフィルターを迂回されても、 他人の知識ベースを引けないようにする。
  if (!isAdmin && HANDOFF_AUTHOR_SCOPED.includes(path)) {
    if (!username) {
      throw createError({
        statusCode: 403,
        statusMessage: "ログイン中のユーザーを特定できません。",
      });
    }
    body.body = { ...(body.body || {}), author: username };
  }

  if (!isAdmin) {
    const scoped = CLUSTER_SCOPED.find((s) => path.startsWith(s.prefix));
    if (scoped) {
      let target = "";
      for (const key of scoped.keys) {
        const v = body?.body?.[key] ?? body?.query?.[key];
        if (v) {
          target = String(v);
          break;
        }
      }
      if (!target) {
        throw createError({
          statusCode: 400,
          statusMessage: "対象のクラスターが指定されていません。",
        });
      }
      const allowed = await allowedClustersOf(username);
      let ok = allowed.includes("*") || allowed.includes(target);
      if (!ok) {
        const onCluster = await currentClusterOf(target);
        ok = Boolean(onCluster) && allowed.includes(onCluster);
      }
      if (!ok) {
        throw createError({
          statusCode: 403,
          statusMessage: `クラスター ${target} を操作する権限がありません。`,
        });
      }
    }
  }

  const method = (body?.method || "GET").toUpperCase();
  const timeout = Math.min(Math.max(body?.timeout ?? 60, 5), 600);

  let url = `${cfg.kernelUrl.replace(/\/$/, "")}${path}`;
  if (body?.query && Object.keys(body.query).length > 0) {
    url += `?${new URLSearchParams(body.query).toString()}`;
  }

  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), (timeout + 15) * 1000);

  try {
    const res = await fetch(url, {
      method,
      headers: {
        "Content-Type": "application/json",
        //  誰の操作かをカーネルに伝える (記録と権限の判定に使う)
        "X-Forwarded-User": username,
        "X-Forwarded-Email": email,
        //  ロールも渡す。カーネル側の管理者判定 (git_credentials など) は
        //  X-Forwarded-Groups に role:openspoke_admin があるかだけを見る。
        //  これを落とすと一覧が空になり、登録・削除が 403 になる。
        "X-Forwarded-Groups": rawRoles,
      },
      body: method === "GET" || method === "HEAD" ? undefined : JSON.stringify(body?.body ?? {}),
      signal: ctrl.signal,
    });

    const text = await res.text();
    let parsed: unknown = text;
    try {
      parsed = JSON.parse(text);
    } catch {
      //  JSON でなければそのまま返す
    }

    if (!res.ok) {
      return { ok: false, status: res.status, detail: parsed };
    }
    return { ok: true, status: res.status, data: parsed };
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    return { ok: false, status: 0, detail: message };
  } finally {
    clearTimeout(timer);
  }
});
