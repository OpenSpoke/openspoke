//  修正を発火したあと、 うまく行かなかった時のロールバック。
//
//  使い方: POST /api/vuln_rollback_fix
//    body: { remediationId }
//
//  動き:
//    1. remediation 記録を取り、 state=fixed なら拒否する
//       (利用者の決定: fixed と記録した後はロールバック不可)。
//    2. before_image と after_image から tag を抜き、
//       画面を書き換えた時と同じ経路 (grep-tree + regex-replace) で、
//       new tag → old tag に戻す 1 コミットを push する。
//    3. remediation に rollback_commit_sha と rolled_back_at を入れる。
//       state は fixing のまま (fixed には行かせない。 UI は rolled_back_at の
//       有無で表示を分ける)。
//
//  管理者限定。

import { readBody, getRequestHeaders, createError } from "h3";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

const DEFAULT_BRANCH = "main";

interface RollbackBody {
  remediationId?: string;
}

async function kernelGet(
  kernelUrl: string,
  path: string,
  timeout = 20,
): Promise<{ ok: boolean; status: number; data: any; error?: string }> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), (timeout + 5) * 1000);
  try {
    const res = await fetch(`${kernelUrl.replace(/\/$/, "")}${path}`, {
      signal: ctrl.signal,
    });
    const text = await res.text();
    let data: any;
    try {
      data = JSON.parse(text);
    } catch {
      data = { raw: text };
    }
    return { ok: res.ok, status: res.status, data };
  } catch (err: unknown) {
    return {
      ok: false,
      status: 0,
      data: null,
      error: err instanceof Error ? err.message : String(err),
    };
  } finally {
    clearTimeout(timer);
  }
}

async function kernelPost(
  kernelUrl: string,
  path: string,
  body: any,
  timeout = 60,
): Promise<{ ok: boolean; status: number; data: any; error?: string }> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), (timeout + 10) * 1000);
  try {
    const res = await fetch(`${kernelUrl.replace(/\/$/, "")}${path}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
      signal: ctrl.signal,
    });
    const text = await res.text();
    let data: any;
    try {
      data = JSON.parse(text);
    } catch {
      data = { raw: text };
    }
    return { ok: res.ok, status: res.status, data };
  } catch (err: unknown) {
    return {
      ok: false,
      status: 0,
      data: null,
      error: err instanceof Error ? err.message : String(err),
    };
  } finally {
    clearTimeout(timer);
  }
}

async function kernelPatch(
  kernelUrl: string,
  path: string,
  body: any,
  timeout = 20,
): Promise<{ ok: boolean; status: number; data: any; error?: string }> {
  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), (timeout + 5) * 1000);
  try {
    const res = await fetch(`${kernelUrl.replace(/\/$/, "")}${path}`, {
      method: "PATCH",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(body),
      signal: ctrl.signal,
    });
    const text = await res.text();
    let data: any;
    try {
      data = JSON.parse(text);
    } catch {
      data = { raw: text };
    }
    return { ok: res.ok, status: res.status, data };
  } catch (err: unknown) {
    return {
      ok: false,
      status: 0,
      data: null,
      error: err instanceof Error ? err.message : String(err),
    };
  } finally {
    clearTimeout(timer);
  }
}

function splitImageTag(image: string): { imageRef: string; tag: string } {
  if (image.includes("@")) {
    const [ref] = image.split("@", 1);
    return { imageRef: ref, tag: "" };
  }
  const slashIdx = image.lastIndexOf("/");
  const afterSlash = slashIdx >= 0 ? image.slice(slashIdx + 1) : image;
  const colonIdx = afterSlash.indexOf(":");
  if (colonIdx < 0) return { imageRef: image, tag: "" };
  const tag = afterSlash.slice(colonIdx + 1);
  const imageRef = image.slice(0, slashIdx + 1) + afterSlash.slice(0, colonIdx);
  return { imageRef, tag };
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

  const username =
    pickHeader(
      "x-forwarded-preferred-username",
      "x-auth-request-preferred-username",
      "x-forwarded-email",
      "x-auth-request-email",
    ) || "";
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

  const body = await readBody<RollbackBody>(event);
  const remediationId = String(body?.remediationId || "").trim();
  if (!remediationId) {
    throw createError({
      statusCode: 400,
      statusMessage: "remediationId は必須です。",
    });
  }

  const kernel = cfg.kernelUrl;

  //  1) remediation を取る。
  const getRes = await kernelGet(
    kernel,
    `/core/security/remediations/${encodeURIComponent(remediationId)}`,
    20,
  );
  if (!getRes.ok) {
    return {
      ok: false,
      error: `対応記録を取れませんでした: HTTP ${getRes.status}`,
    };
  }
  const rem = getRes.data || {};
  if (rem.state === "fixed") {
    return {
      ok: false,
      error:
        "この対応はすでに 「対応済み (fixed)」 と記録されているため、 ロールバックボタンからの操作はできません。 直接 manifests を書き戻してください。",
    };
  }
  if (rem.rolled_back_at) {
    return {
      ok: false,
      error: "この対応はすでにロールバック済みです。",
    };
  }
  if (!rem.before_image || !rem.after_image) {
    return {
      ok: false,
      error:
        "対応記録に before_image / after_image が入っていないので、 ロールバック内容を復元できません。",
    };
  }

  //  2) tag の old ↔ new を入れ替えて、 vuln_apply_fix と同じ経路で戻す。
  const { imageRef, tag: oldTag } = splitImageTag(String(rem.before_image));
  const { tag: newTag } = splitImageTag(String(rem.after_image));
  if (!imageRef || !oldTag || !newTag) {
    return {
      ok: false,
      error:
        "image 参照を解析できませんでした: " +
        `before=${rem.before_image} after=${rem.after_image}`,
    };
  }

  //  3) 同じ 1 回の修正で作られた記録 (同じクラスター・イメージ・CVE・
  //     版の組み合わせで、 まだ戻していないもの) を全部集める。
  //     vuln_apply_fix は 1 回押すと、 そのイメージを使う全モジュールを
  //     書き換え、 モジュールごとに記録を作る。 戻すときも全部まとめて戻す。
  const listRes = await kernelGet(
    kernel,
    `/core/security/remediations?cluster=${encodeURIComponent(String(rem.cluster))}&limit=500`,
    20,
  );
  const listed: any[] = Array.isArray(listRes.data?.items)
    ? listRes.data.items
    : [];
  const siblings: any[] = listed.filter(
    (r) =>
      r?.remediation_id !== remediationId &&
      r?.image_repo === rem.image_repo &&
      r?.vulnerability_id === rem.vulnerability_id &&
      r?.before_image === rem.before_image &&
      r?.after_image === rem.after_image &&
      r?.state !== "fixed" &&
      !r?.rolled_back_at,
  );
  const records: any[] = [rem, ...siblings];

  const modRes = await $fetch<any>(
    `/api/vuln_cluster_modules?cluster=${encodeURIComponent(rem.cluster)}`,
    { headers: headers as any },
  );
  if (!modRes?.ok) {
    return {
      ok: false,
      error: `モジュール情報を取れませんでした: ${modRes?.error || "unknown"}`,
    };
  }

  const escImage = imageRef.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const escNewTag = newTag.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const pattern =
    `^(\\s*-?\\s*image\\s*:\\s*["']?)(${escImage}):(${escNewTag})(["']?\\s*)$`;
  //  kernel regex-replace は Python の rx.subn() なので後方参照は \g<N>。
  //  $1 を送るとそのまま manifests に書かれて壊れる (vuln_apply_fix と同じ)。
  const replacement = `\\g<1>\\g<2>:${oldTag}\\g<4>`;
  const expected = `${imageRef}:${oldTag}`;
  const current = `${imageRef}:${newTag}`;

  const outcomes: {
    module: string;
    remediationId: string;
    commits: { path: string; sha: string }[];
    failures: { path: string; error: string }[];
  }[] = [];

  for (const r of records) {
    const rid = String(r.remediation_id || remediationId);
    const moduleInfo = (modRes.modules || []).find((m: any) => m.name === r.module);
    if (!moduleInfo) {
      outcomes.push({
        module: String(r.module),
        remediationId: rid,
        commits: [],
        failures: [{ path: "-", error: `モジュール ${r.module} が ${rem.cluster} に見つかりません` }],
      });
      continue;
    }
    const branch = moduleInfo.branch || DEFAULT_BRANCH;
    const [owner, repoName] = String(moduleInfo.repo).includes("/")
      ? String(moduleInfo.repo).split("/", 2)
      : [String(moduleInfo.repo), ""];

    //  grep-tree で、 いまの版 (newTag) を指しているファイルを探す。
    //  kernel grep-tree の応答は JSON:
    //    { ok, files_scanned, results: [{ path, count, matches, lines }], error }
    const paths: string[] = [];
    for (const p of moduleInfo.paths || []) {
      const resp = await kernelPost(
        kernel,
        "/core/github/grep-tree",
        {
          owner,
          repo: repoName,
          path: p,
          pattern: `image\\s*:\\s*["']?${current.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}`,
          extensions: [".yaml", ".yml"],
          max_matches_per_file: 50,
          branch,
        },
        60,
      );
      if (!resp.ok) continue;
      const results: any[] = Array.isArray(resp.data?.results) ? resp.data.results : [];
      for (const x of results) {
        const path = String(x?.path || "");
        if (path && !paths.includes(path)) paths.push(path);
      }
    }

    const commits: { path: string; sha: string }[] = [];
    const failures: { path: string; error: string }[] = [];
    if (paths.length === 0) {
      failures.push({
        path: "-",
        error: `${current} を指す manifests が見つかりません (既に戻されている可能性)`,
      });
    }
    const commitMsg =
      `vuln: rollback ${r.module} の ${imageRef} を ${newTag} → ${oldTag} ` +
      `(remediation ${rid.slice(0, 8)}、 画面からのロールバック)`;
    for (const path of paths) {
      //  先に dry run で書き換え後の行を確かめる。
      const dry = await kernelPost(
        kernel,
        "/core/github/regex-replace",
        {
          owner,
          repo: repoName,
          path,
          pattern,
          replacement,
          max_count: 100,
          dry_run: true,
          branch,
          user_id: username,
        },
        60,
      );
      const dd = dry.data || {};
      const samples: any[] = Array.isArray(dd.sample) ? dd.sample : [];
      const bad = samples.find((s) => {
        const a = String(s?.after || "");
        return !/^\s*-?\s*image\s*:/.test(a) || !a.includes(expected);
      });
      if (!dry.ok || !dd.ok || Number(dd.replacements || 0) === 0 || samples.length === 0 || bad) {
        failures.push({
          path,
          error:
            "書き換え前の確認で止めました: " +
            String(dd.error || bad?.after || `replacements=${dd.replacements ?? "?"}`)
              .trim()
              .slice(0, 160),
        });
        continue;
      }
      const resp = await kernelPost(
        kernel,
        "/core/github/regex-replace",
        {
          owner,
          repo: repoName,
          path,
          pattern,
          replacement,
          message: commitMsg,
          max_count: 100,
          dry_run: false,
          branch,
          user_id: username,
        },
        120,
      );
      if (!resp.ok || !resp.data?.ok || Number(resp.data?.replacements || 0) === 0) {
        failures.push({
          path,
          error: String(resp.data?.error || resp.data?.detail || "書き換え対象が 0 件でした"),
        });
        continue;
      }
      commits.push({ path, sha: String(resp.data?.commit_sha || "") });
    }

    //  記録を更新する (state は fixing のまま)。 書き戻せたものだけ。
    if (commits.length > 0) {
      const now = new Date().toISOString();
      await kernelPatch(
        kernel,
        `/core/security/remediations/${encodeURIComponent(rid)}`,
        {
          rollback_commit_sha: commits[0].sha,
          rolled_back_at: now,
          notes:
            (r.notes || "") +
            "\n\nROLLBACK at " +
            now +
            "\n" +
            commits.map((c) => `  - ${c.path} @ ${c.sha.slice(0, 12)}`).join("\n") +
            (failures.length
              ? "\nrollback failures:\n" +
                failures.map((f) => `  - ${f.path}: ${f.error.slice(0, 160)}`).join("\n")
              : ""),
        },
        20,
      );
    }
    outcomes.push({ module: String(r.module), remediationId: rid, commits, failures });
  }

  const done = outcomes.filter((o) => o.commits.length > 0);
  const allFailures = outcomes.flatMap((o) =>
    o.failures.map((f) => ({ module: o.module, ...f })),
  );
  if (done.length === 0) {
    return {
      ok: false,
      error:
        "どのファイルも書き戻せませんでした: " +
        allFailures.map((f) => `${f.module} ${f.path}: ${f.error}`).join(" / "),
      failures: allFailures,
    };
  }

  let message =
    `${done.map((o) => o.module).join("、 ")} の ${imageRef} を ` +
    `${newTag} → ${oldTag} に書き戻しました ` +
    `(${done.length} モジュール、 ${done.reduce((n, o) => n + o.commits.length, 0)} ファイル)。`;
  if (allFailures.length > 0) {
    message +=
      " 書き戻せなかったもの: " +
      allFailures.map((f) => `${f.module} ${f.path}`).join("、 ") +
      "。";
  }
  message += " Fleet が反映するのを待ってから再検査してください。";

  return {
    ok: true,
    remediationId,
    outcomes,
    failures: allFailures,
    message,
  };
});
