<template>
  <div class="shell">
    <aside class="sidebar">
      <div class="brand">
        <span class="dot" />
        <span>OpenSpoke</span>
      </div>

      <div class="who">
        <template v-if="me.user || me.email">
          <div class="name">{{ me.user || me.email }}</div>
          <div v-if="me.email && me.email !== me.user" class="mail">
            {{ me.email }}
          </div>
        </template>
        <div v-else class="mail">(利用者を取得できていません)</div>
      </div>

      <nav class="nav">
        <template v-for="group in GROUPS" :key="group">
          <div v-if="inGroup(group).length" class="nav-group">{{ group }}</div>
          <NuxtLink
            v-for="item in inGroup(group)"
            :key="linkKey(item)"
            :to="item.query ? { path: item.path, query: item.query } : item.path"
            :class="{ on: isOn(item) }"
          >
            {{ item.label }}
          </NuxtLink>
        </template>
      </nav>

      <div class="sidebar-foot">
        <a href="/oauth2/sign_out" @click.prevent="logout">ログアウト</a>
      </div>
    </aside>

    <main class="main">
      <slot />
    </main>
  </div>
</template>

<script setup lang="ts">
import { GROUPS, visibleMenu, type MenuItem } from "~/utils/menu";

const route = useRoute();
const me = await useMe();

const menu = computed<MenuItem[]>(() =>
  visibleMenu(me.value.isAdmin, me.value.rolesKnown),
);

function inGroup(group: string): MenuItem[] {
  return menu.value.filter((item) => item.group === group);
}

function isOn(item: MenuItem): boolean {
  if (item.path === "/") return route.path === "/";
  if (route.path !== item.path && !route.path.startsWith(`${item.path}/`)) {
    return false;
  }
  //  同じ path でクエリだけ違う項目 (例: /knowledgebase?rep=markdown と
  //  /knowledgebase?rep=sysml) は、 URL のクエリの値まで見てから選択を決める。
  if (item.query) {
    for (const [k, v] of Object.entries(item.query)) {
      if (String(route.query[k] || "") !== v) return false;
    }
    return true;
  }
  return true;
}

function linkKey(item: MenuItem): string {
  //  path だけだと query 違いの 2 項目で key が衝突するので、 query も含める。
  return item.path + "?" + new URLSearchParams(item.query || {}).toString();
}

//  ログアウトは oauth2-proxy と Keycloak の両方を続けて落とす。
//  片方だけだと、すぐに自動で入り直してしまう。
//  Keycloak の URL は実行時の設定 (NUXT_PUBLIC_KEYCLOAK_URL)、 戻り先は今開いている画面の URL から作る。
const config = useRuntimeConfig();

function logout() {
  const back = encodeURIComponent(`${window.location.origin}/`);
  const kc =
    `${config.public.keycloakUrl}/realms/${config.public.keycloakRealm}/protocol/openid-connect/logout` +
    `?client_id=rag-frontend1&post_logout_redirect_uri=${back}`;
  window.location.href = `/oauth2/sign_out?rd=${encodeURIComponent(kc)}`;
}
</script>
