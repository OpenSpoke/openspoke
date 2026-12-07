<template>
  <div>
    <div class="page-head">
      <div>
        <h1>プロジェクト</h1>
        <div class="sub">スポーンをまとめる単位</div>
      </div>
      <button class="quiet" :disabled="loading" @click="load">
        {{ loading ? "取得中" : "再読み込み" }}
      </button>
    </div>

    <div v-if="notice" class="note" :class="notice.kind">{{ notice.text }}</div>
    <div v-if="error" class="note ng">{{ error }}</div>

    <section v-if="canWrite" class="section">
      <details class="fold">
        <summary>新しいプロジェクトを作る</summary>
        <div class="body">
          <div class="field">
            <label>名前</label>
            <input v-model="newName" placeholder="例: ショッピングアプリの移植" />
          </div>
          <div class="field">
            <label>説明</label>
            <textarea v-model="newDesc" rows="2" placeholder="省略可" />
          </div>
          <div class="row" style="margin-top: 12px">
            <button class="primary" :disabled="!newName.trim() || creating" @click="create">
              {{ creating ? "作成中" : "作る" }}
            </button>
          </div>
        </div>
      </details>
    </section>

    <section class="section">
      <h2>一覧</h2>

      <details v-for="(p, idx) in rows" :key="p.id" class="fold" :open="idx === 0">
        <summary>
          <span class="tag" :class="p.status === 'archived' ? 'idle' : 'ok'">
            {{ p.status === "archived" ? "保管" : "進行中" }}
          </span>
          <strong>{{ p.name || p.id }}</strong>
          <span class="muted mono small">{{ p.id }}</span>
          <span class="spacer" />
          <span class="muted small">{{ fmtJst(parseUtc(p.createdAt)) }}</span>
        </summary>

        <div class="body">
          <table>
            <tbody>
              <tr v-if="p.description">
                <th style="width: 140px">説明</th>
                <td>{{ p.description }}</td>
              </tr>
              <tr>
                <th>所有者</th>
                <td>{{ p.owners.join(", ") || "-" }}</td>
              </tr>
              <tr v-if="p.members.length">
                <th>参加者</th>
                <td>{{ p.members.join(", ") }}</td>
              </tr>
              <tr>
                <th>作成</th>
                <td>{{ fmtJst(parseUtc(p.createdAt)) }}</td>
              </tr>
              <tr v-if="p.updatedAt">
                <th>更新</th>
                <td>{{ fmtJst(parseUtc(p.updatedAt)) }}</td>
              </tr>
              <tr>
                <th>Claude スコープ</th>
                <td>
                  <template v-if="isAdmin">
                    <div class="row" style="gap: 8px">
                      <select v-model="p.claudeScopeDraft" :disabled="p.savingScope" style="flex: 1; min-width: 240px">
                        <option value="">(既定スコープを使う)</option>
                        <option v-for="s in anthropicScopes" :key="s" :value="s">{{ s }}</option>
                      </select>
                      <button class="sm primary" :disabled="p.savingScope" @click="saveScope(p)">
                        {{ p.savingScope ? "保存中" : "保存" }}
                      </button>
                    </div>
                    <p class="muted small" style="margin-top: 6px">
                      このプロジェクトに属するモジュールが Claude API を呼ぶときに使う Anthropic 組織スコープ。
                      未指定なら、 認証情報画面で設定した既定スコープが使われる。
                      現在の設定: <strong>{{ p.claudeScope || "(既定スコープを使う)" }}</strong>
                    </p>
                  </template>
                  <template v-else>
                    {{ p.claudeScope || "(既定スコープを使う)" }}
                  </template>
                </td>
              </tr>
            </tbody>
          </table>

          <div v-if="canWrite && p.status !== 'archived'" class="row" style="margin-top: 16px">
            <button class="sm" @click="archive(p.id)">保管する</button>
          </div>
        </div>
      </details>

      <div v-if="rows.length === 0 && !loading" class="card muted">
        プロジェクトがありません。
      </div>
    </section>
  </div>
</template>

<script setup lang="ts">
import { callKernel, describe } from "~/utils/kernel";
import { fmtJst, parseUtc } from "~/utils/format";

interface Project {
  id: string;
  name: string;
  description: string;
  status: string;
  owners: string[];
  members: string[];
  createdAt: string;
  updatedAt: string;
  claudeScope: string;
  claudeScopeDraft: string;
  savingScope: boolean;
}

const me = await useMe();
const canWrite = computed(() => !me.value.rolesKnown || me.value.isAdmin);
//  組織スコープの設定変更は管理者のみ (個人スコープの概念はこのページには出さない)。
const isAdmin = computed(() => !me.value.rolesKnown || me.value.isAdmin);

const rows = ref<Project[]>([]);
const anthropicScopes = ref<string[]>([]);
const error = ref("");
const loading = ref(false);
const creating = ref(false);
const notice = ref<{ kind: "ok" | "ng"; text: string } | null>(null);

const newName = ref("");
const newDesc = ref("");

function str(v: unknown): string {
  return v === undefined || v === null ? "" : String(v);
}

function arr(v: unknown): string[] {
  return Array.isArray(v) ? v.map(String) : [];
}

//  Anthropic 登録済みの組織スコープ名の一覧を取る。
//  他のトークンを名前だけで選ばせないため、 プルダウンはこの一覧に限る
//  (カーネル側の /core/project/update も同じ一覧に対して検証する)。
async function loadAnthropicScopes(): Promise<void> {
  const reply = await callKernel<any>("/core/git_credentials/list", {
    query: { provider: "anthropic" },
    timeout: 30,
  });
  if (!reply.ok) {
    anthropicScopes.value = [];
    return;
  }
  const list = reply.data?.items || reply.data?.credentials || reply.data || [];
  anthropicScopes.value = (Array.isArray(list) ? list : [])
    .filter((c: any) => str(c.scope_type) === "org")
    .map((c: any) => str(c.scope_id))
    .filter((s: string) => s)
    .sort();
}

async function load(): Promise<void> {
  loading.value = true;
  const [listReply] = await Promise.all([
    callKernel<any>("/core/project/list", {
      method: "POST",
      body: {},
      timeout: 30,
    }),
    loadAnthropicScopes(),
  ]);
  loading.value = false;

  if (!listReply.ok) {
    error.value = `プロジェクト一覧を取得できません: ${describe(listReply.detail)}`;
    return;
  }
  error.value = "";

  const list = listReply.data?.projects || listReply.data?.items || listReply.data || [];
  rows.value = (Array.isArray(list) ? list : [])
    .map((p: any) => {
      const scope = str(p.claude_scope);
      return {
        id: str(p.project_id || p.id || p._id),
        name: str(p.name),
        description: str(p.description),
        status: str(p.status) || "active",
        owners: arr(p.owners),
        members: arr(p.members),
        createdAt: str(p.created_at),
        updatedAt: str(p.updated_at),
        claudeScope: scope,
        claudeScopeDraft: scope,
        savingScope: false,
      };
    })
    .sort((a, b) => (b.createdAt || "").localeCompare(a.createdAt || ""));
}

async function create(): Promise<void> {
  creating.value = true;
  const reply = await callKernel("/core/project/create", {
    method: "POST",
    body: { name: newName.value.trim(), description: newDesc.value.trim() },
    timeout: 30,
  });
  creating.value = false;

  notice.value = reply.ok
    ? { kind: "ok", text: `${newName.value} を作りました。` }
    : { kind: "ng", text: describe(reply.detail) || "作れません" };
  if (reply.ok) {
    newName.value = "";
    newDesc.value = "";
  }
  await load();
}

async function archive(id: string): Promise<void> {
  const reply = await callKernel("/core/project/archive", {
    method: "POST",
    body: { project_id: id },
    timeout: 30,
  });
  notice.value = reply.ok
    ? { kind: "ok", text: `${id} を保管しました。` }
    : { kind: "ng", text: describe(reply.detail) || "保管できません" };
  await load();
}

async function saveScope(p: Project): Promise<void> {
  p.savingScope = true;
  const scope = (p.claudeScopeDraft || "").trim();
  const reply = await callKernel<any>("/core/project/update", {
    method: "POST",
    body: {
      project_id: p.id,
      claude_scope: scope || null,
    },
    timeout: 30,
  });
  p.savingScope = false;
  if (!reply.ok) {
    notice.value = { kind: "ng", text: describe(reply.detail) || "保存に失敗しました" };
    return;
  }
  const next = str(reply.data?.project?.claude_scope);
  p.claudeScope = next;
  p.claudeScopeDraft = next;
  const label = next || "(既定スコープを使う)";
  notice.value = {
    kind: "ok",
    text: `${p.name || p.id} の Claude スコープを ${label} に設定しました。`,
  };
}

onMounted(load);
</script>
