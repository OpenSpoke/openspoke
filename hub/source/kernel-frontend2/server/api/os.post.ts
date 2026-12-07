//  ハブ中央の OpenSearch へのプロキシ。
//
//  既存の画面 (Streamlit 版の kernel_api.py) と同じ参照先を使う。
//    opensearch.opensearch.svc.cluster.local:9200
//  スポーク側 (opensearch.rag-spoke) は見ない。
//
//  読み取りだけを通す。更新はカーネルのエンドポイントを使う。
//
//  使い方: POST /api/os  { index, body, path }
//    index を渡せば  /{index}/_search  を叩く。
//    path を渡せば そのパスをそのまま叩く (_cluster/health など)。
//
//  アクセス制御 (2026-11-02 追加):
//    以前はインデックスを問わず誰でも検索できた。user_acl や kubeconfigs を
//    直接読めてしまい、権限の仕組みそのものを素通りできる状態だったため、
//    インデックス単位で絞るようにした。
//      - DENY は管理者でも通さない (認証情報そのものが入っている)
//      - 管理者は DENY 以外を通す
//      - 管理者以外は PUBLIC だけを通す
//    画面が使うインデックスは PUBLIC に揃えてある。新しい画面を足して
//    ここに無いインデックスを読むときは、誰に見せてよいかを決めてから
//    PUBLIC に追加すること。

import { readBody, getRequestHeaders, createError } from "h3";

const OS_URL = "http://opensearch.opensearch.svc.cluster.local:9200";

//  読み取りだけ。_search / _count / _cluster/health / _cat 系に限る。
const ALLOW_PATH = /^\/(_cluster\/health|_cat\/[a-z]+|[a-z0-9_.*-]+\/(_search|_count))$/;

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

//  誰にも通さないインデックス。認証情報そのものが入っている。
const DENY = new Set(["git_credentials", "kubeconfigs"]);

//  管理者以外にも通すインデックス。画面が実際に読むものだけ。
const PUBLIC = new Set([
  "spoke_clusters",
  "spoke_health",
  "nodes_aggregated",
  "fleet_state",
  "gitrepo_metadata",
  "audit_specs",
]);

//  管理者以外にも通すが、自分の分だけに絞るインデックス。
//  値は「誰のものか」が入っている項目名。
//  渡されたクエリを bool の must に入れ、filter で本人の条件を足すので、
//  画面がどんなクエリを投げても範囲は広がらない。
const SELF_SCOPED: Record<string, string> = {
  audit_records: "recorded_by",
};

//  パスからインデックス名を取り出す。_cat や _cluster は空文字。
function indexOf(path: string): string {
  const m = path.match(/^\/([a-z0-9_.*-]+)\/(_search|_count)$/);
  return m ? m[1] : "";
}

export default defineEventHandler(async (event) => {
  const headers = getRequestHeaders(event);

  const pick = (...names: string[]): string => {
    for (const name of names) {
      const value = headers[name.toLowerCase()];
      if (value) return String(value);
    }
    return "";
  };

  const email = pick("x-auth-request-email", "x-forwarded-email");
  const username = pick(
    "x-forwarded-preferred-username",
    "x-auth-request-preferred-username",
    "x-forwarded-email",
    "x-auth-request-email",
    "x-forwarded-user",
  );
  const rawRoles = pick("x-forwarded-groups", "x-auth-request-groups");
  const roles = rawRoles
    ? rawRoles
        .split(",")
        .map((r) => r.trim().replace(/^role:/, ""))
        .filter(Boolean)
    : [];
  const isAdmin =
    roles.includes(ADMIN_ROLE) || ADMIN_EMAILS.has(email.toLowerCase());

  const req = await readBody<{
    index?: string;
    body?: unknown;
    path?: string;
    timeout?: number;
  }>(event);

  const path = req?.index ? `/${req.index}/_search` : (req?.path || "").trim();

  if (!ALLOW_PATH.test(path)) {
    throw createError({
      statusCode: 403,
      statusMessage: `このパスへのプロキシは許可していません: ${path}`,
    });
  }

  const index = indexOf(path);

  //  ワイルドカードは絞り込みをすり抜けるので通さない。
  if (index.includes("*")) {
    throw createError({
      statusCode: 403,
      statusMessage: "インデックス名にワイルドカードは使えません。",
    });
  }

  if (index && DENY.has(index)) {
    throw createError({
      statusCode: 403,
      statusMessage: `インデックス ${index} はこのプロキシからは読めません。`,
    });
  }

  if (!isAdmin) {
    //  _cat や _cluster はインデックス名が丸ごと見えるので管理者のみ。
    if (!index) {
      throw createError({
        statusCode: 403,
        statusMessage: "この操作は管理者のみです。",
      });
    }
    const selfField = SELF_SCOPED[index];
    if (selfField) {
      if (!username) {
        throw createError({
          statusCode: 403,
          statusMessage: "ログイン中のユーザーを特定できません。",
        });
      }
      //  渡されたクエリを must に入れ、filter で本人の条件を足す。
      //  画面がどんなクエリを投げても、ここで範囲が狭まるだけになる。
      const given = (req.body as any)?.query ?? { match_all: {} };
      req.body = {
        ...((req.body as Record<string, unknown>) || {}),
        query: {
          bool: {
            must: [given],
            filter: [{ term: { [selfField]: username } }],
          },
        },
      };
    } else if (!PUBLIC.has(index)) {
      throw createError({
        statusCode: 403,
        statusMessage: `インデックス ${index} を読む権限がありません。`,
      });
    }
  }

  const timeout = Math.min(Math.max(req?.timeout ?? 30, 5), 120);
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), timeout * 1000);

  try {
    const hasBody = req?.body !== undefined && req?.body !== null;
    const res = await fetch(`${OS_URL}${path}`, {
      method: hasBody ? "POST" : "GET",
      headers: { "Content-Type": "application/json" },
      body: hasBody ? JSON.stringify(req.body) : undefined,
      signal: ctrl.signal,
    });

    const text = await res.text();
    let parsed: unknown = text;
    try {
      parsed = JSON.parse(text);
    } catch {
      //  JSON でなければそのまま返す (_cat 系)
    }

    if (!res.ok) return { ok: false, status: res.status, detail: parsed };
    return { ok: true, status: res.status, data: parsed };
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    return { ok: false, status: 0, detail: message };
  } finally {
    clearTimeout(timer);
  }
});
