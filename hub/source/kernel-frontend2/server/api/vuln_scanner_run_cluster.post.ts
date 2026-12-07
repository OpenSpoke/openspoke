//  指定したクラスターの脆弱性検査を 1 回走らせる。
//
//  仕組み:
//    1. security ネームスペースに動いている vuln-scan-* Job が無いことを
//       確かめる (concurrencyPolicy は suspend された CronJob には効かないので
//       ここで直接見張る)。
//    2. ConfigMap vuln-scan-cluster-env の SCAN_TARGET_CLUSTER を対象の
//       クラスター名に書き換える。
//    3. kubectl create job vuln-scan-<cluster>-<ts>
//          --from=cronjob/vuln-scanner-cluster -n security
//       で Job を起こす。
//    4. Pod 起動時に envFrom で SCAN_TARGET_CLUSTER を読み、
//       scan.py が kernel 越しに対象クラスターの Pod を列挙する。
//
//  管理者限定。
//
//  使い方: POST /api/vuln_scanner_run_cluster
//    body: { targetCluster: "rke2" }
//    返り: { ok, cluster: ハブのクラスター (発火クラスター), targetCluster, jobName, message }

import { readBody, getRequestHeaders, createError } from "h3";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

//  Job は常にハブの security ネームスペースに作る。
const HUB_CLUSTER = process.env.NUXT_PUBLIC_HUB_CLUSTER || "hub";
const NAMESPACE = "security";
const CRONJOB_NAME = "vuln-scanner-cluster";
const CONFIGMAP_NAME = "vuln-scan-cluster-env";

//  ハブ自身をこのエンドポイントで走らせるのは混乱の元。 ハブタブの
//  「今すぐ実行」 (/api/vuln_scanner_run) を使う方針。
const HUB_RESERVED_MESSAGE =
  `ハブ (${HUB_CLUSTER}) はこの口からは発火できません。 ハブタブの 「今すぐ実行」 を使ってください。`;

//  クラスター名の緩い検査。 kubeconfigs のキーと同じ正規表現。
const CLUSTER_NAME_RE = /^[a-z0-9][a-z0-9-]{0,62}$/;

interface Exec {
  ok: boolean;
  stdout: string;
  stderr: string;
  exitCode: number | null;
}

async function kubectl(
  kernelUrl: string,
  cluster: string,
  args: string[],
  timeout = 30,
): Promise<Exec> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), (timeout + 15) * 1000);
  try {
    const res = await fetch(
      `${kernelUrl.replace(/\/$/, "")}/core/kubectl/execute`,
      {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ cluster_name: cluster, args, timeout }),
        signal: ctrl.signal,
      },
    );
    if (!res.ok) {
      return {
        ok: false,
        stdout: "",
        stderr: `kernel HTTP ${res.status}`,
        exitCode: null,
      };
    }
    const out = (await res.json()) as any;
    const exitCode = typeof out?.exit_code === "number" ? out.exit_code : null;
    return {
      ok: exitCode === 0,
      stdout: String(out?.stdout || ""),
      stderr: String(out?.stderr || ""),
      exitCode,
    };
  } catch (err: unknown) {
    return {
      ok: false,
      stdout: "",
      stderr: err instanceof Error ? err.message : String(err),
      exitCode: null,
    };
  } finally {
    clearTimeout(timer);
  }
}

function pad2(n: number): string {
  return String(n).padStart(2, "0");
}

function timestamp(): string {
  const now = new Date();
  return (
    `${now.getUTCFullYear()}${pad2(now.getUTCMonth() + 1)}${pad2(now.getUTCDate())}` +
    `-${pad2(now.getUTCHours())}${pad2(now.getUTCMinutes())}${pad2(now.getUTCSeconds())}`
  );
}

//  Job 名は 63 文字に収める (Pod 名が Job 名 + サフィックスになるため)。
//  "vuln-scan-" (10) + ts (15) + "-" (1) = 26 で、 残り 37 文字をクラスター名に割く。
function jobNameFor(cluster: string): string {
  const ts = timestamp();
  const safe = cluster.replace(/[^a-z0-9-]/g, "-").slice(0, 37);
  return `vuln-scan-${safe}-${ts}`;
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

  const body = await readBody<{ targetCluster?: string }>(event);
  const target = String(body?.targetCluster || "").trim();
  if (!target) {
    throw createError({
      statusCode: 400,
      statusMessage: "targetCluster は必須です。",
    });
  }
  if (!CLUSTER_NAME_RE.test(target)) {
    throw createError({
      statusCode: 400,
      statusMessage: "targetCluster が不正な形です。",
    });
  }
  if (target === HUB_CLUSTER) {
    return { ok: false, error: HUB_RESERVED_MESSAGE };
  }

  const kernel = cfg.kernelUrl;

  //  同時走行を避ける。 security ネームスペースに active な vuln-scan-* Job が
  //  いないか確認。 ハブの週次検査が走っている最中に手動で別クラスターを
  //  重ねないため。
  const activeOut = await kubectl(
    kernel,
    HUB_CLUSTER,
    [
      "get",
      "jobs",
      "-n",
      NAMESPACE,
      "-o",
      "jsonpath={range .items[?(@.status.active>0)]}{.metadata.name}{\" \"}{end}",
    ],
    20,
  );
  if (activeOut.ok && activeOut.stdout.trim()) {
    return {
      ok: false,
      cluster: HUB_CLUSTER,
      targetCluster: target,
      error: `すでに走っている検査があります: ${activeOut.stdout.trim()}`,
    };
  }

  //  SCAN_TARGET_CLUSTER を書き換える。 strategic merge patch で data 全体を
  //  置き換えると他のキーが消えるので、 JSON patch で該当キーだけを上書きする。
  const patch = JSON.stringify([
    { op: "replace", path: "/data/SCAN_TARGET_CLUSTER", value: target },
  ]);
  const patchOut = await kubectl(
    kernel,
    HUB_CLUSTER,
    [
      "patch",
      "configmap",
      CONFIGMAP_NAME,
      "-n",
      NAMESPACE,
      "--type=json",
      "-p",
      patch,
    ],
    20,
  );
  if (!patchOut.ok) {
    return {
      ok: false,
      cluster: HUB_CLUSTER,
      targetCluster: target,
      error:
        "ConfigMap を書き換えられませんでした: " +
        (patchOut.stderr || patchOut.stdout || "unknown"),
    };
  }

  //  Job を起こす。 --from=cronjob/vuln-scanner-cluster で中断中の
  //  CronJob のテンプレートをそのまま使う。 envFrom は Pod 起動時に
  //  kubelet が API サーバーから ConfigMap を取るので、 先の patch が効く。
  const jobName = jobNameFor(target);
  const createOut = await kubectl(
    kernel,
    HUB_CLUSTER,
    [
      "create",
      "job",
      jobName,
      `--from=cronjob/${CRONJOB_NAME}`,
      "-n",
      NAMESPACE,
    ],
    30,
  );
  if (!createOut.ok) {
    return {
      ok: false,
      cluster: HUB_CLUSTER,
      targetCluster: target,
      error:
        "Job を作れませんでした: " +
        (createOut.stderr || createOut.stdout || "unknown"),
    };
  }

  return {
    ok: true,
    cluster: HUB_CLUSTER,
    targetCluster: target,
    jobName,
    message:
      `${jobName} を作成しました。 ${target} の Pod を kernel 越しに列挙します。` +
      " 数分から十数分で検査が走り、 完了すると履歴に出ます。",
  };
});
