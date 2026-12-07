<template>
  <div>
    <div class="page-head">
      <div>
        <h1>利用者</h1>
        <div class="sub">Keycloak の realm {{ realm }} の利用者とロール、見られる範囲</div>
      </div>
      <button class="quiet" :disabled="loading" @click="load">
        {{ loading ? "取得中" : "再読み込み" }}
      </button>
    </div>

    <div v-if="notice" class="note" :class="notice.kind">{{ notice.text }}</div>
    <div v-if="error" class="note ng">{{ error }}</div>
    <div v-if="aclError" class="note ng">{{ aclError }}</div>

    <div class="metrics">
      <div class="metric">
        <div class="label">利用者数</div>
        <div class="value">{{ users.length }}</div>
      </div>
      <div class="metric">
        <div class="label">有効</div>
        <div class="value">{{ users.filter((u) => u.enabled).length }}</div>
      </div>
      <div class="metric">
        <div class="label">管理者</div>
        <div class="value">{{ users.filter((u) => u.roles.includes(ADMIN)).length }}</div>
      </div>
      <div class="metric">
        <div class="label">権限の登録あり</div>
        <div class="value">{{ registeredCount }}</div>
      </div>
    </div>

    <section class="section">
      <div class="card">
        <div class="row">
          <div class="field" style="flex: 2; min-width: 220px">
            <label>名前やメールで絞り込み</label>
            <input v-model="fText" placeholder="一部で可" />
          </div>
          <div class="field" style="flex: 1; min-width: 160px">
            <label>ロール</label>
            <select v-model="fRole">
              <option value="">すべて</option>
              <option v-for="r in allRoles" :key="r" :value="r">{{ r }}</option>
            </select>
          </div>
          <label class="switch" style="margin-top: 18px">
            <input v-model="fEnabled" type="checkbox" />
            <span>有効な人のみ</span>
          </label>
        </div>
      </div>
    </section>

    <section class="section">
      <h2>一覧</h2>

      <details v-for="u in filtered" :key="u.id" class="fold">
        <summary>
          <span class="tag" :class="u.enabled ? 'ok' : 'idle'">
            {{ u.enabled ? "有効" : "無効" }}
          </span>
          <strong>{{ u.username }}</strong>
          <span class="muted small">{{ u.email || "" }}</span>
          <span class="spacer" />
          <span v-if="u.roles.includes(ADMIN)" class="tag ng">管理者</span>
          <span v-else class="tag plain">{{ scopeSummary(u.username) }}</span>
        </summary>

        <div class="body">
          <table>
            <tbody>
              <tr>
                <th style="width: 140px">名前</th>
                <td>{{ [u.firstName, u.lastName].filter(Boolean).join(" ") || "-" }}</td>
              </tr>
              <tr>
                <th>メール</th>
                <td class="mono small">{{ u.email || "-" }}</td>
              </tr>
              <tr>
                <th>ID</th>
                <td class="mono small">{{ u.id }}</td>
              </tr>
              <tr>
                <th>作成</th>
                <td>{{ u.createdAt ? fmtJst(new Date(u.createdAt)) : "-" }}</td>
              </tr>
              <tr>
                <th>ロール</th>
                <td>
                  <span v-if="u.roles.length === 0" class="muted">なし</span>
                  <span
                    v-for="r in u.roles"
                    :key="r"
                    class="tag plain"
                    style="margin: 2px 4px 2px 0"
                  >
                    {{ r }}
                  </span>
                </td>
              </tr>
              <tr>
                <th>見られるクラスター</th>
                <td>
                  <span v-if="u.roles.includes(ADMIN)" class="muted">
                    すべて (管理者は権限の設定に関わらず全部見られます)
                  </span>
                  <template v-else>
                    <span v-if="savedClusters(u.username).length === 0" class="muted">
                      なし
                    </span>
                    <span
                      v-for="c in savedClusters(u.username)"
                      :key="c"
                      class="tag plain"
                      style="margin: 2px 4px 2px 0"
                    >
                      {{ c === "*" ? "すべて" : c }}
                    </span>
                  </template>
                </td>
              </tr>
              <tr>
                <th>見られるモジュール</th>
                <td>
                  <span v-if="u.roles.includes(ADMIN)" class="muted">すべて</span>
                  <template v-else>
                    <span v-if="savedModules(u.username).length === 0" class="muted">
                      なし
                    </span>
                    <span
                      v-for="m in savedModules(u.username)"
                      :key="m"
                      class="tag plain"
                      style="margin: 2px 4px 2px 0"
                    >
                      {{ m === "*" ? "すべて" : m }}
                    </span>
                  </template>
                </td>
              </tr>
              <tr>
                <th>権限の更新</th>
                <td class="muted small">
                  <template v-if="acls[u.username]?.updated_at">
                    {{ fmtJst(new Date(acls[u.username].updated_at)) }}
                    <template v-if="acls[u.username]?.updated_by">
                      / {{ acls[u.username].updated_by }}
                    </template>
                  </template>
                  <template v-else>登録なし</template>
                </td>
              </tr>
            </tbody>
          </table>

          <div v-if="canWrite" class="row" style="margin-top: 16px">
            <button
              v-if="!u.roles.includes(ADMIN)"
              class="sm"
              @click="setRole(u, ADMIN, true)"
            >
              管理者にする
            </button>
            <button v-else class="sm danger" @click="setRole(u, ADMIN, false)">
              管理者から外す
            </button>
            <span class="spacer" />
            <span class="muted small">
              無効化やパスワードの初期化は Keycloak の画面で行ってください。
            </span>
          </div>

          <div v-if="canWrite && edits[u.username]" class="scope">
            <h3>見られる範囲</h3>
            <p class="muted small">
              管理者はこの設定に関わらず全部見られます。登録が無い人は何も見られません。
            </p>

            <div class="scope-block">
              <div class="row">
                <strong class="small">クラスター</strong>
                <label class="switch">
                  <input v-model="edits[u.username].allClusters" type="checkbox" />
                  <span>すべて許す</span>
                </label>
              </div>
              <div v-if="!edits[u.username].allClusters" class="picks">
                <label v-for="c in clusterOptions" :key="c" class="pick">
                  <input
                    v-model="edits[u.username].clusters"
                    type="checkbox"
                    :value="c"
                  />
                  <span>{{ c }}</span>
                </label>
                <label
                  v-for="c in extraClusters(u.username)"
                  :key="c"
                  class="pick"
                >
                  <input
                    v-model="edits[u.username].clusters"
                    type="checkbox"
                    :value="c"
                  />
                  <span>{{ c }} <span class="muted">(いまは無い)</span></span>
                </label>
                <span v-if="clusterOptions.length === 0" class="muted small">
                  クラスターの一覧を取れませんでした。
                </span>
              </div>
            </div>

            <div class="scope-block">
              <div class="row">
                <strong class="small">モジュール</strong>
                <label class="switch">
                  <input v-model="edits[u.username].allModules" type="checkbox" />
                  <span>すべて許す</span>
                </label>
              </div>
              <div v-if="!edits[u.username].allModules" class="picks">
                <label v-for="m in moduleOptions" :key="m" class="pick">
                  <input
                    v-model="edits[u.username].modules"
                    type="checkbox"
                    :value="m"
                  />
                  <span>{{ m }}</span>
                </label>
                <label
                  v-for="m in extraModules(u.username)"
                  :key="m"
                  class="pick"
                >
                  <input
                    v-model="edits[u.username].modules"
                    type="checkbox"
                    :value="m"
                  />
                  <span>{{ m }} <span class="muted">(いまは無い)</span></span>
                </label>
                <span v-if="moduleOptions.length === 0" class="muted small">
                  台帳のモジュール一覧を取れませんでした。
                </span>
              </div>
            </div>

            <div class="field">
              <label>備考</label>
              <input v-model="edits[u.username].notes" placeholder="誰が何のために、など" />
            </div>

            <div class="row" style="margin-top: 12px">
              <button
                class="sm"
                :disabled="edits[u.username].saving"
                @click="saveScope(u)"
              >
                {{ edits[u.username].saving ? "保存中" : "この人の範囲を保存" }}
              </button>
              <button
                class="sm danger"
                :disabled="edits[u.username].saving || !acls[u.username]"
                @click="dropScope(u)"
              >
                登録ごと消す
              </button>
              <span class="spacer" />
              <span class="muted small">
                反映はその人の次の読み込みから効きます。
              </span>
            </div>
          </div>
        </div>
      </details>

      <div v-if="filtered.length === 0 && !loading" class="card muted">
        該当する利用者がいません。
      </div>
    </section>
  </div>
</template>

<script setup lang="ts">
import { fmtJst } from "~/utils/format";
import { osSearch } from "~/utils/opensearch";

const ADMIN = "openspoke_admin";

interface User {
  id: string;
  username: string;
  email: string;
  firstName: string;
  lastName: string;
  enabled: boolean;
  createdAt: number;
  roles: string[];
}

interface AclDoc {
  username?: string;
  display_name?: string;
  email?: string;
  allowed_clusters?: string[];
  allowed_modules?: string[];
  notes?: string;
  updated_at?: string;
  updated_by?: string;
}

interface Edit {
  allClusters: boolean;
  allModules: boolean;
  clusters: string[];
  modules: string[];
  notes: string;
  saving: boolean;
}

const me = await useMe();
const canWrite = computed(() => me.value.isAdmin);

const users = ref<User[]>([]);
const realm = ref("rag");
const error = ref("");
const aclError = ref("");
const loading = ref(false);
const notice = ref<{ kind: "ok" | "ng"; text: string } | null>(null);

//  利用者の名前 (Keycloak の username) を鍵にした権限の登録。
const acls = ref<Record<string, AclDoc>>({});
//  画面で編集している途中の値。保存するまで acls には入れない。
const edits = ref<Record<string, Edit>>({});

//  選べるクラスターとモジュールの一覧。
const clusterOptions = ref<string[]>([]);
const moduleOptions = ref<string[]>([]);

const fText = ref("");
const fRole = ref("");
const fEnabled = ref(false);

interface KcReply<T = any> {
  ok: boolean;
  status: number;
  data?: T;
  detail?: unknown;
}

async function kc<T = any>(
  path: string,
  method = "GET",
  body?: unknown,
): Promise<KcReply<T>> {
  try {
    return await $fetch<KcReply<T>>("/api/keycloak", {
      method: "POST",
      body: { path, method, body },
    });
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    return { ok: false, status: 0, detail: message };
  }
}

//  権限の読み書き口。管理者でなければ 403 が返る。
async function acl<T = any>(body: Record<string, unknown>): Promise<KcReply<T>> {
  try {
    return await $fetch<KcReply<T>>("/api/useracl", { method: "POST", body });
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    return { ok: false, status: 0, detail: message };
  }
}

function detail(v: unknown): string {
  if (!v) return "";
  if (typeof v === "string") return v;
  const o = v as any;
  return o.errorMessage || o.error || o.statusMessage || JSON.stringify(v).slice(0, 200);
}

function asStrings(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.map((v) => String(v)).filter(Boolean);
}

function savedClusters(username: string): string[] {
  return asStrings(acls.value[username]?.allowed_clusters);
}

function savedModules(username: string): string[] {
  return asStrings(acls.value[username]?.allowed_modules);
}

//  一覧の行の右端に出す短い説明。
function scopeSummary(username: string): string {
  const doc = acls.value[username];
  if (!doc) return "権限 未登録";
  const c = asStrings(doc.allowed_clusters);
  if (c.includes("*")) return "クラスター すべて";
  if (c.length === 0) return "クラスター なし";
  return `クラスター ${c.length} 件`;
}

const registeredCount = computed(() => Object.keys(acls.value).length);

//  選べるクラスターの一覧を取る。
async function loadClusters(): Promise<void> {
  const got = await osSearch<any>("spoke_clusters", { size: 500 }, 40);
  if (!got.ok) {
    clusterOptions.value = [];
    return;
  }
  const names = got.hits
    //  止めてあるクラスターは選べない (list_clusters と同じ扱い)。
    .filter((c: any) => String(c.status || "") !== "disabled")
    .map((c: any) => String(c.cluster_name || c.name || c._id || ""))
    .filter(Boolean);
  clusterOptions.value = [...new Set(names)].sort();
}

//  選べるモジュールの一覧を台帳から取る。形は "Core/Hub" のような鍵。
async function loadModules(): Promise<void> {
  const got = await osSearch<any>(
    "fleet_state",
    { size: 1, query: { ids: { values: ["ledger"] } } },
    40,
  );
  if (!got.ok || got.hits.length === 0) {
    moduleOptions.value = [];
    return;
  }
  const cats = (got.hits[0] as any).categories || {};
  const keys: string[] = [];
  for (const [catName, cat] of Object.entries<any>(cats)) {
    for (const modName of Object.keys(cat || {})) {
      keys.push(`${catName}/${modName}`);
    }
  }
  moduleOptions.value = [...new Set(keys)].sort();
}

//  権限の登録をまとめて取る。
async function loadAcls(): Promise<void> {
  const reply = await acl<AclDoc[]>({ action: "list" });
  if (!reply.ok) {
    aclError.value = `権限の一覧を取得できません: ${detail(reply.detail)}`;
    acls.value = {};
    return;
  }
  aclError.value = "";
  const map: Record<string, AclDoc> = {};
  for (const doc of reply.data || []) {
    const name = String(doc.username || (doc as any)._id || "");
    if (name) map[name] = doc;
  }
  acls.value = map;
}

//  画面の編集用の値を、保存済みの値から作り直す。
function seedEdits(): void {
  const next: Record<string, Edit> = {};
  for (const u of users.value) {
    const c = savedClusters(u.username);
    const m = savedModules(u.username);
    next[u.username] = {
      allClusters: c.includes("*"),
      allModules: m.includes("*"),
      clusters: c.filter((x) => x !== "*"),
      modules: m.filter((x) => x !== "*"),
      notes: String(acls.value[u.username]?.notes || ""),
      saving: false,
    };
  }
  edits.value = next;
}

/*  選択肢は いま登録されているものだけを出す。
 *  昔のクラスターやモジュールの名前を全員の選択肢に混ぜてはいけない。
 *
 *  ただし、 その人の登録に残っている古い名前を黙って消すのも困るので、
 *  その人の欄にだけ「いまは無い」として別に出し、 外せるようにする。 */
function extraClusters(name: string): string[] {
  const e = edits.value[name];
  if (!e) return [];
  return e.clusters.filter((c) => !clusterOptions.value.includes(c)).sort();
}

function extraModules(name: string): string[] {
  const e = edits.value[name];
  if (!e) return [];
  return e.modules.filter((m) => !moduleOptions.value.includes(m)).sort();
}

async function load(): Promise<void> {
  loading.value = true;
  const reply = await kc<any[]>("/users?max=500&briefRepresentation=false");

  if (!reply.ok) {
    loading.value = false;
    error.value = `利用者一覧を取得できません: ${detail(reply.detail)}`;
    return;
  }
  error.value = "";

  const list = Array.isArray(reply.data) ? reply.data : [];

  //  ロールは 1 人ずつ引く。多いときは時間がかかるので並行に投げる。
  const roleReplies = await Promise.all(
    list.map((u: any) => kc<any[]>(`/users/${u.id}/role-mappings/realm`)),
  );

  users.value = list
    .map((u: any, i: number) => ({
      id: String(u.id),
      username: String(u.username || ""),
      email: String(u.email || ""),
      firstName: String(u.firstName || ""),
      lastName: String(u.lastName || ""),
      enabled: Boolean(u.enabled),
      createdAt: Number(u.createdTimestamp || 0),
      roles: (roleReplies[i].ok && Array.isArray(roleReplies[i].data)
        ? roleReplies[i].data!
        : []
      )
        .map((r: any) => String(r.name))
        .sort(),
    }))
    .sort((a, b) => a.username.localeCompare(b.username));

  //  権限まわりは管理者だけが読める。
  if (canWrite.value) {
    await Promise.all([loadClusters(), loadModules(), loadAcls()]);
    seedEdits();
  }

  loading.value = false;
}

const allRoles = computed(() =>
  [...new Set(users.value.flatMap((u) => u.roles))].sort(),
);

const filtered = computed(() =>
  users.value.filter((u) => {
    if (fEnabled.value && !u.enabled) return false;
    if (fRole.value && !u.roles.includes(fRole.value)) return false;
    if (fText.value) {
      const q = fText.value.toLowerCase();
      const hay = `${u.username} ${u.email} ${u.firstName} ${u.lastName}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  }),
);

async function setRole(u: User, role: string, add: boolean): Promise<void> {
  //  ロールの実体 (id と name) を取ってから付け外しする。
  const roleReply = await kc<any>(`/roles/${role}`);
  if (!roleReply.ok) {
    notice.value = { kind: "ng", text: `ロール ${role} が見つかりません` };
    return;
  }

  const body = [{ id: roleReply.data.id, name: roleReply.data.name }];
  const reply = await kc(
    `/users/${u.id}/role-mappings/realm`,
    add ? "POST" : "DELETE",
    body,
  );

  notice.value = reply.ok
    ? {
        kind: "ok",
        text: `${u.username} を${add ? "管理者にしました" : "管理者から外しました"}。`,
      }
    : { kind: "ng", text: detail(reply.detail) || "変更できません" };

  await load();
}

function show(list: string[]): string {
  if (list.includes("*")) return "すべて";
  if (list.length === 0) return "なし";
  return list.join(", ");
}

async function saveScope(u: User): Promise<void> {
  const e = edits.value[u.username];
  if (!e) return;

  const nextClusters = e.allClusters ? ["*"] : [...e.clusters].sort();
  const nextModules = e.allModules ? ["*"] : [...e.modules].sort();
  const nowClusters = savedClusters(u.username);
  const nowModules = savedModules(u.username);

  //  上書きなので、 何がどう変わるかを出して一度止める。
  //  画面の印を見落としたまま保存して、 今あるものを消してしまう事故を防ぐ。
  const changed =
    JSON.stringify(nextClusters) !== JSON.stringify([...nowClusters].sort()) ||
    JSON.stringify(nextModules) !== JSON.stringify([...nowModules].sort());
  if (changed) {
    const ok = window.confirm(
      `${u.username} の見られる範囲を次のように書き換えます。\n\n` +
        `クラスター\n  いま: ${show(nowClusters)}\n  あと: ${show(nextClusters)}\n\n` +
        `モジュール\n  いま: ${show(nowModules)}\n  あと: ${show(nextModules)}`,
    );
    if (!ok) return;
  }

  e.saving = true;

  const reply = await acl({
    action: "save",
    username: u.username,
    displayName: [u.firstName, u.lastName].filter(Boolean).join(" ") || u.username,
    email: u.email,
    allowedClusters: nextClusters,
    allowedModules: nextModules,
    notes: e.notes,
  });

  e.saving = false;

  if (!reply.ok) {
    notice.value = { kind: "ng", text: detail(reply.detail) || "保存できません" };
    return;
  }
  notice.value = { kind: "ok", text: `${u.username} の見られる範囲を保存しました。` };
  await loadAcls();
  seedEdits();
}

async function dropScope(u: User): Promise<void> {
  const ok = window.confirm(
    `${u.username} の権限の登録を消します。\n` +
      `消すと、 この人は何も見られなくなります。\n\n` +
      `いまのクラスター: ${show(savedClusters(u.username))}\n` +
      `いまのモジュール: ${show(savedModules(u.username))}`,
  );
  if (!ok) return;

  const e = edits.value[u.username];
  if (e) e.saving = true;

  const reply = await acl({ action: "delete", username: u.username });

  if (e) e.saving = false;

  if (!reply.ok) {
    notice.value = { kind: "ng", text: detail(reply.detail) || "消せません" };
    return;
  }
  notice.value = {
    kind: "ok",
    text: `${u.username} の権限の登録を消しました (何も見られない状態です)。`,
  };
  await loadAcls();
  seedEdits();
}

onMounted(load);
</script>

<style scoped>
.scope {
  margin-top: 20px;
  padding-top: 16px;
  border-top: 1px solid var(--line-soft);
}

.scope h3 {
  margin: 0 0 4px;
  font-size: 13px;
}

.scope-block {
  margin-top: 14px;
}

.picks {
  display: flex;
  flex-wrap: wrap;
  gap: 6px 16px;
  margin-top: 8px;
}

.pick {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  font-size: 12.5px;
  cursor: pointer;
}

/*  共通の input の見た目 (幅 100%、 内側の余白 7px、 枠、 背景) が
 *  checkbox にも当たると、 印が潰れて 入っているのか分からなくなる。
 *  ここだけ素の checkbox に戻す。 */
.pick input[type="checkbox"],
.scope .switch input[type="checkbox"] {
  width: auto;
  flex: 0 0 auto;
  margin: 0;
  padding: 0;
  border: 0;
  background: none;
  accent-color: var(--accent);
}
</style>
