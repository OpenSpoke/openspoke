//  脆弱性検査の予定 (cron 式) を変更する。
//
//  画面の「予定を変える」フォームが叩く裏側。
//  hub/manifests/security/CronJobs/vuln-scanner.yaml の
//  schedule 行だけを GitHub 上で書き換える (GitOps 経路)。
//  書き換えるリポジトリーは NUXT_PUBLIC_MANIFEST_GITHUB_REPO (owner/repo)。
//  空のとき (install.sh で入れ、マニフェストが Gitea の写しにあるとき) は書き換えない。
//  Fleet の polling で数分後に CronJob に反映される。
//  管理者限定。
//
//  cron 式は日本時間で書く。 vuln-scanner.yaml は timeZone: Asia/Tokyo。
//
//  使い方: POST /api/vuln_scanner_schedule
//    body:  { schedule: "0 5 * * *" }   (毎日 05:00 日本時間)
//    返り: { ok, schedule, commitSha, htmlUrl, message }

import { readBody, getRequestHeaders, createError } from "h3";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

const MANIFEST_REPO = process.env.NUXT_PUBLIC_MANIFEST_GITHUB_REPO || "";
const [OWNER, REPO] = MANIFEST_REPO.includes("/") ? MANIFEST_REPO.split("/", 2) : ["", ""];
const PATH =
  "hub/manifests/security/CronJobs/vuln-scanner.yaml";

//  cron 式の緩い検査。5 フィールドで、各フィールドが典型的な文字
//  (数字・星・カンマ・ハイフン・スラッシュ) で構成されているか。
//  詳細な妥当性は kernel 側と Fleet の apply 時に検査される。
function isValidCron(spec: string): boolean {
  const parts = (spec || "").trim().split(/\s+/);
  if (parts.length !== 5) return false;
  const re = /^[\d*,\-/]+$/;
  return parts.every((p) => re.test(p));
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

  const username = pick(
    "x-forwarded-preferred-username",
    "x-auth-request-preferred-username",
    "x-forwarded-email",
    "x-auth-request-email",
  );
  const email = pick("x-auth-request-email", "x-forwarded-email");
  const rawRoles = pick("x-forwarded-groups", "x-auth-request-groups");
  const roles = (rawRoles || "")
    .split(",")
    .map((r) => r.trim().replace(/^role:/, ""))
    .filter(Boolean);
  const isAdmin =
    roles.includes(ADMIN_ROLE) || ADMIN_EMAILS.has(email.toLowerCase());

  if (!isAdmin) {
    throw createError({ statusCode: 403, statusMessage: "この操作は管理者のみです。" });
  }

  if (!OWNER || !REPO) {
    throw createError({
      statusCode: 409,
      statusMessage:
        "この環境では、画面から予定を変えられません。clone したリポジトリーの " +
        "hub/manifests/security/CronJobs/vuln-scanner.yaml の schedule を直し、bash install.sh configure を実行してください。",
    });
  }

  const body = await readBody<{ schedule?: string }>(event);
  const schedule = String(body?.schedule || "").trim();
  if (!schedule) {
    throw createError({ statusCode: 400, statusMessage: "schedule は必須です。" });
  }
  if (!isValidCron(schedule)) {
    throw createError({
      statusCode: 400,
      statusMessage: "cron 式として認識できません (5 フィールド、数字・星・カンマ・ハイフン・スラッシュのみ)。",
    });
  }

  //  vuln-scanner.yaml の
  //      schedule: "0 5 * * *"
  //  の中身だけを書き換える。他の行を触らないよう、ダブルクォートの
  //  中身だけにマッチさせる。
  //  kernel regex-replace は Python の rx.subn() なので後方参照は \g<N>。
  //  JS 流の $1 を送るとそのまま書かれ、 行が `$10 5 * * *$2` になって
  //  YAML が壊れ、 Fleet が適用できなくなる (2026-11-21 に実際に起きた)。
  const pattern = '^(\\s*schedule:\\s*")[^"]*(")';
  const replacement = `\\g<1>${schedule}\\g<2>`;
  const expectedLine = new RegExp(
    `^\\s*schedule:\\s*"${schedule.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}"\\s*$`,
  );

  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 60_000);

  const kernelHeaders = {
    "Content-Type": "application/json",
    //  変更の持ち主を kernel に伝える。
    "X-Forwarded-User": username,
    "X-Forwarded-Email": email,
    "X-Forwarded-Groups": rawRoles,
  };
  const kernelReplaceUrl = `${cfg.kernelUrl.replace(/\/$/, "")}/core/github/regex-replace`;

  try {
    //  先に書き込まずに結果だけを見る。 書き換え後の行が
    //  schedule: "<新しい式>" になっていなければ commit しない。
    const dryRes = await fetch(kernelReplaceUrl, {
      method: "POST",
      headers: kernelHeaders,
      body: JSON.stringify({
        owner: OWNER,
        repo: REPO,
        path: PATH,
        pattern,
        replacement,
        max_count: 1,
        dry_run: true,
        user_id: username,
      }),
      signal: ctrl.signal,
    });
    const dry: any = await dryRes.json().catch(() => ({}));
    const sample: any[] = Array.isArray(dry?.sample) ? dry.sample : [];
    if (
      !dryRes.ok ||
      !dry?.ok ||
      Number(dry?.replacements || 0) !== 1 ||
      sample.length !== 1 ||
      !expectedLine.test(String(sample[0]?.after || ""))
    ) {
      return {
        ok: false,
        error:
          "書き換え前の確認で止めました (何も変えていません): " +
          String(dry?.error || sample[0]?.after || `replacements=${dry?.replacements ?? "?"}`)
            .trim()
            .slice(0, 160),
      };
    }

    const res = await fetch(kernelReplaceUrl, {
      method: "POST",
      headers: kernelHeaders,
      body: JSON.stringify({
        owner: OWNER,
        repo: REPO,
        path: PATH,
        pattern,
        replacement,
        message: `security: 脆弱性検査の予定を "${schedule}" (日本時間) に変更 (画面から)`,
        max_count: 1,
        dry_run: false,
        user_id: username,
      }),
      signal: ctrl.signal,
    });

    const text = await res.text();
    let parsed: any;
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = { ok: false, error: text };
    }

    if (!res.ok || !parsed?.ok) {
      return {
        ok: false,
        error:
          parsed?.error ||
          parsed?.detail ||
          `GitHub への書き換えが失敗しました (status ${res.status})`,
      };
    }

    const replacements = Number(parsed?.replacements || 0);
    if (replacements === 0) {
      return {
        ok: false,
        error:
          "書き換えの対象が見つかりませんでした。vuln-scanner.yaml の形が想定と違います。",
      };
    }

    return {
      ok: true,
      schedule,
      commitSha: String(parsed?.commit_sha || ""),
      htmlUrl: String(parsed?.html_url || ""),
      replacements,
      message:
        "GitHub に反映しました。Fleet が polling で拾い、数分後に CronJob の schedule に適用されます。",
    };
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    return { ok: false, error: `GitHub 書き換えで例外: ${message}` };
  } finally {
    clearTimeout(timer);
  }
});
