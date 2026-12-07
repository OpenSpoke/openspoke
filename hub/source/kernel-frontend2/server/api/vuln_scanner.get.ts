//  脆弱性検査のスケジュールと実行状況を返す。
//
//  画面の冒頭に「いつ動くか / 前回いつ動いたか / 今走っているか / 次は
//  いつか」を出すための裏側。ハブのクラスターの security ネームスペースに
//  ある CronJob vuln-scanner と、そこから作られる Job (手動発火の
//  vuln-scan-* も含む) を見る。
//
//  使い方: GET /api/vuln_scanner?cluster=rag
//    {
//      ok, cluster,
//      cronjob: { name, namespace, schedule, scheduleHuman, suspend,
//                 concurrencyPolicy, lastScheduleTime, lastSuccessfulTime,
//                 nextScheduleTime, activeDeadlineSeconds },
//      running: boolean,
//      jobs: [ { name, startTime, completionTime, status,
//                elapsedSeconds, succeeded, failed, active } ... ]
//    }

import { getRequestHeaders, getQuery, createError } from "h3";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

const CRONJOB_NAME = "vuln-scanner";
const NAMESPACE = "security";

interface Exec {
  ok: boolean;
  stdout: string;
  stderr: string;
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

//  cron 式の 1 つのフィールドを数字の集合に展開する。
//  "*"、"N"、"N,M"、"N-M"、"N-M/S"、"*/S" に対応。
function parseField(spec: string, min: number, max: number): number[] {
  if (!spec || spec === "*") {
    const out: number[] = [];
    for (let i = min; i <= max; i++) out.push(i);
    return out;
  }
  const out = new Set<number>();
  for (const part of spec.split(",")) {
    let step = 1;
    let range = part;
    const slash = part.indexOf("/");
    if (slash >= 0) {
      step = parseInt(part.slice(slash + 1), 10);
      range = part.slice(0, slash);
    }
    if (range === "*") range = `${min}-${max}`;
    let from: number;
    let to: number;
    if (range.includes("-")) {
      const [f, t] = range.split("-");
      from = parseInt(f, 10);
      to = parseInt(t, 10);
    } else {
      from = parseInt(range, 10);
      to = from;
    }
    if (!Number.isFinite(from) || !Number.isFinite(to) || !Number.isFinite(step)) {
      continue;
    }
    for (let i = from; i <= to; i += step) out.add(i);
  }
  return [...out].sort((a, b) => a - b);
}

//  cron 式から、from より後ろで最初に合致する時刻 (UTC) を求める。
//  CronJob の仕様: dom (日) と dow (曜日) のどちらかが * なら、* ではない
//  方だけを見る。両方特定されていたら、どちらかに合致した日に動く。
//  offsetMinutes は cron 式を書いた時間帯の UTC からのずれ (日本時間なら 540)。
//  その時間帯の時刻として計算し、 最後に UTC に戻して返す。
function cronNext(spec: string, from: Date, offsetMinutes = 0): Date | null {
  const local = cronNextUtcFields(
    spec,
    new Date(from.getTime() + offsetMinutes * 60_000),
  );
  return local ? new Date(local.getTime() - offsetMinutes * 60_000) : null;
}

function cronNextUtcFields(spec: string, from: Date): Date | null {
  const parts = spec.trim().split(/\s+/);
  if (parts.length !== 5) return null;
  const [minSpec, hourSpec, domSpec, monSpec, dowSpec] = parts;

  const mins = parseField(minSpec, 0, 59);
  const hours = parseField(hourSpec, 0, 23);
  const mons = parseField(monSpec, 1, 12);
  const domIsStar = domSpec === "*";
  const dowIsStar = dowSpec === "*";
  const doms = domIsStar ? [] : parseField(domSpec, 1, 31);
  const dows = dowIsStar ? [] : parseField(dowSpec, 0, 6);

  if (mins.length === 0 || hours.length === 0 || mons.length === 0) {
    return null;
  }

  //  探す起点は from の 1 分後の秒 0。
  const start = new Date(from.getTime() + 60_000);
  start.setUTCSeconds(0, 0);

  //  日単位で進めつつ、その日の時刻を順に当てる。1 年分でも
  //  365 日 × 高々 24×60 回で十分収まる。
  let d = new Date(start);
  for (let i = 0; i < 366 * 2; i++) {
    const year = d.getUTCFullYear();
    const month = d.getUTCMonth();
    const day = d.getUTCDate();
    const mon = month + 1;

    if (!mons.includes(mon)) {
      //  次の月の 1 日へ飛ばす。
      d = new Date(Date.UTC(year, month + 1, 1, 0, 0, 0));
      continue;
    }

    const dow = d.getUTCDay();
    let dayMatch: boolean;
    if (domIsStar && dowIsStar) dayMatch = true;
    else if (domIsStar) dayMatch = dows.includes(dow);
    else if (dowIsStar) dayMatch = doms.includes(day);
    else dayMatch = doms.includes(day) || dows.includes(dow);

    if (!dayMatch) {
      d = new Date(Date.UTC(year, month, day + 1, 0, 0, 0));
      continue;
    }

    for (const h of hours) {
      for (const m of mins) {
        const candidate = new Date(Date.UTC(year, month, day, h, m, 0));
        if (candidate.getTime() >= start.getTime()) {
          return candidate;
        }
      }
    }

    //  この日は時刻を使い切ったので翌日へ。
    d = new Date(Date.UTC(year, month, day + 1, 0, 0, 0));
  }
  return null;
}

//  cron 式を人の言葉に直す。よく使う形 (時刻が単一、曜日のどれか、
//  または毎日) に対応する。それ以外は生の cron 式をそのまま返す。
function cronHuman(spec: string, timeZone = ""): string {
  const parts = spec.trim().split(/\s+/);
  if (parts.length !== 5) return spec;
  const [m, h, dom, mon, dow] = parts;
  const mNum = parseInt(m, 10);
  const hNum = parseInt(h, 10);
  if (!Number.isFinite(mNum) || !Number.isFinite(hNum)) return spec;

  const pad = (n: number): string => String(n).padStart(2, "0");

  //  cron 式が日本時間で書かれている (timeZone: Asia/Tokyo) 場合は、
  //  そのまま日本時間として読む。
  if (timeZone === "Asia/Tokyo") {
    const hm = `${pad(hNum)}:${pad(mNum)}`;
    const DOW = ["日", "月", "火", "水", "木", "金", "土"];
    if (dom === "*" && mon === "*" && dow === "*") {
      return `毎日 ${hm} (日本時間)`;
    }
    if (dom === "*" && mon === "*" && /^\d$/.test(dow)) {
      return `毎週 ${DOW[parseInt(dow, 10)]}曜 ${hm} (日本時間)`;
    }
    return `${spec} (日本時間)`;
  }
  const utcHm = `${pad(hNum)}:${pad(mNum)}`;

  //  JST = UTC + 9 時間。日付の繰り上がりも考える。
  const jstMinutes = hNum * 60 + mNum + 9 * 60;
  const jstHour = Math.floor((jstMinutes % (24 * 60)) / 60);
  const jstMin = jstMinutes % 60;
  const jstHm = `${pad(jstHour)}:${pad(jstMin)}`;
  const dayShift = jstMinutes >= 24 * 60 ? 1 : 0;

  const DOW_JP = ["日", "月", "火", "水", "木", "金", "土"];

  //  表示は日本時間にそろえる (cron 式が UTC で書かれていても換算して出す)。
  void utcHm;
  if (dom === "*" && mon === "*" && dow === "*") {
    return `毎日 ${jstHm} (日本時間)`;
  }
  if (dom === "*" && mon === "*" && /^\d$/.test(dow)) {
    const utcDow = parseInt(dow, 10);
    const jstDow = (utcDow + dayShift) % 7;
    return `毎週 ${DOW_JP[jstDow]}曜 ${jstHm} (日本時間)`;
  }
  return spec;
}

//  Job の状態を 1 語にまとめる。成功 / 失敗 / 実行中 / 不明。
function jobStatus(j: any): string {
  const s = j?.status || {};
  const active = Number(s.active || 0);
  const succ = Number(s.succeeded || 0);
  const fail = Number(s.failed || 0);
  const conds = Array.isArray(s.conditions) ? s.conditions : [];
  for (const c of conds) {
    if (c?.status === "True") {
      const t = String(c?.type || "");
      if (t === "Complete") return "成功";
      if (t === "Failed") return "失敗";
      if (t === "SuccessCriteriaMet") return "成功";
    }
  }
  if (active > 0) return "実行中";
  if (succ > 0) return "成功";
  if (fail > 0) return "失敗";
  //  Job が生まれて間もない場合は status が空のことがある。
  if (s.startTime) return "実行中";
  return "不明";
}

function iso(v: unknown): string | null {
  const s = String(v || "").trim();
  return s ? s : null;
}

function seconds(a: unknown, b: unknown): number | null {
  const ta = Date.parse(String(a || ""));
  const tb = Date.parse(String(b || ""));
  if (!Number.isFinite(ta) || !Number.isFinite(tb)) return null;
  return Math.max(0, Math.round((tb - ta) / 1000));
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

  //  CronJob と Job をまとめて取る。1 回ずつ kubectl を叩く。
  const cjOut = await kubectl(kernel, cluster, [
    "get",
    "cronjob",
    CRONJOB_NAME,
    "-n",
    NAMESPACE,
    "-o",
    "json",
  ]);
  const jobsOut = await kubectl(kernel, cluster, [
    "get",
    "jobs",
    "-n",
    NAMESPACE,
    "-o",
    "json",
  ]);

  if (!cjOut.ok) {
    return {
      ok: false,
      cluster,
      error: `CronJob を取れません: ${cjOut.stderr || "unknown"}`,
    };
  }

  const cj = parseJson(cjOut.stdout);
  const spec = cj?.spec || {};
  const status = cj?.status || {};
  const schedule = String(spec.schedule || "");
  const timeZone = String(spec.timeZone || "");
  //  cron 式を書いた時間帯のずれ。 日本時間なら +9 時間、 それ以外は UTC 扱い。
  const offsetMinutes = timeZone === "Asia/Tokyo" ? 540 : 0;
  const suspend = Boolean(spec.suspend);
  const lastScheduleTime = iso(status.lastScheduleTime);
  const lastSuccessfulTime = iso(status.lastSuccessfulTime);

  //  一時停止中は次の実行はないので null にする。
  const next =
    !suspend && schedule ? cronNext(schedule, new Date(), offsetMinutes) : null;

  //  Job 一覧。 security ネームスペースには、 ハブの検査 (CronJob vuln-scanner
  //  から作られたもの) と、 クラスター別の検査 (CronJob vuln-scanner-cluster
  //  から作られたもの) が混ざっている。 以前は全部をハブの Job として
  //  数えていたので、 クラスター別の検査が動いているだけでハブが 「実行中」
  //  と出ていた。 作られた元の CronJob (ownerReferences) で見分け、
  //  無ければ Job 名 (vuln-scan-<クラスター>-YYYYMMDD-HHMMSS) で見分ける。
  const CLUSTER_JOB_RE = /^vuln-scan-(?!manual-)(.+)-\d{8}-\d{6}$/;
  const jobsRaw = (parseJson(jobsOut.stdout).items || []) as any[];
  const allJobs = jobsRaw
    .map((j) => {
      const s = j?.status || {};
      const name = String(j?.metadata?.name || "");
      const owners: any[] = Array.isArray(j?.metadata?.ownerReferences)
        ? j.metadata.ownerReferences
        : [];
      const ownerCronJob = String(
        owners.find((o) => o?.kind === "CronJob")?.name || "",
      );
      const m = name.match(CLUSTER_JOB_RE);
      const isCluster =
        ownerCronJob === "vuln-scanner-cluster" || (!ownerCronJob && Boolean(m));
      const st = iso(s.startTime);
      const ct = iso(s.completionTime);
      const elapsed = ct && st ? seconds(st, ct) : st ? seconds(st, new Date().toISOString()) : null;
      return {
        name,
        kind: isCluster ? "cluster" : "hub",
        targetCluster: isCluster ? (m ? m[1] : "") : String(useRuntimeConfig().public.hubCluster),
        startTime: st,
        completionTime: ct,
        status: jobStatus(j),
        elapsedSeconds: elapsed,
        succeeded: Number(s.succeeded || 0),
        failed: Number(s.failed || 0),
        active: Number(s.active || 0),
      };
    })
    .filter((j) => j.name)
    .sort((a, b) => {
      const ta = Date.parse(a.startTime || "0") || 0;
      const tb = Date.parse(b.startTime || "0") || 0;
      return tb - ta;
    });

  //  ハブの Job は直近 10 件、 クラスター別は直近 30 件。
  const jobs = allJobs.filter((j) => j.kind === "hub").slice(0, 10);
  const clusterJobs = allJobs.filter((j) => j.kind === "cluster").slice(0, 30);
  const running = jobs.some((j) => j.status === "実行中");
  const clusterRunning = clusterJobs.some((j) => j.status === "実行中");

  //  モバイルアプリの検査は security-mobile ネームスペースの CronJob で動く。
  //  画面の 「モバイルアプリ」 タブに予定を出すために取る (変更はしない)。
  const mobileOut = await kubectl(kernel, cluster, [
    "get",
    "cronjob",
    "-n",
    "security-mobile",
    "-o",
    "json",
  ]);
  const mobile = (parseJson(mobileOut.stdout).items || [])
    .map((c: any) => {
      const cs = c?.spec || {};
      const cst = c?.status || {};
      const sch = String(cs.schedule || "");
      const tz = String(cs.timeZone || "");
      const off = tz === "Asia/Tokyo" ? 540 : 0;
      const susp = Boolean(cs.suspend);
      const nx = !susp && sch ? cronNext(sch, new Date(), off) : null;
      return {
        name: String(c?.metadata?.name || ""),
        schedule: sch,
        timeZone: tz,
        scheduleHuman: cronHuman(sch, tz),
        suspend: susp,
        lastScheduleTime: iso(cst.lastScheduleTime),
        lastSuccessfulTime: iso(cst.lastSuccessfulTime),
        nextScheduleTime: nx ? nx.toISOString() : null,
      };
    })
    .filter((c: any) => c.name)
    .sort((a: any, b: any) => a.name.localeCompare(b.name));

  return {
    ok: true,
    cluster,
    cronjob: {
      name: CRONJOB_NAME,
      namespace: NAMESPACE,
      schedule,
      timeZone,
      scheduleHuman: cronHuman(schedule, timeZone),
      suspend,
      concurrencyPolicy: String(spec.concurrencyPolicy || ""),
      lastScheduleTime,
      lastSuccessfulTime,
      nextScheduleTime: next ? next.toISOString() : null,
      activeDeadlineSeconds: Number(
        spec.jobTemplate?.spec?.activeDeadlineSeconds || 0,
      ) || null,
    },
    running,
    jobs,
    clusterRunning,
    clusterJobs,
    mobile,
  };
});
