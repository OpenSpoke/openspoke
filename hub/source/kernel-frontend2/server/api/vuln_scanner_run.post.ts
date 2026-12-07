//  脆弱性検査を今すぐ 1 回走らせる。
//
//  画面の「今すぐ実行」ボタンが叩く裏側。
//  kubectl create job vuln-scan-manual-<ts> --from=cronjob/vuln-scanner
//  相当の処理。CronJob 本体はそのまま。次の定期実行は変わらない。
//  管理者限定。
//
//  使い方: POST /api/vuln_scanner_run
//    { ok, cluster, jobName, message }

import { getRequestHeaders, createError } from "h3";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

const CLUSTER = process.env.NUXT_PUBLIC_HUB_CLUSTER || "hub";
const NAMESPACE = "security";
const CRONJOB_NAME = "vuln-scanner";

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

function pad2(n: number): string {
  return String(n).padStart(2, "0");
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

  //  Job 名。CronJob から --from で起こすと suffix はユーザー指定必須。
  //  手動発火と分かるように vuln-scan-manual- を前置して、
  //  UTC の年月日と時分秒を続ける。同じ分に 2 回押しても秒で区別できる。
  const now = new Date();
  const ts =
    `${now.getUTCFullYear()}${pad2(now.getUTCMonth() + 1)}${pad2(now.getUTCDate())}` +
    `-${pad2(now.getUTCHours())}${pad2(now.getUTCMinutes())}${pad2(now.getUTCSeconds())}`;
  const jobName = `vuln-scan-manual-${ts}`;

  //  CronJob の concurrencyPolicy は Forbid だが、これは CronJob から
  //  起こされた Job だけに効く。手動で create した Job はこの制約に
  //  縛られないが、security ネームスペースの他の走行中の Job が居ないか
  //  だけは軽く見ておく。実行中なら作らない。
  const activeOut = await kubectl(cfg.kernelUrl, CLUSTER, [
    "get",
    "jobs",
    "-n",
    NAMESPACE,
    "-o",
    "jsonpath={range .items[?(@.status.active>0)]}{.metadata.name}{\" \"}{end}",
  ], 15);
  if (activeOut.ok && activeOut.stdout.trim()) {
    return {
      ok: false,
      cluster: CLUSTER,
      error: `すでに走っている検査があります: ${activeOut.stdout.trim()}`,
    };
  }

  //  Job を作る。--from=cronjob/<name> で、CronJob の jobTemplate をそのまま使う。
  const createOut = await kubectl(cfg.kernelUrl, CLUSTER, [
    "create",
    "job",
    jobName,
    `--from=cronjob/${CRONJOB_NAME}`,
    "-n",
    NAMESPACE,
  ], 30);

  if (!createOut.ok) {
    return {
      ok: false,
      cluster: CLUSTER,
      error: `Job を作れませんでした: ${createOut.stderr || createOut.stdout || "unknown"}`,
    };
  }

  return {
    ok: true,
    cluster: CLUSTER,
    jobName,
    message: `${jobName} を作成しました。数分で検査が走り、完了すると履歴に出ます。`,
  };
});
