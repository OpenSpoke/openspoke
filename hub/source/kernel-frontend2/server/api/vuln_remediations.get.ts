//  脆弱性修正の対応記録を取得するプロキシ。
//
//  使い方: GET /api/vuln_remediations?cluster=X&module=Y&state=Z&vulnerability_id=W&image_repo=V&limit=N
//    kernel の /core/security/remediations にクエリ文字列をそのまま渡す。
//
//  管理者限定。

import { getRequestHeaders, getQuery, createError } from "h3";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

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

  const q = getQuery(event) as Record<string, any>;
  const params = new URLSearchParams();
  for (const key of [
    "cluster",
    "module",
    "state",
    "vulnerability_id",
    "image_repo",
    "limit",
  ]) {
    const v = q[key];
    if (v !== undefined && v !== null && String(v) !== "") {
      params.set(key, String(v));
    }
  }
  const query = params.toString();
  const url =
    `${cfg.kernelUrl.replace(/\/$/, "")}/core/security/remediations` +
    (query ? `?${query}` : "");

  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 30_000);
  try {
    const res = await fetch(url, { signal: ctrl.signal });
    if (!res.ok) {
      return {
        ok: false,
        error: `kernel /core/security/remediations HTTP ${res.status}`,
      };
    }
    const data = (await res.json()) as any;
    return { ok: true, ...data };
  } catch (err: unknown) {
    return {
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    };
  } finally {
    clearTimeout(timer);
  }
});
