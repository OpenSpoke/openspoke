//  利用者ごとの権限 (OpenSearch の user_acl) の読み書き口。
//
//  /api/os は読み取りだけを通す口なので、書き換えはここに分けてある。
//  触るのは user_acl という索引 1 本だけ、操作も下の 3 つだけに絞ってある。
//  監査内容の /api/auditspec と同じ作りで、違うのは管理者しか通さない点。
//
//  旧 UI (Streamlit 版 view_users.py) が持っていた
//  「この人はどのクラスターとモジュールを見てよいか」の設定をここで受ける。
//  書き方 (項目名と既定値) は中央ハブの MCP 側 (_get_user_acl_doc) に合わせてある。
//  片方だけ変えると判定がずれるので、変えるときは両方を直すこと。
//
//  使い方: POST /api/useracl
//    { action: "list" }
//        … 登録されている人の権限をまとめて返す
//    { action: "save", username, allowedClusters, allowedModules, notes, displayName, email }
//        … 1 人分を書き換える (無ければ作る)
//    { action: "delete", username }
//        … 登録そのものを消す (= 何も見られない状態に戻す)

import { readBody, getRequestHeaders, createError } from "h3";

const OS_URL = "http://opensearch.opensearch.svc.cluster.local:9200";
const INDEX = "user_acl";

const ADMIN_ROLE = "openspoke_admin";

//  ロールがヘッダーから取れない場合の予備。whoami と同じ。
const ADMIN_EMAILS = new Set<string>();

//  索引が無いときに作る形。中央ハブの MCP 側と同じにしてある。
const MAPPING = {
  mappings: {
    properties: {
      username: { type: "keyword" },
      display_name: { type: "text" },
      email: { type: "keyword" },
      allowed_clusters: { type: "keyword" },
      allowed_modules: { type: "keyword" },
      notes: { type: "text" },
      created_at: { type: "date" },
      updated_at: { type: "date" },
      updated_by: { type: "keyword" },
      last_seen_at: { type: "date" },
    },
  },
};

interface OsResult {
  status: number;
  json: any;
}

async function os(
  method: string,
  path: string,
  body?: unknown,
  timeoutMs = 15000,
): Promise<OsResult> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), timeoutMs);
  try {
    const res = await fetch(`${OS_URL}${path}`, {
      method,
      headers: { "Content-Type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: ctrl.signal,
    });
    const text = await res.text();
    let parsed: any = text;
    try {
      parsed = text ? JSON.parse(text) : null;
    } catch {
      //  JSON でなければそのまま返す
    }
    return { status: res.status, json: parsed };
  } finally {
    clearTimeout(timer);
  }
}

//  索引が無ければ作る。既にあれば何もしない。
async function ensureIndex(): Promise<void> {
  const head = await os("HEAD", `/${INDEX}`);
  if (head.status === 200) return;
  await os("PUT", `/${INDEX}`, MAPPING);
}

//  許可の一覧を整える。空白を落とし、重複を消し、`*` があればそれだけにする。
function cleanList(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  const list = value.map((v) => String(v).trim()).filter(Boolean);
  if (list.includes("*")) return ["*"];
  return [...new Set(list)].sort();
}

//  利用者の名前は索引の文書の名前になるので、素性の確かなものだけ通す。
function cleanUsername(value: unknown): string {
  const name = String(value || "").trim();
  if (!name || name.length > 255) return "";
  if (/[\s/\\?#%]/.test(name)) return "";
  return name;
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

  const operator = pick(
    "x-forwarded-preferred-username",
    "x-auth-request-preferred-username",
    "x-forwarded-email",
    "x-auth-request-email",
    "x-forwarded-user",
  );
  const operatorEmail = pick("x-auth-request-email", "x-forwarded-email");
  const rawRoles = pick("x-forwarded-groups", "x-auth-request-groups");
  const roles = rawRoles
    ? rawRoles
        .split(",")
        .map((r) => r.trim().replace(/^role:/, ""))
        .filter(Boolean)
    : [];

  const isAdmin =
    roles.includes(ADMIN_ROLE) || ADMIN_EMAILS.has(operatorEmail.toLowerCase());

  if (!isAdmin) {
    throw createError({
      statusCode: 403,
      statusMessage: "他の人の権限を見たり変えたりできるのは管理者だけです。",
    });
  }

  const req = await readBody<{
    action?: string;
    username?: string;
    displayName?: string;
    email?: string;
    allowedClusters?: unknown;
    allowedModules?: unknown;
    notes?: string;
  }>(event);

  const action = String(req?.action || "").trim();
  const now = new Date().toISOString();

  try {
    if (action === "list") {
      await ensureIndex();
      const res = await os("POST", `/${INDEX}/_search`, { size: 1000 });
      if (res.status !== 200) {
        return { ok: false, status: res.status, detail: res.json };
      }
      const hits = res.json?.hits?.hits || [];
      return {
        ok: true,
        status: 200,
        data: hits.map((h: any) => ({ ...(h._source || {}), _id: h._id })),
      };
    }

    if (action === "save") {
      const username = cleanUsername(req?.username);
      if (!username) {
        throw createError({
          statusCode: 400,
          statusMessage: "利用者の名前が正しくありません。",
        });
      }
      await ensureIndex();

      //  既にある文書の作成日時などは残す。
      const got = await os("GET", `/${INDEX}/_doc/${encodeURIComponent(username)}`);
      const old = got.status === 200 ? got.json?._source || {} : {};

      const doc: Record<string, unknown> = {
        username,
        display_name: String(req?.displayName || old.display_name || username),
        email: String(req?.email || old.email || ""),
        allowed_clusters: cleanList(req?.allowedClusters),
        allowed_modules: cleanList(req?.allowedModules),
        notes: String(req?.notes ?? old.notes ?? ""),
        created_at: String(old.created_at || now),
        updated_at: now,
        updated_by: operator,
      };

      //  日時の欄に空文字を入れると OpenSearch が受け付けない
      //  (cannot parse empty date)。まだ一度も来ていない人は欄ごと持たせない。
      //  先に権限だけ登録しておく使い方で必ず通る道なので落とさないこと。
      if (old.last_seen_at) doc.last_seen_at = String(old.last_seen_at);

      const put = await os(
        "PUT",
        `/${INDEX}/_doc/${encodeURIComponent(username)}?refresh=true`,
        doc,
      );
      if (put.status !== 200 && put.status !== 201) {
        return { ok: false, status: put.status, detail: put.json };
      }
      return { ok: true, status: put.status, data: doc };
    }

    if (action === "delete") {
      const username = cleanUsername(req?.username);
      if (!username) {
        throw createError({
          statusCode: 400,
          statusMessage: "利用者の名前が正しくありません。",
        });
      }
      const del = await os(
        "DELETE",
        `/${INDEX}/_doc/${encodeURIComponent(username)}?refresh=true`,
      );
      //  もともと登録が無ければ、消えている状態で望みどおりなので良しとする。
      if (del.status !== 200 && del.status !== 404) {
        return { ok: false, status: del.status, detail: del.json };
      }
      return { ok: true, status: del.status, data: null };
    }

    throw createError({
      statusCode: 400,
      statusMessage: `知らない操作です: ${action || "(空)"}`,
    });
  } catch (err: any) {
    //  createError で投げたものはそのまま上へ返す。
    if (err?.statusCode) throw err;
    const message = err instanceof Error ? err.message : String(err);
    return { ok: false, status: 0, detail: message };
  }
});
