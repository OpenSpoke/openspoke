<template>
  <div>
    <div class="page-head">
      <div>
        <h1>コスト</h1>
        <div class="sub">LLM API の使用量と料金 (Claude / Gemini / ChatGPT / Gemma)。日の区切りは日本時間</div>
      </div>
      <div class="row">
        <div class="segmented">
          <button
            v-for="p in PERIODS"
            :key="p.key"
            :class="{ on: period === p.key }"
            @click="period = p.key"
          >
            {{ p.label }}
          </button>
        </div>
        <button class="quiet" :disabled="loading" @click="load">
          {{ loading ? "取得中" : "再読み込み" }}
        </button>
      </div>
    </div>

    <div v-if="error" class="note ng">{{ error }}</div>

    <div class="metrics">
      <div class="metric">
        <div class="label">料金 ({{ periodLabel }})</div>
        <div class="value">{{ usd(total.cost) }}</div>
      </div>
      <div class="metric">
        <div class="label">呼び出し回数</div>
        <div class="value">{{ total.calls.toLocaleString() }}</div>
      </div>
      <div class="metric">
        <div class="label">入力トークン</div>
        <div class="value">{{ compact(total.input) }}</div>
      </div>
      <div class="metric">
        <div class="label">出力トークン</div>
        <div class="value">{{ compact(total.output) }}</div>
      </div>
      <div class="metric">
        <div class="label">キャッシュ書き</div>
        <div class="value">{{ compact(total.cacheWrite) }}</div>
      </div>
      <div class="metric">
        <div class="label">キャッシュ読み</div>
        <div class="value">{{ compact(total.cacheRead) }}</div>
      </div>
    </div>

    <section class="section">
      <h2>トークンごと</h2>
      <p class="section-note">
        どの Anthropic のトークン (認証情報の組織スコープ) で呼んだか。
        Anthropic の請求画面は、そのトークンが属する組織・ワークスペースの分だけを表示するので、
        比べるときはここを見る。 「記録なし」は 2026-12-05 より前の呼び出し (トークンを記録していなかった分)。
      </p>
      <BreakdownTable :rows="byScope" :label="scopeLabel" :loading="loading" />
    </section>

    <section class="section">
      <h2>プロジェクトごと</h2>
      <p class="section-note">
        呼び出したプログラムの所属プロジェクト (モジュール画面で設定)。
        「記録なし」は身分証を持たない呼び出し、 または 2026-12-05 より前の呼び出し。
      </p>
      <BreakdownTable :rows="byProject" :label="projectLabel" :loading="loading" />
    </section>

    <section class="section">
      <h2>モジュールごと</h2>
      <p class="section-note">呼び出したプログラム (運用台帳のモジュール)。</p>
      <BreakdownTable :rows="byModule" :label="moduleLabel" :loading="loading" />
    </section>

    <section class="section">
      <h2>ベンダーごと</h2>
      <p class="section-note">
        Anthropic / OpenAI / Google / Local (Ollama) / Jev の内訳。
        複数の LLM を使い分けている場合の配分を確認できます。
      </p>

      <div v-if="byVendor.length === 0 && !loading" class="card muted">
        この期間の記録がありません。
      </div>

      <div v-else class="card">
        <div v-for="row in byVendor" :key="row.vendor" style="margin-bottom: 10px">
          <div class="row" style="gap: 8px; margin-bottom: 3px">
            <span class="vendor-pill" :class="'vendor-' + row.vendor">
              {{ vendorLabel(row.vendor) }}
            </span>
            <span class="mono small" style="flex: 1">
              {{ row.models.slice(0, 3).join(", ") }}
              <span v-if="row.models.length > 3" class="muted">
                他 {{ row.models.length - 3 }} 件
              </span>
            </span>
            <span class="mono small muted">{{ row.calls.toLocaleString() }} 回</span>
            <span class="mono small" style="width: 92px; text-align: right">
              {{ usd(row.cost) }}
            </span>
          </div>
          <div class="tl-track" style="height: 8px">
            <div
              class="tl-bar"
              style="background: var(--accent)"
              :style="{ width: widthOf(row.cost, byVendor) + '%' }"
            />
          </div>
        </div>
      </div>
    </section>

    <section class="section">
      <h2>日ごとの推移 (過去 {{ days }} 日)</h2>

      <div v-if="daily.length === 0 && !loading" class="card muted">
        日ごとの記録がありません。
      </div>

      <div v-else class="card">
        <div
          v-for="d in daily"
          :key="d.date"
          class="row"
          style="gap: 8px; margin-bottom: 4px"
        >
          <span class="mono small" style="width: 90px">{{ d.date }}</span>
          <div class="tl-track" style="height: 14px">
            <div
              class="tl-bar"
              style="background: var(--accent)"
              :style="{ width: widthOf(d.cost, daily) + '%' }"
            />
          </div>
          <span class="mono small" style="width: 92px; text-align: right">
            {{ usd(d.cost) }}
          </span>
        </div>
      </div>
    </section>

    <section class="section">
      <h2>操作ごと</h2>
      <p class="section-note">料金の多い順。</p>
      <div v-if="byOp.length === 0 && !loading" class="card muted">
        この期間の記録がありません。
      </div>
      <div v-else class="card" style="overflow-x: auto">
        <table>
          <thead>
            <tr>
              <th>操作</th>
              <th class="num">回数</th>
              <th class="num">入力</th>
              <th class="num">出力</th>
              <th class="num">キャッシュ書き</th>
              <th class="num">キャッシュ読み</th>
              <th class="num">料金</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="row in byOp" :key="'t-' + row.key">
              <td class="mono small">{{ row.key }}</td>
              <td class="num">{{ row.calls.toLocaleString() }}</td>
              <td class="num">{{ compact(row.input) }}</td>
              <td class="num">{{ compact(row.output) }}</td>
              <td class="num">{{ compact(row.cacheWrite) }}</td>
              <td class="num">{{ compact(row.cacheRead) }}</td>
              <td class="num">{{ usd(row.cost) }}</td>
            </tr>
          </tbody>
        </table>
      </div>
    </section>
  </div>
</template>

<script setup lang="ts">
import type { PropType } from "vue";
import { callKernel, describe } from "~/utils/kernel";

//  kernel の /api/usage/* が受け付ける期間の名前 (today / 7d / 30d / all)。
//  日の区切りは kernel 側で日本時間。
const PERIODS = [
  { key: "today", label: "今日", days: 7 },
  { key: "7d", label: "7 日", days: 7 },
  { key: "30d", label: "30 日", days: 30 },
  { key: "all", label: "全期間", days: 90 },
];

interface Row {
  key: string;
  calls: number;
  input: number;
  output: number;
  cacheWrite: number;
  cacheRead: number;
  cost: number;
}

interface VendorRow extends Row {
  vendor: string;
  models: string[];
}

const VENDOR_LABEL: Record<string, string> = {
  anthropic: "Anthropic (Claude)",
  openai: "OpenAI (ChatGPT)",
  google: "Google (Gemini)",
  jev: "Jev",
  local: "Local (Ollama)",
  unknown: "不明",
};

function vendorLabel(vendor: string): string {
  return VENDOR_LABEL[vendor] || vendor;
}

const period = ref("7d");
const byOp = ref<Row[]>([]);
const byVendor = ref<VendorRow[]>([]);
const byScope = ref<Row[]>([]);
const byProject = ref<Row[]>([]);
const byModule = ref<Row[]>([]);
const projectNames = ref<Record<string, string>>({});
const daily = ref<{ date: string; cost: number }[]>([]);
const total = ref({ calls: 0, input: 0, output: 0, cacheWrite: 0, cacheRead: 0, cost: 0 });
const error = ref("");
const loading = ref(false);

const days = computed(
  () => PERIODS.find((p) => p.key === period.value)?.days || 7,
);
const periodLabel = computed(
  () => PERIODS.find((p) => p.key === period.value)?.label || "",
);

function num(v: unknown): number {
  const n = Number(v);
  return Number.isFinite(n) ? n : 0;
}

//  kernel の集計結果の 1 行を画面の形にする (項目名は kernel に合わせる)。
function toRow(r: any, key: string): Row {
  return {
    key,
    calls: num(r.calls),
    input: num(r.input_tokens),
    output: num(r.output_tokens),
    cacheWrite: num(r.cache_w),
    cacheRead: num(r.cache_r),
    cost: num(r.cost_usd),
  };
}

async function loadCaller(dim: string): Promise<Row[]> {
  const reply = await callKernel<any>("/api/usage/by_caller", {
    query: { period: period.value, dim },
    timeout: 40,
  });
  if (!reply.ok) return [];
  const list = reply.data?.rows || [];
  return (Array.isArray(list) ? list : [])
    .map((r: any) => toRow(r, String(r.key || "")))
    .sort((a, b) => b.cost - a.cost);
}

async function loadProjectNames(): Promise<void> {
  const reply = await callKernel<any>("/core/project/list", {
    method: "POST",
    body: {},
    timeout: 30,
  });
  if (!reply.ok) return;
  const list = reply.data?.projects || [];
  const names: Record<string, string> = {};
  for (const p of Array.isArray(list) ? list : []) {
    const id = String(p.project_id || p.id || "");
    if (id) names[id] = String(p.name || id);
  }
  projectNames.value = names;
}

async function load(): Promise<void> {
  loading.value = true;
  error.value = "";

  const [opReply, dayReply, vendorReply, scopes, projects, modules] = await Promise.all([
    callKernel<any>("/api/usage/by_op", {
      query: { period: period.value },
      timeout: 40,
    }),
    callKernel<any>("/api/usage/daily", {
      query: { days: String(days.value) },
      timeout: 40,
    }),
    callKernel<any>("/api/usage/by_vendor", {
      query: { period: period.value },
      timeout: 40,
    }),
    loadCaller("scope"),
    loadCaller("project"),
    loadCaller("module"),
    loadProjectNames(),
  ]);

  loading.value = false;
  byScope.value = scopes;
  byProject.value = projects;
  byModule.value = modules;

  if (!opReply.ok) {
    error.value = `使用量を取得できません: ${describe(opReply.detail)}`;
  } else {
    const list = opReply.data?.by_op || [];
    byOp.value = (Array.isArray(list) ? list : [])
      .map((r: any) => toRow(r, String(r.op || "-")))
      .sort((a, b) => b.cost - a.cost);
    //  総額は操作ごとの合計ではなく、 kernel が打ち切りなしで集計した合計を使う。
    const t = opReply.data?.total || {};
    total.value = {
      calls: num(t.calls),
      input: num(t.input_tokens),
      output: num(t.output_tokens),
      cacheWrite: num(t.cache_w),
      cacheRead: num(t.cache_r),
      cost: num(t.cost_usd),
    };
  }

  if (dayReply.ok) {
    const list = dayReply.data?.daily || [];
    daily.value = (Array.isArray(list) ? list : [])
      .map((d: any) => ({ date: String(d.date || ""), cost: num(d.cost_usd) }))
      .sort((a, b) => a.date.localeCompare(b.date));
  }

  if (vendorReply.ok) {
    const list = vendorReply.data?.by_vendor || [];
    byVendor.value = (Array.isArray(list) ? list : [])
      .map((r: any) => ({
        ...toRow(r, String(r.vendor || "unknown")),
        vendor: String(r.vendor || "unknown"),
        models: Array.isArray(r.models) ? r.models.map((x: any) => String(x)) : [],
      }))
      .sort((a, b) => b.cost - a.cost);
  } else {
    byVendor.value = [];
  }
}

function scopeLabel(key: string): string {
  return key || "記録なし";
}

function projectLabel(key: string): string {
  if (!key) return "記録なし";
  return projectNames.value[key] ? `${projectNames.value[key]} (${key})` : key;
}

function moduleLabel(key: string): string {
  return key || "記録なし";
}

function widthOf(cost: number, rows: { cost: number }[]): number {
  const max = Math.max(...rows.map((r) => r.cost), 0.0001);
  return Math.max((cost / max) * 100, 0.5);
}

function usd(v: number): string {
  if (v === 0) return "$0";
  if (v < 0.01) return `$${v.toFixed(4)}`;
  if (v < 100) return `$${v.toFixed(2)}`;
  return `$${Math.round(v).toLocaleString()}`;
}

function compact(v: number): string {
  if (v >= 1_000_000_000) return `${(v / 1_000_000_000).toFixed(1)}G`;
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(1)}M`;
  if (v >= 1_000) return `${(v / 1_000).toFixed(1)}K`;
  return String(v);
}

//  内訳の表 (トークン / プロジェクト / モジュールで共通)。
const BreakdownTable = defineComponent({
  props: {
    rows: { type: Array as PropType<Row[]>, required: true },
    label: { type: Function as PropType<(k: string) => string>, required: true },
    loading: { type: Boolean, default: false },
  },
  setup(props) {
    return () => {
      if (props.rows.length === 0 && !props.loading) {
        return h("div", { class: "card muted" }, "この期間の記録がありません。");
      }
      const head = ["", "回数", "入力", "出力", "キャッシュ書き", "キャッシュ読み", "料金"];
      return h("div", { class: "card", style: "overflow-x: auto" }, [
        h("table", [
          h("thead", [
            h("tr", head.map((t, i) => h("th", { class: i === 0 ? "" : "num" }, t))),
          ]),
          h(
            "tbody",
            props.rows.map((r) =>
              h("tr", { key: r.key || "(none)" }, [
                h("td", { class: r.key ? "mono small" : "muted small" }, props.label(r.key)),
                h("td", { class: "num" }, r.calls.toLocaleString()),
                h("td", { class: "num" }, compact(r.input)),
                h("td", { class: "num" }, compact(r.output)),
                h("td", { class: "num" }, compact(r.cacheWrite)),
                h("td", { class: "num" }, compact(r.cacheRead)),
                h("td", { class: "num" }, usd(r.cost)),
              ]),
            ),
          ),
        ]),
      ]);
    };
  },
});

watch(period, load);
onMounted(load);
</script>

<style scoped>
.vendor-pill {
  display: inline-block;
  padding: 2px 10px;
  border-radius: 12px;
  font-size: 11px;
  font-weight: 600;
  border: 1px solid transparent;
  min-width: 120px;
  text-align: center;
}

.vendor-anthropic { background: #f5edd8; color: #7a4a00; border-color: #e3c893; }
.vendor-openai    { background: #d9f2e3; color: #0f5a37; border-color: #7fd0a4; }
.vendor-google    { background: #e1ecfd; color: #15469b; border-color: #92b4ef; }
.vendor-jev       { background: #efe1fa; color: #5c25a1; border-color: #c5a4ea; }
.vendor-local     { background: #eaeaea; color: #444;    border-color: #c7c7c7; }
.vendor-unknown   { background: #fafafa; color: #888;    border-color: #ddd; }
</style>
