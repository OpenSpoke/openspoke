<template>
  <div>
    <div class="page-head">
      <div>
        <h1>{{ pageTitle }}</h1>
        <div class="sub">{{ pageSub }}</div>
      </div>
      <button class="quiet" :disabled="loading" @click="load">
        {{ loading ? "取得中" : "再読み込み" }}
      </button>
    </div>

    <div v-if="error" class="note ng">{{ error }}</div>

    <div v-if="me" class="note" style="margin-bottom: 12px">
      <template v-if="me.isAdmin">
        <strong>管理者モード</strong>
        <span class="muted small" style="margin-left: 8px">
          ({{ me.user }}) 自分の分 + 他の利用者の知識ベースも見えます。
        </span>
      </template>
      <template v-else>
        利用者 <strong>{{ me.user }}</strong>
        <span class="muted small" style="margin-left: 8px">
          自分の知識ベースだけ表示します。
        </span>
      </template>
    </div>

    <div class="metrics">
      <div class="metric">
        <div class="label">知識</div>
        <div class="value">{{ counts.Topic || 0 }}</div>
      </div>
      <div class="metric">
        <div class="label">事物</div>
        <div class="value">{{ counts.Entity || 0 }}</div>
      </div>
      <div class="metric">
        <div class="label">分類</div>
        <div class="value">{{ counts.Tag || 0 }}</div>
      </div>
      <div class="metric">
        <div class="label">全体概要</div>
        <div class="value">{{ counts.Brief || 0 }}</div>
      </div>
    </div>

    <section class="section">
      <h2>
        全体図
        <span class="muted small" style="font-weight: 400">
          点は知識と分類、線は「この知識にこの分類が付いている」
        </span>
      </h2>

      <div v-if="gError" class="note ng">{{ gError }}</div>
      <div v-else-if="gLoading" class="card muted">全体図のもとを取り出しています。</div>

      <KnowledgeGraph
        v-if="gLinks.length"
        :topics="gTopics"
        :tags="gTags"
        :links="gLinks"
        @pick="onPick"
      />

      <div v-if="picked" class="card" style="margin-top: 12px">
        <div class="row" style="margin-bottom: 10px; align-items: center">
          <span class="tag plain">
            {{ picked.kind === "tag" ? "分類" : "知識" }}
          </span>
          <strong>{{ picked.label }}</strong>
          <span class="spacer" />
          <button class="quiet small" @click="clearPick">閉じる</button>
        </div>

        <div v-if="pickedBusy" class="muted small">取り出しています。</div>

        <div
          v-else-if="picked.kind === 'tag' && pickedTopics.length === 0"
          class="muted small"
        >
          この分類が付いた知識はありません。
        </div>

        <div v-else-if="picked.kind === 'tag'" class="muted small" style="margin-bottom: 8px">
          この分類が付いた知識 {{ pickedTopics.length }} 件
        </div>

        <details v-for="t in pickedTopics" :key="`p-${t.id}`" class="fold">
          <summary>
            <NuxtLink :to="`/knowledgebase/${t.id}`" class="topic-link" @click.stop>
              {{ t.title || t.id }}
            </NuxtLink>
            <span class="spacer" />
            <span v-if="t.author" class="muted small" style="margin-right: 12px">
              {{ t.author }}
            </span>
            <span class="muted small">{{ t.updatedAt ? fmtJst(parseUtc(t.updatedAt)) : "" }}</span>
          </summary>

          <div class="body">
            <div class="mono small muted" style="margin-bottom: 8px">{{ t.id }}</div>

            <p v-if="t.summary" style="margin: 0 0 12px">{{ t.summary }}</p>

            <div v-if="t.tags.length" class="row" style="margin-bottom: 12px; gap: 4px">
              <span v-for="g in t.tags" :key="g" class="tag plain">{{ g }}</span>
            </div>

            <button v-if="!bodies[t.id]" class="sm quiet" @click="loadBody(t.id)">
              本文を読む
            </button>
            <template v-else>
              <SysmlVizView
                v-if="t.representation === 'sysml'"
                :content="bodies[t.id]"
                :height="420"
                style="margin-bottom: 12px"
              />
              <pre class="log" style="max-height: 520px">{{ bodies[t.id] }}</pre>
            </template>
          </div>
        </details>
      </div>
    </section>

    <section class="section">
      <h2>知識をさがす</h2>

      <div class="card">
        <div class="row">
          <div class="field" style="flex: 3; min-width: 240px">
            <label>言葉で絞り込み (名前・要約・本文)</label>
            <input
              v-model="query"
              placeholder="例: fleet, 認証, スポーン"
              @keyup.enter="search"
            />
          </div>
          <div v-if="me && me.isAdmin" class="field" style="flex: 2; min-width: 200px">
            <label>利用者で絞り込み (管理者のみ)</label>
            <input
              v-model="authorFilter"
              placeholder="例: example-user@example.com (空=全員)"
              @keyup.enter="reloadAll"
            />
          </div>
          <div class="field" style="width: 120px">
            <label>件数</label>
            <input v-model.number="limit" type="number" min="10" max="300" />
          </div>
          <button class="primary" style="margin-top: 18px" :disabled="searching" @click="reloadAll">
            {{ searching ? "検索中" : "さがす" }}
          </button>
        </div>
      </div>
    </section>

    <section class="section">
      <h2>
        結果
        <span v-if="topics.length" class="muted small" style="font-weight: 400">
          {{ topics.length }} 件
        </span>
      </h2>

      <div v-if="topics.length === 0 && !searching" class="card muted">
        {{ query ? "見つかりませんでした。" : "言葉を入れて「さがす」を押してください。" }}
      </div>

      <details v-for="t in topics" :key="t.id" class="fold">
        <summary>
          <NuxtLink :to="`/knowledgebase/${t.id}`" class="topic-link" @click.stop>
              {{ t.title || t.id }}
            </NuxtLink>
          <span class="spacer" />
          <span v-if="t.author" class="muted small" style="margin-right: 12px">
            {{ t.author }}
          </span>
          <span class="muted small">{{ t.updatedAt ? fmtJst(parseUtc(t.updatedAt)) : "" }}</span>
        </summary>

        <div class="body">
          <div class="mono small muted" style="margin-bottom: 8px">{{ t.id }}</div>

          <p v-if="t.summary" style="margin: 0 0 12px">{{ t.summary }}</p>

          <div v-if="t.tags.length" class="row" style="margin-bottom: 12px; gap: 4px">
            <span v-for="g in t.tags" :key="g" class="tag plain">{{ g }}</span>
          </div>

          <button
            v-if="!bodies[t.id]"
            class="sm quiet"
            @click="loadBody(t.id)"
          >
            本文を読む
          </button>
          <template v-else>
            <SysmlVizView
              v-if="t.representation === 'sysml'"
              :content="bodies[t.id]"
              :height="420"
              style="margin-bottom: 12px"
            />
            <pre class="log" style="max-height: 520px">{{ bodies[t.id] }}</pre>
          </template>
        </div>
      </details>
    </section>
  </div>
</template>

<script setup lang="ts">
import { callKernel, describe } from "~/utils/kernel";
import { fmtJst, parseUtc } from "~/utils/format";
//  図示するか否かは、 カーネルが保存した topic.representation で決める (2026-11-05)。
//  looksLikeSysml は本文からのヒューリスティックだったが、 書き込み時点で
//  分類済みなので画面側は representation に従う。
//  全体図の部品が渡してくる、押された点の形。
//  部品側は script setup なので export できない。同じものを置いてある。
interface PickedNode {
  kind: "topic" | "tag";
  key: string;
  label: string;
}

interface Topic {
  id: string;
  title: string;
  summary: string;
  updatedAt: string;
  tags: string[];
  author: string;
  representation: string;
}

interface WhoAmI {
  user: string;
  email: string;
  roles: string[];
  isAdmin: boolean;
  allowedClusters?: string[] | null;
  allowedModules?: string[] | null;
  aclKnown?: boolean;
}

const counts = ref<Record<string, number>>({});
const topics = ref<Topic[]>([]);
const bodies = ref<Record<string, string>>({});
const error = ref("");
const loading = ref(false);
const searching = ref(false);

const query = ref("");
const limit = ref(50);

//  画面の系統 (2026-11-05)。 URL の ?rep=markdown / ?rep=sysml で分ける。
//  サイドメニューの 「知識ベース (Markdown)」 と 「モデル (SysML v2)」 の
//  それぞれが別のクエリでここを呼ぶ。 どちらでもなければ "markdown" とみなす。
const routeNow = useRoute();
const rep = computed<"markdown" | "sysml">(() => {
  const q = routeNow.query.rep;
  return q === "sysml" ? "sysml" : "markdown";
});
const pageTitle = computed(() =>
  rep.value === "sysml" ? "モデル (SysML v2)" : "知識ベース (Markdown)",
);
const pageSub = computed(() =>
  rep.value === "sysml"
    ? "構造的な設計 (SysML v2 で書かれたモデル)。 図として読む。"
    : "自然言語の知見 (Markdown)。 時系列や経緯、 判断、 手順など。",
);

//  利用者情報。 Keycloak の preferred_username が「利用者」。
//  管理者は全員分、ふつうはその人の分だけ見えるようにする。
//  管理者だけ「他の人の分を見る」欄を出す。
const me = ref<WhoAmI | null>(null);
const authorFilter = ref("");  //  管理者用: 空ならぜんぶ

//  「いまこの画面が author フィルターに使う値」。
//  管理者ではない人は常に自分の preferred_username で固定。
//  管理者で欄が空なら null (ぜんぶ)、何か入れたらその値。
function effectiveAuthor(): string | null {
  if (!me.value) return null;
  if (!me.value.isAdmin) {
    return me.value.user || null;
  }
  const v = (authorFilter.value || "").trim();
  return v || null;
}

//  全体図のもと。知識と分類の点、HAS_TAG の線。
const gTopics = shallowRef<{ id: string; title: string }[]>([]);
const gTags = shallowRef<string[]>([]);
const gLinks = shallowRef<[string, string][]>([]);
const gLoading = ref(false);
const gError = ref("");

//  全体図で押された点
const picked = ref<PickedNode | null>(null);
const pickedTopics = ref<Topic[]>([]);
const pickedBusy = ref(false);

function str(v: unknown): string {
  return v === undefined || v === null ? "" : String(v);
}

/*  kernel の知識ベースの出入り口を叩く。
 *
 *  2026-11-04 に知識ベースの保管先を Memgraph から OpenSearch に移したので、
 *  この画面は Cypher を書かない。 保管先は kernel 側の HandoffStore が決める。
 *  
 */
async function kb(
  path: string,
  body: Record<string, unknown> = {},
): Promise<{ ok: boolean; data: any; error: string }> {
  const reply = await callKernel<any>(path, {
    method: "POST",
    body,
    timeout: 60,
  });
  if (!reply.ok) {
    return { ok: false, data: {}, error: describe(reply.detail) };
  }
  const d = reply.data || {};
  if (d.ok === false) {
    return { ok: false, data: {}, error: str(d.error) };
  }
  return { ok: true, data: d, error: "" };
}

/*  事物 (Entity) の数だけは別の仕組みのものなので、引き続き Memgraph から取る。 */
async function graph<T = any>(
  cypher: string,
  params: Record<string, unknown> = {},
): Promise<{ ok: boolean; rows: T[]; error: string }> {
  const reply = await callKernel<any>("/core/graph/run", {
    method: "POST",
    body: { cypher, params },
    timeout: 60,
  });
  if (!reply.ok) {
    return { ok: false, rows: [], error: describe(reply.detail) };
  }
  const d = reply.data || {};
  const rows = d.rows || d.records || d.result || d.data || [];
  return { ok: true, rows: Array.isArray(rows) ? rows : [], error: "" };
}

function toTopic(r: any): Topic {
  return {
    id: str(r.id),
    title: str(r.title),
    summary: str(r.summary),
    updatedAt: str(r.updated_at),
    tags: Array.isArray(r.tags) ? r.tags.map(String) : [],
    author: str(r.author),
    representation: str(r.representation),
  };
}

async function load(): Promise<void> {
  loading.value = true;
  const [brief, entity] = await Promise.all([
    kb("/core/handoff/brief/get"),
    graph<any>("MATCH (n:Entity) RETURN count(n) AS count"),
    loadGraph(),
  ]);
  loading.value = false;

  if (gError.value) {
    error.value = `知識ベースに繋がりません: ${gError.value}`;
    return;
  }
  error.value = "";

  counts.value = {
    Topic: gTopics.value.length,
    Tag: gTags.value.length,
    Brief: brief.ok && brief.data.found ? 1 : 0,
    Entity: entity.ok
      ? Number(entity.rows[0]?.count ?? entity.rows[0]?.[0]) || 0
      : 0,
  };
}

/*  全体図のもとを取り出す。
 *
 *  知識ベースとして扱うのは 知識 (Topic) と 分類 (Tag)。
 *  事物 (Entity) と契約書 (Contract) は別のシステムのもので、
 *  この画面の対象外。
 *  今ある繋がりは HAS_TAG だけなので、線はこれ 1 種類になる。
 */
async function loadGraph(): Promise<void> {
  gLoading.value = true;
  const author = effectiveAuthor();
  const got = await kb("/core/handoff/topics/graph", {
    representation: rep.value,
    ...(author ? { author } : {}),
  });
  gLoading.value = false;

  if (!got.ok) {
    gError.value = `全体図を作れません: ${got.error}`;
    return;
  }
  gError.value = "";

  const d = got.data || {};
  gTopics.value = (d.topics || [])
    .map((r: any) => ({ id: str(r.id), title: str(r.title) }))
    .filter((r: { id: string }) => r.id);
  gTags.value = (d.tags || []).map((r: any) => str(r)).filter(Boolean);
  gLinks.value = (d.links || [])
    .map((r: any) => [str(r.src), str(r.dst)] as [string, string])
    .filter((p: [string, string]) => p[0] && p[1]);
}

function clearPick(): void {
  picked.value = null;
  pickedTopics.value = [];
}

/*  全体図の点を押したとき。
 *  分類ならその分類が付いた知識を並べ、知識ならその 1 件を出す。
 */
async function onPick(v: PickedNode | null): Promise<void> {
  if (!v) {
    clearPick();
    return;
  }
  picked.value = v;
  pickedTopics.value = [];
  pickedBusy.value = true;

  const author = effectiveAuthor();
  const got =
    v.kind === "tag"
      ? await kb("/core/handoff/topics/search_text", {
          tag: v.key,
          limit: 500,
          representation: rep.value,
          ...(author ? { author } : {}),
        })
      : await kb("/core/handoff/topic/get", { id: v.key });

  pickedBusy.value = false;
  if (!got.ok) return;

  if (v.kind === "tag") {
    pickedTopics.value = (got.data.topics || []).map(toTopic);
  } else {
    pickedTopics.value = got.data.found ? [toTopic(got.data)] : [];
  }
}

async function search(): Promise<void> {
  searching.value = true;
  const author = effectiveAuthor();
  const got = await kb("/core/handoff/topics/search_text", {
    q: query.value.trim(),
    limit: limit.value,
    representation: rep.value,
    ...(author ? { author } : {}),
  });
  searching.value = false;

  if (!got.ok) {
    error.value = `さがせません: ${got.error}`;
    return;
  }
  error.value = "";

  topics.value = (got.data.topics || []).map(toTopic);
}

async function loadBody(id: string): Promise<void> {
  //  本文だけ取る。 SysML v2 の図示はブラウザ側 (SysmlVizView) が
  //  言語サーバを Web Worker で起こして自分で解析する。 カーネルの
  //  /core/sysml/parse には依存しない (2026-11-05 作り直し)。
  const got = await kb("/core/handoff/topic/get", { id });
  const text = got.ok ? str(got.data.content) : "";
  bodies.value = { ...bodies.value, [id]: text || "(本文がありません)" };
}

//  管理者が author 欄を変えたときは、 全体図・検索結果の両方を作り直す。
async function reloadAll(): Promise<void> {
  await Promise.all([load(), search()]);
}

async function loadWhoAmI(): Promise<void> {
  try {
    const r = await $fetch<WhoAmI>("/api/whoami");
    me.value = r || null;
  } catch (e) {
    me.value = null;
    //  利用者が取れない時は author フィルターなし (ぜんぶ見る) にする。
    //  サーバー側で ACL が別途ガードする。
  }
}

onMounted(async () => {
  await loadWhoAmI();
  await load();
  await search();
});

//  サイドメニューで「知識ベース (Markdown)」と「モデル (SysML v2)」を
//  切り替えたとき、 同じ /knowledgebase に戻ってくるので、 rep の変化で
//  一覧と全体図を読み直す。
watch(rep, async () => {
  await Promise.all([load(), search()]);
});
</script>

<style scoped>
/*  summary 内のタイトル用リンク。 クリックすると /knowledgebase/<id> に遷移。
 *  開閉の三角と区別するため bold。 下線はホバー時だけ。 */
.topic-link {
  font-weight: 700;
  color: inherit;
  text-decoration: none;
}
.topic-link:hover {
  text-decoration: underline;
}
</style>
