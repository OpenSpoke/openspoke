<template>
  <div>
    <div class="page-head">
      <div>
        <h1>{{ topic?.title || id }}</h1>
        <div class="sub mono small">{{ id }}</div>
      </div>
      <NuxtLink :to="backTo" class="quiet">一覧へ戻る</NuxtLink>
    </div>

    <div v-if="loading" class="card muted">取り出しています。</div>
    <div v-else-if="error" class="note ng">{{ error }}</div>

    <template v-else-if="topic">
      <section class="section">
        <div class="row" style="gap: 12px; align-items: center; flex-wrap: wrap">
          <span v-if="topic.updatedAt" class="muted small">
            {{ fmtJst(parseUtc(topic.updatedAt)) }} 時点
          </span>
          <span
            v-for="g in topic.tags"
            :key="g"
            class="tag plain"
          >
            {{ g }}
          </span>
        </div>

        <p v-if="topic.summary" style="margin: 12px 0 0">{{ topic.summary }}</p>
      </section>

      <section v-if="isSysml" class="section">
        <h2>図</h2>
        <SysmlVizView :content="topic.content" :height="560" :initial-kind="initialKind" />
      </section>

      <section class="section">
        <h2>本文</h2>
        <pre class="log">{{ topic.content || "(本文がありません)" }}</pre>
      </section>
    </template>
  </div>
</template>

<script setup lang="ts">
import { callKernel, describe } from "~/utils/kernel";
import { fmtJst, parseUtc } from "~/utils/format";
//  図を出すかどうかは、 カーネルが保存した topic.representation で決める
//  (2026-11-05)。 自動判別は書き込み時に済んでいるので画面は信じて従う。
//  以前は本文のヒューリスティック looksLikeSysml で決めていた。

//  URL の末尾 (/knowledgebase/<id>) の id を受け取り、 その topic の
//  本文を、 SysML v2 ならその場で図にして縦に並べる。 SysML でなければ
//  図の節は出ない。 図示はブラウザ内で完結 (言語サーバを Web Worker で
//  起こし、 Cytoscape + ELK で描く)。

interface TopicFull {
  id: string;
  title: string;
  summary: string;
  content: string;
  updatedAt: string;
  tags: string[];
  representation: string;
  recordKind: string;
}

//  記録の種類ごとに最初に開く図 (カーネルの RECORD_KIND_DIAGRAM と同じ対応、2026-11-11)。
const KIND_DIAGRAM: Record<string, string> = {
  procedure: "activity",
  rootCause: "state",
  decision: "requirement",
  design: "ibd",
  implementation: "requirement",
  measurement: "bdd",
};

const route = useRoute();
const id = computed<string>(() => {
  const p = route.params.id;
  return Array.isArray(p) ? String(p[0] || "") : String(p || "");
});

const topic = ref<TopicFull | null>(null);
const loading = ref(true);
const error = ref("");
const isSysml = computed(() => topic.value?.representation === "sysml");
const initialKind = computed(() => KIND_DIAGRAM[topic.value?.recordKind || ""] || "bdd");

//  戻り先は topic の表現系統に合わせる。 SysML 一覧から来たのに Markdown 一覧に
//  戻ってしまうと利用者が迷子になるため (2026-11-07 UX 改善)。
const backTo = computed(() => ({
  path: "/knowledgebase",
  query: { rep: topic.value?.representation === "sysml" ? "sysml" : "markdown" },
}));

function str(v: unknown): string {
  return v === undefined || v === null ? "" : String(v);
}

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

async function load(): Promise<void> {
  loading.value = true;
  error.value = "";
  topic.value = null;

  if (!id.value) {
    loading.value = false;
    error.value = "id が URL にありません。";
    return;
  }

  const got = await kb("/core/handoff/topic/get", { id: id.value });
  if (!got.ok) {
    loading.value = false;
    error.value = `取り出せません: ${got.error}`;
    return;
  }
  if (!got.data.found) {
    loading.value = false;
    error.value = `この id の知識はありません: ${id.value}`;
    return;
  }

  topic.value = {
    id: str(got.data.id),
    title: str(got.data.title),
    summary: str(got.data.summary),
    content: str(got.data.content),
    updatedAt: str(got.data.updated_at),
    tags: Array.isArray(got.data.tags) ? got.data.tags.map(String) : [],
    representation: str(got.data.representation),
    recordKind: str(got.data.record_kind),
  };

  loading.value = false;
}

onMounted(load);
watch(id, load);
</script>
