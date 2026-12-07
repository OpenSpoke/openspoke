<template>
  <div>
    <div class="page-head">
      <div>
        <h1>認証情報</h1>
        <div class="sub">
          GitHub / GitLab / Anthropic / TypeSafe / Cloudflare / Linode の鍵を kernel の保管庫で預かる
        </div>
      </div>
      <button class="quiet" :disabled="loading" @click="load">
        {{ loading ? "取得中" : "再読み込み" }}
      </button>
    </div>

    <div v-if="notice" class="note" :class="notice.kind">{{ notice.text }}</div>
    <div v-if="error" class="note ng">{{ error }}</div>

    <div v-if="health" class="note info">
      保管庫の状態: {{ health.mode || "不明" }}
      <template v-if="health.count !== undefined"> / 登録 {{ health.count }} 件</template>
    </div>

    <section class="section">
      <div class="segmented">
        <button
          v-for="p in PROVIDERS"
          :key="p.key"
          :class="{ on: provider === p.key }"
          @click="provider = p.key"
        >
          {{ p.label }}
        </button>
      </div>
    </section>

    <section v-if="provider === 'anthropic' && isAdmin" class="section">
      <h2>既定スコープ</h2>
      <div class="card">
        <p class="section-note" style="margin-top: 0">
          <code>/core/claude/generate-text</code> を <code>credential_scope</code> 指定なしで呼んだときに
          kernel が使うスコープを選びます。 未指定なら保管庫既定の
          <code>anthropic</code> が使われます。 ここで選べるのは下の一覧にある組織スコープです。
        </p>

        <div class="row">
          <div class="field" style="flex: 2; min-width: 240px">
            <label>既定のスコープ</label>
            <select v-model="defaultScopeDraft" :disabled="savingDefault">
              <option value="">(未指定 — 保管庫既定の anthropic を使う)</option>
              <option
                v-for="r in rows.filter((x) => x.scopeType === 'org')"
                :key="r.scopeId"
                :value="r.scopeId"
              >
                {{ r.scopeId }}{{ r.note ? ' — ' + r.note : '' }}
              </option>
            </select>
          </div>
          <div class="field" style="flex: 0; min-width: 100px">
            <label>&nbsp;</label>
            <button class="primary" :disabled="savingDefault" @click="saveDefaultScope">
              {{ savingDefault ? "保存中" : "保存" }}
            </button>
          </div>
        </div>

        <p class="muted small" style="margin-top: 8px">
          現在の設定:
          <strong>{{ currentDefaultScope || "未指定 (anthropic)" }}</strong>
        </p>
        <p v-if="defaultScopeNote" class="muted small">{{ defaultScopeNote }}</p>
      </div>
    </section>

    <section class="section">
      <h2>登録済み</h2>

      <div v-if="rows.length === 0 && !loading" class="card muted">
        この種類の鍵はまだ登録されていません。
      </div>

      <div v-else class="card" style="overflow-x: auto">
        <table>
          <thead>
            <tr>
              <th>範囲</th>
              <th>対象</th>
              <th>備考</th>
              <th>最後に使われた</th>
              <th>更新</th>
              <th style="width: 160px">操作</th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="r in rows" :key="r.scopeType + '/' + r.scopeId">
              <td>{{ scopeLabel(r.scopeType) }}</td>
              <td class="mono small">{{ r.scopeId }}</td>
              <td class="small">{{ r.note || "-" }}</td>
              <td class="small">{{ r.lastUsedAt ? fmtJst(parseUtc(r.lastUsedAt)) : "-" }}</td>
              <td class="small">{{ r.updatedAt ? fmtJst(parseUtc(r.updatedAt)) : "-" }}</td>
              <td>
                <div v-if="canEdit(r)" class="row" style="gap: 6px">
                  <button class="sm quiet" @click="startReplace(r)">差し替え</button>
                  <button class="sm quiet" @click="verify(r)">確認</button>
                  <button class="sm danger" @click="remove(r)">削除</button>
                </div>
                <span v-else class="muted small">-</span>
              </td>
            </tr>
          </tbody>
        </table>
      </div>
    </section>

    <section class="section">
      <h2>登録・差し替え</h2>

      <div class="card">
        <p class="section-note" style="margin-top: 0">
          同じ範囲と対象に入れ直すと差し替わります。鍵の値は保管庫に入り、
          この画面にも Git にも残りません。
          既にある鍵を替えるなら、上の一覧の「差し替え」を押すと
          範囲と対象が埋まります。
        </p>

        <div v-if="!isAdmin" class="note info">
          登録できるのはご自身の鍵だけです。組織で共有する鍵は管理者が設定します。
        </div>

        <div v-if="replacing" class="note">
          <strong class="mono">{{ replacing }}</strong> の鍵を差し替えます。
          <button class="sm quiet" style="margin-left: 8px" @click="clearForm">
            やめる
          </button>
        </div>

        <div class="row">
          <div class="field" style="flex: 1; min-width: 150px">
            <label>範囲</label>
            <select v-if="isAdmin" v-model="formScopeType">
              <option value="org">組織</option>
              <option value="user">利用者</option>
            </select>
            <input v-else value="利用者" disabled />
          </div>
          <div class="field" style="flex: 2; min-width: 220px">
            <label>{{ scopeIdHint }}</label>
            <input v-model="formScopeId" class="mono" :disabled="!isAdmin" />
          </div>
        </div>

        <div v-if="provider === 'gitlab' && formScopeType === 'user'" class="field">
          <label>GitLab のホスト</label>
          <input v-model="formHost" class="mono" placeholder="gitlab.example.com" />
        </div>


        <template v-if="provider === 'linode_objects'">
          <div class="row">
            <div class="field" style="flex: 2; min-width: 220px">
              <label>エンドポイント</label>
              <input v-model="formEndpoint" class="mono" />
            </div>
            <div class="field" style="flex: 1; min-width: 150px">
              <label>地域名 (リージョン)</label>
              <input v-model="formRegion" class="mono" />
            </div>
          </div>
          <div class="field">
            <label>アクセスキー</label>
            <input
              v-model="formAccessKey"
              type="password"
              class="mono"
              autocomplete="new-password"
            />
          </div>
          <div class="field">
            <label>シークレットキー</label>
            <input
              v-model="formSecretKey"
              type="password"
              class="mono"
              autocomplete="new-password"
            />
          </div>
        </template>

        <div v-else class="field">
          <label>鍵</label>
          <input
            v-model="formToken"
            type="password"
            class="mono"
            autocomplete="new-password"
          />
        </div>

        <div class="field">
          <label>備考</label>
          <input v-model="formNote" placeholder="省略可" />
        </div>

        <div class="row" style="margin-top: 12px">
          <button
            class="primary"
            :disabled="!formScopeId.trim() || !hasSecret || saving"
            @click="save"
          >
            {{ saving ? "登録中" : "登録する" }}
          </button>
          <span v-if="blockedReason" class="muted small">{{ blockedReason }}</span>
          <span v-else class="muted small">登録のあと自動で確認します。</span>
        </div>
      </div>
    </section>
  </div>
</template>

<script setup lang="ts">
import { callKernel, describe } from "~/utils/kernel";
import { fmtJst, parseUtc } from "~/utils/format";

const PROVIDERS = [
  { key: "github", label: "GitHub" },
  { key: "gitlab", label: "GitLab" },
  { key: "anthropic", label: "Anthropic" },
  { key: "openai", label: "OpenAI" },
  { key: "gemini", label: "Google Gemini" },
  { key: "typesafe", label: "TypeSafe" },
  { key: "cloudflare", label: "Cloudflare" },
  { key: "linode", label: "Linode" },
  { key: "linode_objects", label: "Linode Object Storage" },
];

interface Row {
  provider: string;
  scopeType: string;
  scopeId: string;
  note: string;
  host: string;
  region: string;
  lastUsedAt: string;
  updatedAt: string;
}

const me = await useMe();

//  管理者は組織スコープも他人の個人スコープも扱える。
//  ロールが読めないときは隠さない (実際の可否はカーネルが判定する)。
const isAdmin = computed(() => !me.value.rolesKnown || me.value.isAdmin);

//  カーネルの _require_admin_or_self_user は、個人スコープの scope_id が
//  preferred_username または email と一致することを求める。
const selfId = computed(() => me.value.user || me.value.email || "");

/*  この行を操作してよいか。
 *  管理者は全部。それ以外は自分の個人スコープだけ。
 */
function canEdit(r: Row): boolean {
  if (isAdmin.value) return true;
  return r.scopeType === "user" && r.scopeId === selfId.value;
}

const provider = ref("github");
const rows = ref<Row[]>([]);
const health = ref<{ mode?: string; count?: number } | null>(null);
const error = ref("");
const loading = ref(false);
const saving = ref(false);
const notice = ref<{ kind: "ok" | "ng"; text: string } | null>(null);

//  管理者以外は個人スコープしか扱えないので、はじめから user にしておく。
const formScopeType = ref(isAdmin.value ? "org" : "user");
const formScopeId = ref(isAdmin.value ? "" : selfId.value);
//  GitLab の個人スコープでは、対象が自分のログイン識別子になるため
//  「ホスト:組織」からホストを取り出せない。別の欄で受ける。
const formHost = ref("gitlab.example.com");
const formToken = ref("");
//  一覧から「差し替え」を押したときの対象の表示用。
const replacing = ref("");
const formNote = ref("");
//  Linode Object Storage はアクセスキーとシークレットキーの 2 つで 1 組。
//  エンドポイントと地域名は、利用者が入れる (例: us-east-1.linodeobjects.com / us-east-1)。
const DEFAULT_ENDPOINT = "";
const DEFAULT_REGION = "";
const formAccessKey = ref("");
const formSecretKey = ref("");
const formEndpoint = ref(DEFAULT_ENDPOINT);
const formRegion = ref(DEFAULT_REGION);

const hasSecret = computed(() =>
  provider.value === "linode_objects"
    ? !!formAccessKey.value && !!formSecretKey.value
    : !!formToken.value,
);

function str(v: unknown): string {
  return v === undefined || v === null ? "" : String(v);
}

/*  項目名に入れる形を書く。
 *
 *  薄い字で例を出すのはやめた。入力済みの値と見分けがつかず、
 *  「入っているのにボタンが押せない」という誤解を生む。
 */
const scopeIdHint = computed(() => {
  if (provider.value === "gitlab") return "対象 (ホスト:組織 の形)";
  if (provider.value === "cloudflare") return "Cloudflare アカウント ID";
  if (provider.value === "linode") return "Linode アカウント識別名 (例: default)";
  if (provider.value === "linode_objects") return "識別名 (例: backup)";
  return formScopeType.value === "org" ? "組織名" : "利用者 ID";
});

/*  押せないときは理由を出す。
 *  例示を入力済みと見違えて止まることがあるため。
 */
const blockedReason = computed(() => {
  if (saving.value) return "";
  const missing: string[] = [];
  if (!formScopeId.value.trim()) missing.push(scopeIdHint.value);
  if (provider.value === "linode_objects") {
    if (!formEndpoint.value.trim()) missing.push("エンドポイント");
    if (!formAccessKey.value) missing.push("アクセスキー");
    if (!formSecretKey.value) missing.push("シークレットキー");
  } else if (!formToken.value) {
    missing.push("鍵");
  }
  if (missing.length === 0) return "";
  return `${missing.join(" と ")} を入れてください。`;
});


async function load(): Promise<void> {
  loading.value = true;
  const [listReply, healthReply] = await Promise.all([
    callKernel<any>("/core/git_credentials/list", {
      query: { provider: provider.value },
      timeout: 30,
    }),
    callKernel<any>("/core/git_credentials/health", { timeout: 20 }),
  ]);
  loading.value = false;

  if (!listReply.ok) {
    error.value = `一覧を取得できません: ${describe(listReply.detail)}`;
    rows.value = [];
  } else {
    error.value = "";
    const list =
      listReply.data?.credentials || listReply.data?.items || listReply.data || [];
    rows.value = (Array.isArray(list) ? list : [])
      .map((c: any) => ({
        provider: str(c.provider),
        scopeType: str(c.scope_type),
        scopeId: str(c.scope_id),
        note: str(c.note),
        host: str(c.host),
        region: str(c.region),
        lastUsedAt: str(c.last_used_at),
        updatedAt: str(c.updated_at),
      }))
      .filter((c) => !c.provider || c.provider === provider.value)
      .sort((a, b) => a.scopeId.localeCompare(b.scopeId));
  }

  if (healthReply.ok) {
    const h = healthReply.data || {};
    health.value = {
      mode: str(h.bootstrap_mode || h.mode),
      count: typeof h.count === "number" ? h.count : undefined,
    };
  }
}

function base(r: { scopeType: string; scopeId: string }): string {
  //  対象の名前にスラッシュが入ることがあるので、そのままパスに入れる。
  return `/core/git_credentials/${provider.value}/${r.scopeType}/${r.scopeId}`;
}

/*  一覧の行から差し替えを始める。
 *  対象を手で打ち直さずに済むようにする。
 */
function startReplace(r: Row): void {
  provider.value = r.provider || provider.value;
  formScopeType.value = r.scopeType || "org";
  formScopeId.value = r.scopeId;
  formToken.value = "";
  formNote.value = "";
  formAccessKey.value = "";
  formSecretKey.value = "";
  formEndpoint.value = r.host || DEFAULT_ENDPOINT;
  formRegion.value = r.region || DEFAULT_REGION;
  replacing.value = `${r.provider} / ${r.scopeId}`;
  notice.value = null;
}

function clearForm(): void {
  //  管理者以外は対象を自分に固定しているので、空にせず戻す。
  formScopeId.value = isAdmin.value ? "" : selfId.value;
  if (!isAdmin.value) formScopeType.value = "user";
  formToken.value = "";
  formNote.value = "";
  formAccessKey.value = "";
  formSecretKey.value = "";
  formEndpoint.value = DEFAULT_ENDPOINT;
  formRegion.value = DEFAULT_REGION;
  replacing.value = "";
}

async function save(): Promise<void> {
  saving.value = true;
  //  kernel が受け取るのは token / note / account_name / account_type /
  //  host / api_base_url だけ。username という項目は無いので送っても
  //  捨てられる。Fleet が使う利用者名は Secret 側にある。
  const body: Record<string, unknown> = {};
  if (provider.value === "linode_objects") {
    //  2 つのキーはカーネルが 1 つにまとめて秘密分散に預ける。
    body.access_key = formAccessKey.value.trim();
    body.secret_key = formSecretKey.value.trim();
    body.host = formEndpoint.value.trim() || DEFAULT_ENDPOINT;
    body.region = formRegion.value.trim();
  } else {
    body.token = formToken.value;
  }
  if (formNote.value.trim()) body.note = formNote.value.trim();

  const target = { scopeType: formScopeType.value, scopeId: formScopeId.value.trim() };

  //  GitLab だけ host が必須 (kernel が _validate_host で弾く)。
  //  対象が "{host}:{組織}" の形なので、その前半を使う。
  if (provider.value === "gitlab") {
    //  個人スコープは対象がログイン識別子なので、そこからホストを
    //  取り出せない。別の欄で受けた値を使う。
    const sep = target.scopeId.indexOf(":");
    const host =
      target.scopeType === "user"
        ? formHost.value.trim()
        : sep > 0
          ? target.scopeId.slice(0, sep)
          : "";
    if (!host) {
      saving.value = false;
      notice.value = {
        kind: "ng",
        text:
          "対象は 「ホスト:組織」 の形で入れてください " +
          "(例 gitlab.example.com:your-org-name)。",
      };
      return;
    }
    body.host = host;
  }
  const reply = await callKernel(base(target), {
    method: "PUT",
    body,
    timeout: 30,
  });

  if (!reply.ok) {
    saving.value = false;
    notice.value = { kind: "ng", text: describe(reply.detail) || "登録できません" };
    return;
  }

  //  入れたらすぐ確認する。通らない鍵を気づかずに置かないため。
  const v = await callKernel(`${base(target)}/verify`, { method: "POST", timeout: 40 });
  saving.value = false;

  //  カーネルは鍵が通らなくても HTTP 200 で verification.ok=false を返す。
  const vr = (v.data as any)?.verification;
  notice.value =
    v.ok && vr?.ok
      ? { kind: "ok", text: `${target.scopeId} に登録し、確認も通りました。` }
      : {
          kind: "ng",
          text: `登録はできましたが確認が通りません: ${
            v.ok ? describe(vr?.error) : describe(v.detail)
          }`,
        };

  //  うまくいったら欄を空にする。対象が残ると、次に別のものを
  //  登録するときに前の値を消す手間がかかり、押し間違いの元にもなる。
  clearForm();
  await load();
}

async function verify(r: Row): Promise<void> {
  const reply = await callKernel(`${base(r)}/verify`, { method: "POST", timeout: 40 });
  const vr = (reply.data as any)?.verification;
  notice.value =
    reply.ok && vr?.ok
      ? { kind: "ok", text: `${r.scopeId} の鍵は有効です。` }
      : {
          kind: "ng",
          text: `${r.scopeId} の鍵が通りません: ${
            reply.ok ? describe(vr?.error) : describe(reply.detail)
          }`,
        };
  await load();
}

async function remove(r: Row): Promise<void> {
  //  鍵を消すのは戻せない。差し替えと押し違えたときのために必ず聞く。
  const sure = confirm(
    `${r.provider} / ${r.scopeId} の鍵を削除します。戻せません。\n\n` +
      "鍵を入れ替えたいだけなら、削除ではなく「差し替え」を使ってください。",
  );
  if (!sure) return;

  const reply = await callKernel(base(r), { method: "DELETE", timeout: 30 });
  notice.value = reply.ok
    ? { kind: "ok", text: `${r.scopeId} の鍵を削除しました。` }
    : { kind: "ng", text: describe(reply.detail) || "削除できません" };
  await load();
}

function scopeLabel(t: string): string {
  return { org: "組織", user: "利用者" }[t] || t;
}

const defaultScopeDraft = ref("");
const currentDefaultScope = ref<string | null>(null);
const savingDefault = ref(false);
const defaultScopeNote = ref("");

async function loadDefaultScope(): Promise<void> {
  if (provider.value !== "anthropic" || !isAdmin.value) {
    currentDefaultScope.value = null;
    defaultScopeDraft.value = "";
    defaultScopeNote.value = "";
    return;
  }
  const r = await callKernel<any>(
    "/core/git_credentials/settings/anthropic-default-scope",
    { timeout: 20 },
  );
  if (r.ok) {
    const scope = (r.data?.scope as string) || "";
    currentDefaultScope.value = scope || null;
    defaultScopeDraft.value = scope;
    defaultScopeNote.value = "";
  } else {
    defaultScopeNote.value = `現在の設定を取得できません: ${describe(r.detail)}`;
  }
}

async function saveDefaultScope(): Promise<void> {
  savingDefault.value = true;
  defaultScopeNote.value = "";
  const scope = (defaultScopeDraft.value || "").trim();
  const r = await callKernel<any>(
    "/core/git_credentials/settings/anthropic-default-scope",
    { method: "PUT", body: { scope: scope || null }, timeout: 30 },
  );
  savingDefault.value = false;
  if (r.ok) {
    const next = (r.data?.scope as string) || "";
    currentDefaultScope.value = next || null;
    defaultScopeDraft.value = next;
    const label = next || "未指定 (anthropic)";
    defaultScopeNote.value =
      `保存しました。 次に kernel が ${label} のキーを引くときに反映されます ` +
      `(既にキャッシュ済みの別 scope のクライアントは Pod 再起動まで残ります)。`;
    notice.value = { kind: "ok", text: `既定スコープを ${label} に設定しました。` };
  } else {
    defaultScopeNote.value = `保存に失敗しました: ${describe(r.detail)}`;
    notice.value = { kind: "ng", text: describe(r.detail) || "保存に失敗しました" };
  }
}

watch(provider, async () => {
  await load();
  await loadDefaultScope();
});
onMounted(async () => {
  await load();
  await loadDefaultScope();
});
</script>
