//  脆弱性修正を 1 回押しで発火する API。
//
//  使い方: POST /api/vuln_apply_fix
//    body: { cluster, module, image, vulnerabilityId, initiatedBy?, fixAction }
//    fixAction: "upstream_tag_swap" (今の時点で実装済み)
//               "inhouse_rebuild" (未実装 Phase 3 残作業)
//               "helm_chart_bump" (未実装)
//
//  動き (upstream_tag_swap):
//    1. image のタグから 「同じメジャー・マイナーで最新のパッチ版」 を
//       Docker Hub API 経由で特定する。
//    2. このクラスターで同じ image (タグまで同じ) を使っている全モジュール
//       (Fleet GitRepo) の paths を grep-tree で走査し、 manifests を見つける。
//       1 つでも見つからないモジュールがあれば何も書き換えない。
//    3. それらの image: 行を kernel の github/regex-replace で書き換え、
//       1 コミットを push する。
//    4. kernel の /core/security/remediations に対応記録を作り、
//       state=fixing、 fix_commit_sha、 before_image、 after_image を入れる。
//    5. 結果 (remediation_id、 commit sha、 変更ファイル数) を返す。
//
//  上の段階でどこかが失敗した場合は、 remediation は作らずに失敗を返す。
//  push 後に rollback したくなったら /api/vuln_rollback_fix を呼ぶ。
//
//  管理者限定。

import { readBody, getRequestHeaders, createError } from "h3";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

const DOCKER_HUB_BASE = "https://hub.docker.com/v2/repositories";
const DEFAULT_BRANCH = "main";

interface ApplyFixBody {
  cluster?: string;
  module?: string;
  image?: string;
  vulnerabilityId?: string;
  initiatedBy?: string;
  fixAction?: string;
  //  手動で tag を指定して auto-detect を上書きしたい時のための抜け道。
  //  通常は不要。
  targetTagOverride?: string;
  notes?: string;
}

interface SemverParts {
  prefix: string;
  major: number;
  minor: number;
  patch: number;
  suffix: string;
  raw: string;
}

function parseSemver(tag: string): SemverParts | null {
  //  "v2.13.3" / "2.9.10" / "3.11.5-slim" / "v1.12.4" を拾う。
  //  "latest" や "master" は null で返して、 呼び出し側で手当て。
  const m = tag.match(/^(v?)(\d+)\.(\d+)\.(\d+)(.*)$/);
  if (!m) return null;
  return {
    prefix: m[1],
    major: parseInt(m[2], 10),
    minor: parseInt(m[3], 10),
    patch: parseInt(m[4], 10),
    suffix: m[5] || "",
    raw: tag,
  };
}

//  "memgraph/memgraph:latest" を image と tag に分ける。
//  "memgraph/memgraph" → tag なし (= "latest")。
//  digest 参照 (@sha256:...) は tag なし扱い。
function splitImageTag(image: string): { imageRef: string; tag: string } {
  if (image.includes("@")) {
    const [ref] = image.split("@", 1);
    return { imageRef: ref, tag: "" };
  }
  //  "/" の後の最初の ":" で切る (レジストリのポート区切りの ":" に注意)。
  const slashIdx = image.lastIndexOf("/");
  const afterSlash = slashIdx >= 0 ? image.slice(slashIdx + 1) : image;
  const colonIdx = afterSlash.indexOf(":");
  if (colonIdx < 0) {
    return { imageRef: image, tag: "" };
  }
  const tag = afterSlash.slice(colonIdx + 1);
  const imageRef = image.slice(0, slashIdx + 1) + afterSlash.slice(0, colonIdx);
  return { imageRef, tag };
}

//  Docker Hub の repository 識別子に変換する。
//  "memgraph/memgraph" → "memgraph/memgraph"
//  "busybox" → "library/busybox"
//  "registry.example.com/..." → null (自社レジストリは Docker Hub に無い)
function toDockerHubPath(imageRef: string): string | null {
  if (imageRef.startsWith("registry.example.com/")) return null;
  if (imageRef.includes("/")) {
    //  外部レジストリ (quay.io や ghcr.io など) が含まれているなら Docker Hub 範囲外。
    const first = imageRef.split("/")[0];
    if (first.includes(".") || first.includes(":")) {
      return null;
    }
    return imageRef;
  }
  //  "busybox" のような単体名は library namespace。
  return `library/${imageRef}`;
}

//  Docker Hub から tag 一覧を取り、 「同じ prefix + major.minor + suffix で
//  最大の patch」 を探す。
async function findLatestPatchTag(
  imageRef: string,
  currentTag: string,
): Promise<{ ok: boolean; newTag?: string; error?: string }> {
  const parts = parseSemver(currentTag);
  if (!parts) {
    return {
      ok: false,
      error: `現在のタグ "${currentTag}" は "vX.Y.Z" や "X.Y.Z" の形ではないので、 自動で上げるパッチ版を決められません。`,
    };
  }

  const hubPath = toDockerHubPath(imageRef);
  if (!hubPath) {
    return {
      ok: false,
      error: `image "${imageRef}" は Docker Hub 範囲外なので自動で最新パッチを取れません。`,
    };
  }

  //  接頭辞で絞って、 不要な tag を減らす。 例: "v2.13." / "2.9."。
  const prefix = `${parts.prefix}${parts.major}.${parts.minor}.`;
  const url =
    `${DOCKER_HUB_BASE}/${hubPath}/tags` +
    `/?page_size=100&name=${encodeURIComponent(prefix)}`;

  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), 30_000);
  let data: any;
  try {
    const res = await fetch(url, { signal: ctrl.signal });
    if (!res.ok) {
      return {
        ok: false,
        error: `Docker Hub HTTP ${res.status} for ${hubPath}`,
      };
    }
    data = await res.json();
  } catch (err: unknown) {
    return {
      ok: false,
      error:
        "Docker Hub への問い合わせに失敗: " +
        (err instanceof Error ? err.message : String(err)),
    };
  } finally {
    clearTimeout(timer);
  }

  const results: any[] = data?.results || [];
  let best: SemverParts = parts;
  for (const r of results) {
    const name = String(r?.name || "");
    const p = parseSemver(name);
    if (!p) continue;
    if (p.prefix !== parts.prefix) continue;
    if (p.major !== parts.major) continue;
    if (p.minor !== parts.minor) continue;
    if (p.suffix !== parts.suffix) continue;
    if (p.patch > best.patch) best = p;
  }

  if (best.patch === parts.patch && best.raw === parts.raw) {
    return {
      ok: false,
      error:
        `現在のタグ "${currentTag}" は同じメジャー・マイナーで既に最新パッチです。 上げ先がありません。`,
    };
  }

  const newTag =
    `${best.prefix}${best.major}.${best.minor}.${best.patch}${best.suffix}`;
  return { ok: true, newTag };
}

interface GrepHit {
  path: string;
  //  何行目に image: が出たか (情報目的)
  line: number;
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

//  指定モジュールの paths を走査し、 image が出てくる manifests を見つける。
async function findManifestsReferencingImage(
  kernelUrl: string,
  repo: string,
  branch: string,
  paths: string[],
  image: string,
): Promise<GrepHit[]> {
  //  "owner/repo" → owner, repo
  const [owner, repoName] = repo.includes("/") ? repo.split("/", 2) : [repo, ""];
  if (!owner || !repoName) return [];

  const hits: GrepHit[] = [];
  //  grep-tree は 1 パスずつ走る。
  for (const p of paths) {
    const resp = await kernelPost(
      kernelUrl,
      "/core/github/grep-tree",
      {
        owner,
        repo: repoName,
        path: p,
        //  正規表現。 image: 行の右辺に image が出てくるものだけ拾う。
        pattern: `image\\s*:\\s*["']?${image.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}`,
        //  kernel grep-tree は JSON を返す (output パラメータは無い)。
        //  extensions は配列 ("..,..." の 1 文字列ではなく)。
        extensions: [".yaml", ".yml"],
        max_matches_per_file: 50,
        branch,
      },
      60,
    );
    if (!resp.ok) continue;
    //  kernel grep-tree のレスポンス:
    //    { ok, files_scanned, results: [{ path, count, matches, lines: [[行番号, 行]] }], error }
    const results: any[] = Array.isArray(resp.data?.results)
      ? resp.data.results
      : [];
    const seen = new Set<string>();
    for (const r of results) {
      const path = String(r?.path || "");
      if (!path || seen.has(path)) continue;
      const lines = Array.isArray(r?.lines) ? r.lines : [];
      const first = lines[0];
      const lineNo = Array.isArray(first) ? Number(first[0] || 0) : 0;
      seen.add(path);
      hits.push({ path, line: lineNo });
    }
  }
  return hits;
}

//  image 行を 1 コミットで書き換える。 image の tag だけを old → new。
async function rewriteImageLine(
  kernelUrl: string,
  repo: string,
  branch: string,
  manifestPath: string,
  imageRef: string,
  oldTag: string,
  newTag: string,
  commitMessage: string,
  userId: string,
): Promise<{ ok: boolean; sha?: string; htmlUrl?: string; error?: string }> {
  const [owner, repoName] = repo.includes("/") ? repo.split("/", 2) : [repo, ""];
  if (!owner || !repoName) {
    return { ok: false, error: `invalid repo: ${repo}` };
  }

  //  正規表現で image: の行を限定して置換。 空白とクォートの揺れに耐える。
  const escImage = imageRef.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const escOldTag = oldTag.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const pattern =
    `^(\\s*-?\\s*image\\s*:\\s*["']?)(${escImage}):(${escOldTag})(["']?\\s*)$`;
  //  kernel regex-replace は Python の rx.subn() なので後方参照は \g<N>。
  //  JS 流の $1 を送ると、 その文字列がそのまま manifests に書かれて壊れる
  //  (2026-11-21 qdrant.yaml を壊した、 commit b2945da)。
  //  \1 ではなく \g<1> にするのは、 直後にタグの数字が続いても
  //  \12 のように誤読されないため。
  const replacement = `\\g<1>\\g<2>:${newTag}\\g<4>`;

  //  先に書き込まずに置換結果だけを見る。 書き換え後の行が
  //  「image: <imageRef>:<newTag>」 になっていなければ commit しない
  //  (置換記法の誤りで manifests を壊した 2026-11-21 の再発防止)。
  const expected = `${imageRef}:${newTag}`;
  const dry = await kernelPost(
    kernelUrl,
    "/core/github/regex-replace",
    {
      owner,
      repo: repoName,
      path: manifestPath,
      pattern,
      replacement,
      max_count: 100,
      dry_run: true,
      branch,
      user_id: userId,
    },
    60,
  );
  const dd = dry.data || {};
  if (!dry.ok || !dd.ok) {
    return {
      ok: false,
      error: `書き換え前の確認に失敗しました: ${String(dd.error || dd.detail || dry.status)}`,
    };
  }
  if (Number(dd.replacements || 0) === 0) {
    return {
      ok: false,
      error: `manifestPath=${manifestPath} で image 行の書き換え対象が見つかりませんでした。`,
    };
  }
  const samples: any[] = Array.isArray(dd.sample) ? dd.sample : [];
  const bad = samples.find((s) => {
    const a = String(s?.after || "");
    return !/^\s*-?\s*image\s*:/.test(a) || !a.includes(expected);
  });
  if (samples.length === 0 || bad) {
    return {
      ok: false,
      error:
        `書き換え後の行が想定と違うので commit しませんでした: ` +
        String(bad?.after || "(確認できず)").trim().slice(0, 160),
    };
  }

  const resp = await kernelPost(
    kernelUrl,
    "/core/github/regex-replace",
    {
      owner,
      repo: repoName,
      path: manifestPath,
      pattern,
      replacement,
      message: commitMessage,
      max_count: 100,
      dry_run: false,
      branch,
      user_id: userId,
    },
    120,
  );

  if (!resp.ok) {
    return {
      ok: false,
      error: `kernel regex-replace HTTP ${resp.status}: ${JSON.stringify(resp.data).slice(0, 200)}`,
    };
  }
  const d = resp.data || {};
  if (!d.ok) {
    return {
      ok: false,
      error: String(d.error || d.detail || "regex-replace failed"),
    };
  }
  const replacements = Number(d.replacements || 0);
  if (replacements === 0) {
    return {
      ok: false,
      error: `manifestPath=${manifestPath} で image 行の書き換え対象が見つかりませんでした。`,
    };
  }
  return {
    ok: true,
    sha: String(d.commit_sha || ""),
    htmlUrl: String(d.html_url || ""),
  };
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

  const body = await readBody<ApplyFixBody>(event);
  const cluster = String(body?.cluster || "").trim();
  const moduleName = String(body?.module || "").trim();
  const image = String(body?.image || "").trim();
  const vulnerabilityId = String(body?.vulnerabilityId || "").trim();
  const fixAction = String(body?.fixAction || "").trim();
  const initiatedBy = String(body?.initiatedBy || username || "").trim();
  const notes = String(body?.notes || "").trim();
  const targetTagOverride = String(body?.targetTagOverride || "").trim();

  void moduleName;
  if (!cluster || !image || !vulnerabilityId || !fixAction) {
    throw createError({
      statusCode: 400,
      statusMessage:
        "cluster / image / vulnerabilityId / fixAction は必須です。",
    });
  }

  if (fixAction === "inhouse_rebuild") {
    return {
      ok: false,
      error:
        "自社ビルド (inhouse_rebuild) 経路は Phase 3 の残作業です。 Dockerfile の FROM を上げて再ビルドするまで、 もうしばらくお待ちください。",
    };
  }
  if (fixAction === "helm_chart_bump") {
    return {
      ok: false,
      error:
        "Helm chart 更新 (helm_chart_bump) 経路は未実装です。 upstream_tag_swap を先に完成させてから実装します。",
    };
  }
  if (fixAction !== "upstream_tag_swap") {
    throw createError({
      statusCode: 400,
      statusMessage: `fixAction は upstream_tag_swap を指定してください (入力: ${fixAction})`,
    });
  }

  //  1) image からリポジトリ識別子と current tag を取り出す。
  const { imageRef, tag: oldTag } = splitImageTag(image);
  if (!oldTag) {
    return {
      ok: false,
      error:
        `image "${image}" に明示的な tag が無い (digest 参照か、 latest 相当) ため、 自動で上げる tag が決められません。`,
    };
  }

  //  2) 新しい tag を決める。
  let newTag: string;
  if (targetTagOverride) {
    newTag = targetTagOverride;
  } else {
    const found = await findLatestPatchTag(imageRef, oldTag);
    if (!found.ok || !found.newTag) {
      return {
        ok: false,
        imageRef,
        currentTag: oldTag,
        error: found.error || "新しい tag を決められませんでした。",
      };
    }
    newTag = found.newTag;
  }
  if (newTag === oldTag) {
    return {
      ok: false,
      error: `現在のタグ ${oldTag} と同じ tag を返しました。 上げる先がありません。`,
    };
  }

  //  3) このクラスターで、 この image (タグまで同じ) を使っているモジュールを
  //     全部集める。 1 つのイメージが複数のモジュールに入っていることがある
  //     (例: grafana/grafana:11.5.5 は example-cluster-101 で example-common /
  //     example-utm10 / example-utm11 / example-sse00012 の 4 つ)。 1 回押せば全部を直す。
  //     body.module は画面で押した行の代表名で、 対象の絞り込みには使わない。
  const kernel = cfg.kernelUrl;
  const modulesRes = await $fetch<any>(
    `/api/vuln_cluster_modules?cluster=${encodeURIComponent(cluster)}`,
    { headers: headers as any },
  );
  if (!modulesRes?.ok) {
    return {
      ok: false,
      error: `モジュール情報を取れませんでした: ${modulesRes?.error || "unknown"}`,
    };
  }
  const wanted = `${imageRef}:${oldTag}`;
  const targetMap = new Map<string, any>();
  for (const m of modulesRes.modules || []) {
    const imgs: string[] = Array.isArray(m?.images) ? m.images : [];
    if (!imgs.includes(wanted)) continue;
    //  同じ GitRepo に Bundle が複数あると同じ名前で並ぶ。 名前でまとめる。
    if (!targetMap.has(m.name)) targetMap.set(m.name, m);
  }
  const targets: any[] = Array.from(targetMap.values());
  if (targets.length === 0) {
    return {
      ok: false,
      error:
        `cluster ${cluster} のモジュールで image "${wanted}" を使っているものが見つかりませんでした。`,
    };
  }

  //  GitHub に無いマニフェスト (install.sh が Gitea に置く写しなど) は書き換えない。
  const manual = targets.filter((m) => !m.repo).map((m) => m.name);
  if (manual.length > 0) {
    return {
      ok: false,
      error:
        `次のモジュールのマニフェストは GitHub に無いので、画面からは書き換えません: ${manual.join("、 ")}。` +
        `install.sh で入れたモジュールは、clone したリポジトリーで image を書き換えてから bash install.sh configure を実行してください。`,
    };
  }

  //  4) 先に全モジュールで書き換える manifests を探す。 1 つでも見つからない
  //     モジュールがあれば、 何も書き換えずに止める (一部だけ新しい版になり、
  //     残りが古いまま、 という中途半端な状態を作らない)。
  const plan: { mod: any; hits: GrepHit[] }[] = [];
  const missing: string[] = [];
  for (const mod of targets) {
    const hits = await findManifestsReferencingImage(
      kernel,
      mod.repo,
      mod.branch || DEFAULT_BRANCH,
      mod.paths || [],
      wanted,
    );
    if (hits.length === 0) {
      missing.push(`${mod.name} (${mod.repo})`);
    } else {
      plan.push({ mod, hits });
    }
  }
  if (missing.length > 0) {
    return {
      ok: false,
      error:
        `次のモジュールで image "${wanted}" を指す manifests が見つからないため、 ` +
        `どれも書き換えていません: ${missing.join("、 ")}`,
    };
  }

  //  5) 書き換えて commit する。 1 ファイル 1 コミット。
  const results: {
    module: string;
    repo: string;
    commits: { path: string; sha: string; htmlUrl: string }[];
    failures: { path: string; error: string }[];
  }[] = [];
  for (const { mod, hits } of plan) {
    const commitMsg =
      `vuln: ${mod.name} の ${imageRef} を ${oldTag} → ${newTag} ` +
      `(${vulnerabilityId} 対応、 画面からの発火)`;
    const commits: { path: string; sha: string; htmlUrl: string }[] = [];
    const failures: { path: string; error: string }[] = [];
    for (const h of hits) {
      const r = await rewriteImageLine(
        kernel,
        mod.repo,
        mod.branch || DEFAULT_BRANCH,
        h.path,
        imageRef,
        oldTag,
        newTag,
        commitMsg,
        initiatedBy,
      );
      if (r.ok && r.sha) {
        commits.push({ path: h.path, sha: r.sha, htmlUrl: r.htmlUrl || "" });
      } else {
        failures.push({ path: h.path, error: r.error || "unknown" });
      }
    }
    results.push({ module: mod.name, repo: mod.repo, commits, failures });
  }

  const allFailures = results.flatMap((r) =>
    r.failures.map((f) => ({ module: r.module, ...f })),
  );
  const done = results.filter((r) => r.commits.length > 0);
  if (done.length === 0) {
    return {
      ok: false,
      error:
        "どのファイルも書き換えられませんでした: " +
        allFailures
          .map((f) => `${f.module} ${f.path}: ${f.error.slice(0, 120)}`)
          .join(" / "),
      failures: allFailures,
    };
  }

  //  6) 対応記録をモジュールごとに作る (設計 d6: cluster × module × CVE)。
  const after_image = `${imageRef}:${newTag}`;
  const remediations: {
    module: string;
    remediationId: string;
    commit: { path: string; sha: string; htmlUrl: string };
  }[] = [];
  const recordErrors: string[] = [];
  for (const r of done) {
    const combinedNotes =
      (notes ? notes + "\n\n" : "") +
      `old=${oldTag} new=${newTag}\n` +
      `commits:\n` +
      r.commits.map((c) => `  - ${c.path} @ ${c.sha.slice(0, 12)}`).join("\n") +
      (r.failures.length
        ? `\nfailures:\n` +
          r.failures
            .map((f) => `  - ${f.path}: ${f.error.slice(0, 160)}`)
            .join("\n")
        : "");
    const createRes = await kernelPost(
      kernel,
      "/core/security/remediations",
      {
        cluster,
        module: r.module,
        image_repo: imageRef,
        vulnerability_id: vulnerabilityId,
        initiated_by: initiatedBy || null,
        fix_action: fixAction,
        before_image: image,
        notes: combinedNotes,
      },
      30,
    );
    const remediationId = String(createRes.data?.remediation_id || "");
    if (!createRes.ok || !remediationId) {
      recordErrors.push(
        `${r.module}: ` + String(createRes.data?.detail || createRes.error || "unknown"),
      );
      continue;
    }
    try {
      await fetch(
        `${kernel.replace(/\/$/, "")}/core/security/remediations/${remediationId}`,
        {
          method: "PATCH",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            fix_commit_sha: r.commits[0].sha,
            fix_commit_url: r.commits[0].htmlUrl,
            after_image,
          }),
        },
      );
    } catch {
      //  パッチの失敗は致命ではない (commit は push 済)。
    }
    remediations.push({ module: r.module, remediationId, commit: r.commits[0] });
  }

  const fileCount = done.reduce((n, r) => n + r.commits.length, 0);
  let message =
    `${done.map((r) => r.module).join("、 ")} の ${imageRef} を ` +
    `${oldTag} → ${newTag} に書き換える commit を push しました ` +
    `(${done.length} モジュール、 ${fileCount} ファイル)。`;
  if (allFailures.length > 0) {
    message +=
      ` 書き換えられなかったファイルがあります: ` +
      allFailures.map((f) => `${f.module} ${f.path}`).join("、 ") +
      "。";
  }
  if (recordErrors.length > 0) {
    message += ` 対応記録を作れなかったモジュール: ${recordErrors.join("、 ")}。`;
  }
  message += " Fleet が反映するのを待ってから再検査してください。";

  return {
    ok: true,
    remediations,
    remediationId: remediations[0]?.remediationId || "",
    commit: done[0].commits[0],
    results,
    failures: allFailures,
    imageRef,
    oldTag,
    newTag,
    message,
  };
});
