//  指定クラスターに乗っている Fleet モジュール (= GitRepo) を列挙し、
//  各モジュールが抱えているイメージ一覧と、 「image → module」 の逆引き
//  マップを返す。 UI が 「このイメージはどのモジュールに属するか」 を
//  決めるのに使う。
//
//  仕組み:
//    1. Fleet の管理側のクラスターから GitRepo 一覧を取り、
//       spec.targets / targetRestrictions の clusterSelector.matchLabels
//       cluster-name がこのクラスターと一致するものを抽出。
//       fleet-local の targets の無い GitRepo は、ハブのクラスター自身を指す。
//    2. 同じ空間の Bundle を取り、 bundle.spec.resources[*].content を
//       正規表現で grep して image 参照を抽出。
//    3. bundle の metadata.labels['fleet.cattle.io/repo-name'] で
//       Bundle をモジュール (GitRepo 名) に束ねる。
//
//  使い方: GET /api/vuln_cluster_modules?cluster=example-cluster-101
//    {
//      ok, cluster,
//      modules: [
//        { name, bundle, repo, branch, paths, images, isInhouse, fixAction },
//        ...
//      ],
//      imageToModule: { "memgraph/memgraph:latest": "llm-spoke", ... }
//    }
//
//  管理者限定。

import { getRequestHeaders, getQuery, createError } from "h3";
import { gunzipSync } from "node:zlib";

const ADMIN_ROLE = "openspoke_admin";
const ADMIN_EMAILS = new Set<string>();

//  ハブのクラスターと、Fleet の管理側 (Bundle / GitRepo がある場所)。
const HUB_CLUSTER = process.env.NUXT_PUBLIC_HUB_CLUSTER || "hub";
const FLEET_CLUSTER_NAME = process.env.NUXT_PUBLIC_FLEET_CLUSTER || HUB_CLUSTER;
const FLEET_NS = process.env.NUXT_PUBLIC_FLEET_NAMESPACE || "fleet-local";

//  このプレフィックスで始まるイメージは自前でビルドしたものと見なす。
const INHOUSE_REGISTRY_PREFIX = process.env.NUXT_PUBLIC_IMAGE_REGISTRY || "registry.example.com/";

//  画面から直せるのは GitHub 上のマニフェストだけ。
//  install.sh が Gitea に置く写しは configure のたびに作り直されるので、ここでは直さない。
function isGitHub(url: string): boolean {
  return /^https:\/\/github\.com\//.test(url);
}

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
      return { ok: false, stdout: "", stderr: `kernel HTTP ${res.status}` };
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

//  GitHub / GitLab の URL からリポジトリ識別子 (owner/repo) を取る。
//    "https://github.com/your-org-name/rag.git" → "your-org-name/rag"
//    "https://gitlab.example.com/your-org-name/ciba.git" → "your-org-name/ciba"
function parseRepoName(url: string): string {
  const m = url.match(/([^/]+\/[^/]+?)(?:\.git)?$/);
  return m ? m[1] : url;
}

//  バンドル中の YAML / JSON テキストから image 参照を抽出する。
//  `image: "foo/bar:1.2.3"` や `image: foo/bar@sha256:...` 系の行を拾う。
//  テンプレート変数 (${VAR} / {{ .Values... }}) は飛ばす。
function extractImages(content: string): string[] {
  const images = new Set<string>();
  //  YAML の image: 行。 Helm の list 要素でも dict 要素でも拾えるよう、
  //  先頭の '-' を 1 つだけ許す。
  const re = /^\s*-?\s*image\s*:\s*["']?([^\s"'#]+)["']?/gm;
  for (const m of content.matchAll(re)) {
    const img = m[1].trim();
    if (!img) continue;
    if (img.startsWith("$")) continue;
    if (img.includes("{{") || img.includes("}}")) continue;
    images.add(img);
  }
  return Array.from(images).sort();
}

//  Bundle の resources[].content は、 大きいものは Fleet が
//  encoding: "base64+gz" (gzip して base64) で入れている。 展開せずに
//  探すと image 行が 1 つも見つからず、 そのモジュールのイメージが
//  全部 「管轄外」 になる (2026-11-21、 example-cluster-101 の example-utm10 /
//  example-utm11 / example-sse00012 / example-common で起きていた)。
function resourceText(res: any): string {
  const raw = String(res?.content || "");
  if (!raw) return "";
  const enc = String(res?.encoding || "");
  try {
    if (enc === "base64+gz") {
      return gunzipSync(Buffer.from(raw, "base64")).toString("utf8");
    }
    if (enc === "base64") {
      return Buffer.from(raw, "base64").toString("utf8");
    }
  } catch {
    return "";
  }
  return raw;
}

interface ModuleInfo {
  name: string;
  bundle: string;
  repo: string;
  branch: string;
  paths: string[];
  images: string[];
  isInhouse: boolean;
  fixAction: string;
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

  const cluster = String((getQuery(event) as any).cluster || "").trim();
  if (!cluster) {
    throw createError({ statusCode: 400, statusMessage: "cluster は必須です。" });
  }
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_\-]*$/.test(cluster)) {
    throw createError({ statusCode: 400, statusMessage: "cluster の形が不正です。" });
  }

  const kernel = cfg.kernelUrl;

  //  1) GitRepo 一覧 (軽い)。 このクラスターを targets か targetRestrictions で
  //     指している GitRepo を抽出。
  const grOut = await kubectl(
    kernel,
    FLEET_CLUSTER_NAME,
    ["-n", FLEET_NS, "get", "gitrepo", "-o", "json"],
    60,
  );
  if (!grOut.ok) {
    return {
      ok: false,
      cluster,
      error: `GitRepo 取得失敗: ${grOut.stderr}`,
    };
  }

  const gitRepoMap = new Map<string, { repo: string; branch: string; paths: string[] }>();
  const grItems: any[] = parseJson(grOut.stdout).items || [];
  for (const gr of grItems) {
    const targets: any[] = ([] as any[]).concat(
      gr.spec?.targets || [],
      gr.spec?.targetRestrictions || [],
    );
    const matchesCluster =
      (targets.length === 0 && FLEET_NS === "fleet-local" && cluster === HUB_CLUSTER) ||
      targets.some((t: any) => {
        const sel = t?.clusterSelector?.matchLabels || {};
        return sel["cluster-name"] === cluster;
      });
    if (!matchesCluster) continue;
    const name = String(gr.metadata?.name || "");
    if (!name) continue;
    const url = String(gr.spec?.repo || "");
    gitRepoMap.set(name, {
      repo: isGitHub(url) ? parseRepoName(url) : "",
      branch: String(gr.spec?.branch || "main"),
      paths: Array.isArray(gr.spec?.paths) ? gr.spec.paths.map(String) : [],
    });
  }

  if (gitRepoMap.size === 0) {
    //  このクラスターに紐づく Fleet GitRepo が無い。 Rancher 直デプロイのみの
    //  クラスターや、 新規に立てたばかりでまだ GitRepo が無いクラスター。
    return {
      ok: true,
      cluster,
      modules: [],
      imageToModule: {},
      note: "このクラスターを対象にする Fleet GitRepo が見つかりませんでした。",
    };
  }

  //  2) Bundle 一覧 (重い)。 spec.resources[*].content に manifests の本文が
  //     入っているので、 そこから image 行を grep する。
  const bOut = await kubectl(
    kernel,
    FLEET_CLUSTER_NAME,
    ["-n", FLEET_NS, "get", "bundle", "-o", "json"],
    180,
  );
  if (!bOut.ok) {
    return {
      ok: false,
      cluster,
      error: `Bundle 取得失敗: ${bOut.stderr}`,
    };
  }

  const modules: ModuleInfo[] = [];
  const imageToModule: Record<string, string> = {};
  const bItems: any[] = parseJson(bOut.stdout).items || [];

  for (const b of bItems) {
    const repoName = String(
      b.metadata?.labels?.["fleet.cattle.io/repo-name"] || "",
    );
    if (!repoName) continue;
    const repoInfo = gitRepoMap.get(repoName);
    if (!repoInfo) continue;

    const images = new Set<string>();
    for (const res of b.spec?.resources || []) {
      const content = resourceText(res);
      if (!content) continue;
      for (const im of extractImages(content)) images.add(im);
    }
    const imgList = Array.from(images).sort();

    //  isInhouse は 「全イメージが自社レジストリ」 のときだけ true。
    //  自社ビルドと上流が混ざっているモジュール (= Helm chart が絵画してくる
    //  場合など) は、 まず false にして upstream_tag_swap を既定とする。
    //  個別 CVE の修正が動く時には、 その image が自社かどうかで分岐する。
    const isInhouse =
      imgList.length > 0 &&
      imgList.every((i) => i.startsWith(INHOUSE_REGISTRY_PREFIX));

    modules.push({
      name: repoName,
      bundle: String(b.metadata?.name || ""),
      repo: repoInfo.repo,
      branch: repoInfo.branch,
      paths: repoInfo.paths,
      images: imgList,
      isInhouse,
      fixAction: !repoInfo.repo ? "manual" : isInhouse ? "inhouse_rebuild" : "upstream_tag_swap",
    });

    for (const img of imgList) {
      //  同じ image が複数 bundle に入っていることは少ないが、 その場合は
      //  最初に見つけた bundle (= GitRepo) を結びつけておく。
      if (!imageToModule[img]) imageToModule[img] = repoName;
    }
  }

  modules.sort((a, b) => a.name.localeCompare(b.name));

  return {
    ok: true,
    cluster,
    modules,
    imageToModule,
  };
});
