<template>
  <div>
    <div class="page-head">
      <div>
        <h1>秘密分散</h1>
        <div class="sub">
          secret-share の保管状況
          <template v-if="data"> / {{ data.holders.length }} か所中 {{ data.threshold }} か所で復元</template>
          <template v-if="lastAt"> / 取得 {{ fmtJst(lastAt) }}</template>
        </div>
      </div>
      <button class="quiet" :disabled="loading" @click="load">
        {{ loading ? "点検中" : "点検し直す" }}
      </button>
    </div>

    <div v-if="error" class="note ng">{{ error }}</div>

    <div class="note info">
      値そのものと断片そのものは、この画面にもブラウザーにも届きません。
      表示するのは、項目の用途と名前、保管先ごとの断片の有無・座標・長さ、
      断片のフィンガープリント、点検の合否だけです。
      フィンガープリントは表示のたびに変わる乱数を混ぜて作るので、
      同じ表示の中で断片どうしが違うことを見るためだけに使えます。
    </div>

    <template v-if="data">
      <section class="section">
        <h2>保管先</h2>
        <div class="metrics">
          <div v-for="h in data.holders" :key="h.name" class="metric">
            <div class="label">
              {{ h.role === "front" ? "窓口役" : "保管役" }} / 座標 {{ h.x }}
            </div>
            <div class="value">{{ h.name }}</div>
            <div class="small">
              <span v-if="h.reachable" class="tag ok">届く</span>
              <span v-else class="tag ng">届かない</span>
              <span v-if="h.reachable" class="muted"> {{ h.count }} 件を保管</span>
            </div>
          </div>
        </div>
      </section>

      <div class="metrics">
        <div class="metric">
          <div class="label">項目</div>
          <div class="value">{{ data.items.length }}</div>
        </div>
        <div class="metric">
          <div class="label">すべて合格</div>
          <div class="value">{{ counts.ok }}</div>
        </div>
        <div class="metric">
          <div class="label">要注意 (欠けた保管先あり)</div>
          <div class="value">{{ counts.warn }}</div>
        </div>
        <div class="metric">
          <div class="label">不合格</div>
          <div class="value">{{ counts.ng }}</div>
        </div>
        <div class="metric">
          <div class="label">名前不明</div>
          <div class="value">{{ counts.unnamed }}</div>
        </div>
      </div>

      <section class="section">
        <div class="card">
          <div class="row">
            <div class="field" style="flex: 1; min-width: 160px">
              <label>用途</label>
              <select v-model="fNs">
                <option value="">すべて</option>
                <option v-for="n in namespaces" :key="n" :value="n">{{ n }}</option>
              </select>
            </div>
            <div class="field" style="flex: 1; min-width: 160px">
              <label>結果</label>
              <select v-model="fStatus">
                <option value="">すべて</option>
                <option value="ok">合格</option>
                <option value="warn">要注意</option>
                <option value="ng">不合格</option>
              </select>
            </div>
            <div class="field" style="flex: 2; min-width: 200px">
              <label>名前で絞り込み</label>
              <input v-model="fText" placeholder="名前の一部" />
            </div>
          </div>
        </div>
      </section>

      <section v-for="g in groups" :key="g.ns" class="section">
        <h2>{{ g.ns }}</h2>

        <details v-for="it in g.items" :key="it.id" class="fold">
          <summary>
            <span v-if="statusOf(it) === 'ok'" class="tag ok">合格</span>
            <span v-else-if="statusOf(it) === 'warn'" class="tag run">要注意</span>
            <span v-else class="tag ng">不合格</span>
            <strong v-if="it.key">{{ it.key }}</strong>
            <span v-else class="mono small">識別子 {{ it.id.slice(0, 16) }}…</span>
            <span class="spacer" />
            <span class="muted small">
              {{ it.length === null ? "-" : `${it.length} バイト` }} /
              {{ it.latest_t ? fmtJst(new Date(it.latest_t)) : "-" }}
            </span>
          </summary>

          <div class="body">
            <div class="ss-holders">
              <div
                v-for="s in it.shares"
                :key="s.holder"
                class="ss-holder"
                :class="s.state === 'ok' ? 'is-ok' : 'is-ng'"
              >
                <div class="ss-name">{{ s.holder }}</div>
                <div class="small">
                  <span v-if="s.state === 'ok'" class="tag ok">断片あり</span>
                  <span v-else class="tag ng">{{ stateLabel(s.state) }}</span>
                </div>
                <table v-if="s.state === 'ok'" class="small">
                  <tbody>
                    <tr>
                      <th>座標</th>
                      <td class="mono">{{ s.x }}</td>
                    </tr>
                    <tr>
                      <th>長さ</th>
                      <td class="mono">{{ s.len }} バイト</td>
                    </tr>
                    <tr>
                      <th>フィンガープリント</th>
                      <td class="mono">{{ s.mark }}</td>
                    </tr>
                    <tr>
                      <th>書き込み</th>
                      <td class="mono">{{ fmtJst(new Date(s.t)) }}</td>
                    </tr>
                    <tr>
                      <th>保持している組</th>
                      <td class="mono">{{ s.sets }}</td>
                    </tr>
                  </tbody>
                </table>
              </div>
            </div>

            <table class="small" style="margin-top: 12px">
              <tbody>
                <tr v-for="c in checkRows(it)" :key="c.label">
                  <th style="width: 40px">
                    <span :class="c.pass ? 'tag ok' : 'tag ng'">{{ c.pass ? "合格" : "不合格" }}</span>
                  </th>
                  <td>
                    {{ c.label }}
                    <div class="muted">{{ c.detail }}</div>
                  </td>
                </tr>
              </tbody>
            </table>

            <div class="muted small mono" style="margin-top: 8px">
              識別子 {{ it.id }}<template v-if="it.set"> / 組 {{ it.set }}</template>
            </div>
            <div v-if="!it.key" class="muted small" style="margin-top: 4px">
              名前はまだ台帳にありません。この項目が次に読み書きされたときに名前が付きます。
            </div>
          </div>
        </details>
      </section>

      <div v-if="groups.length === 0 && !loading" class="card muted">
        該当する項目がありません。
      </div>
    </template>
  </div>
</template>

<script setup lang="ts">
import { fmtJst } from "~/utils/format";

interface Share {
  holder: string;
  state: string;
  x?: number;
  t?: number;
  len?: number;
  mark?: string;
  sets?: number;
}

interface Checks {
  enough: boolean;
  distinct_x: boolean;
  shares_differ: boolean;
  combos_agree: boolean;
  combos_checked: number;
  below_threshold_hidden: boolean;
}

interface Item {
  id: string;
  namespace: string | null;
  key: string | null;
  length: number | null;
  latest_t: number | null;
  set: string | null;
  shares: Share[];
  checks: Checks;
}

interface Holder {
  name: string;
  role: string;
  x: number;
  reachable: boolean;
  count: number | null;
}

interface Inventory {
  threshold: number;
  holders: Holder[];
  items: Item[];
  generated_at: number;
}

const UNNAMED = "名前不明";

const data = ref<Inventory | null>(null);
const error = ref("");
const loading = ref(false);
const lastAt = ref<Date | null>(null);

const fNs = ref("");
const fStatus = ref("");
const fText = ref("");

async function load(): Promise<void> {
  loading.value = true;
  try {
    const res = await $fetch<{ ok: boolean; status: number; data?: Inventory; detail?: unknown }>(
      "/api/secretshare",
    );
    lastAt.value = new Date();
    if (!res.ok || !res.data) {
      error.value = `点検できません (状態 ${res.status}): ${String(res.detail ?? "")}`;
      return;
    }
    error.value = "";
    data.value = res.data;
  } catch (e: unknown) {
    error.value = `点検できません: ${e instanceof Error ? e.message : String(e)}`;
  } finally {
    loading.value = false;
  }
}

function allChecks(it: Item): boolean {
  const c = it.checks;
  return c.enough && c.distinct_x && c.shares_differ && c.combos_agree && c.below_threshold_hidden;
}

function statusOf(it: Item): string {
  if (!allChecks(it)) return "ng";
  if (it.shares.some((s) => s.state !== "ok")) return "warn";
  return "ok";
}

function stateLabel(state: string): string {
  return (
    {
      absent: "断片なし",
      unreachable: "届かない",
      stale: "古い組だけ",
      broken: "読めない断片",
    }[state] || state
  );
}

function checkRows(it: Item) {
  const k = data.value?.threshold ?? 2;
  const n = it.shares.length;
  const have = it.shares.filter((s) => s.state === "ok").length;
  const c = it.checks;
  return [
    {
      label: `復元に要る ${k} か所以上に断片がある`,
      detail: `最新の組の断片がある保管先は ${n} か所中 ${have} か所`,
      pass: c.enough,
    },
    {
      label: "断片の座標が重なっていない",
      detail: "座標が重なると、別々の断片として数えられない",
      pass: c.distinct_x,
    },
    {
      label: "断片どうしがすべて違う",
      detail: "同じ値を複数か所にそのまま置いていれば、ここで不合格になる",
      pass: c.shares_differ,
    },
    {
      label: `どの ${k} か所の組み合わせで戻しても同じ値になる`,
      detail: `試した組み合わせ ${c.combos_checked} 通り (戻した値は窓口役の中で比べてすぐ消す)`,
      pass: c.combos_agree,
    },
    {
      label: `${k - 1} か所分の断片だけでは値にならない`,
      detail:
        k === 2
          ? "どの断片も、戻した値と一致しない"
          : `${k - 1} か所分で戻した結果が、どれも値と一致しない`,
      pass: c.below_threshold_hidden,
    },
  ];
}

const counts = computed(() => {
  const items = data.value?.items ?? [];
  return {
    ok: items.filter((i) => statusOf(i) === "ok").length,
    warn: items.filter((i) => statusOf(i) === "warn").length,
    ng: items.filter((i) => statusOf(i) === "ng").length,
    unnamed: items.filter((i) => !i.namespace).length,
  };
});

const namespaces = computed(() =>
  [...new Set((data.value?.items ?? []).map((i) => i.namespace || UNNAMED))].sort(),
);

const groups = computed(() => {
  const items = (data.value?.items ?? []).filter((i) => {
    const ns = i.namespace || UNNAMED;
    if (fNs.value && ns !== fNs.value) return false;
    if (fStatus.value && statusOf(i) !== fStatus.value) return false;
    if (fText.value && !(i.key || "").toLowerCase().includes(fText.value.toLowerCase()))
      return false;
    return true;
  });
  const map = new Map<string, Item[]>();
  for (const i of items) {
    const ns = i.namespace || UNNAMED;
    if (!map.has(ns)) map.set(ns, []);
    map.get(ns)!.push(i);
  }
  return [...map.entries()]
    .sort((a, b) => (a[0] === UNNAMED ? 1 : b[0] === UNNAMED ? -1 : a[0].localeCompare(b[0])))
    .map(([ns, list]) => ({ ns, items: list }));
});

onMounted(load);
</script>

<style scoped>
.ss-holders {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(200px, 1fr));
  gap: var(--s3);
}
.ss-holder {
  border: 1px solid var(--line);
  border-radius: var(--radius-sm);
  padding: var(--s3);
  background: var(--surface-2);
}
.ss-holder.is-ok {
  border-color: var(--ok);
}
.ss-holder.is-ng {
  border-color: var(--ng);
}
.ss-name {
  font-weight: 600;
  margin-bottom: var(--s2);
}
.ss-holder table th {
  width: 9em;
  white-space: nowrap;
}
</style>
