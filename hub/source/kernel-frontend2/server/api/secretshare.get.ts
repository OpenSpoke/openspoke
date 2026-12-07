//  秘密分散 (secret-share) の点検結果を取る。管理者のみ。
//
//  secret-share の窓口役の GET /v1/inventory を、この Pod の ServiceAccount
//  (system:serviceaccount:rag-company1:openspoke-frontend) のトークンで呼ぶ。
//  窓口役の認可規則 (ConfigMap secret-share-policy) の namespace "*" の
//  inspect にこの主体を書いてある。点検の権限では値は取り出せない。
//
//  返ってくるのは、項目ごとの用途と名前、保管先ごとの断片の有無・座標・長さ・
//  照合用の印、合否だけの点検結果。値も断片もここを通らない。

import { getRequestHeaders, createError } from "h3";
import { readFile } from "node:fs/promises";

const SECRET_SHARE_URL = (
  process.env.SECRET_SHARE_URL || "http://secret-share.secret-share.svc.cluster.local:8800"
).replace(/\/$/, "");
const TOKEN_PATH = "/var/run/secrets/kubernetes.io/serviceaccount/token";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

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
  const rawRoles = pick("x-forwarded-groups", "x-auth-request-groups");
  const roles = rawRoles
    ? rawRoles
        .split(",")
        .map((r) => r.trim().replace(/^role:/, ""))
        .filter(Boolean)
    : [];
  const isAdmin = roles.includes(ADMIN_ROLE) || ADMIN_EMAILS.has(email.toLowerCase());
  if (!isAdmin) {
    throw createError({ statusCode: 403, statusMessage: "この画面は管理者のみです。" });
  }

  let token = "";
  try {
    //  トークンは定期的に入れ替わるので毎回読む
    token = (await readFile(TOKEN_PATH, "utf8")).trim();
  } catch {
    return { ok: false, status: 0, detail: "ServiceAccount のトークンを読めません。" };
  }

  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 60_000);
  try {
    const res = await fetch(`${SECRET_SHARE_URL}/v1/inventory`, {
      headers: { Authorization: `Bearer ${token}` },
      signal: ctrl.signal,
    });
    if (!res.ok) {
      const text = await res.text();
      return { ok: false, status: res.status, detail: text.slice(0, 200) };
    }
    return { ok: true, status: res.status, data: await res.json() };
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    return { ok: false, status: 0, detail: message };
  } finally {
    clearTimeout(timer);
  }
});
