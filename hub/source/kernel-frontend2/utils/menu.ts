//  画面の一覧。サイドバーとルーティングはここだけを見て組み立てる。
//
//  用語の方針 (topic claude_japanese_wording_no_invented_kanji):
//    1. 製品名・固有名詞はそのまま        CI / Fleet / Kubectl / Claude
//    2. 適切な日本語があればそれを使う    利用者 / 認証情報 / 脆弱性
//    3. 無ければカタカナ                  スポーン / スポーク / クラスター
//    4. 無理に漢字へ訳さない              スポーンを「差配」などとしない
//
//  adminOnly は管理者だけに見せるもの。
//  隠す範囲は旧 UI の URL_TO_VIEW_FULL の絞り込みに合わせてある
//  (利用者 / ナレッジベース / チャット / コスト / 脆弱性)。

export interface MenuItem {
  path: string;
  label: string;
  group: string;
  adminOnly?: boolean;
  //  同じ path でクエリだけ違う項目を 2 つ出したいとき用。 NuxtLink には
  //  { path, query } の形で渡す。 選択の判定も query を見る (default.vue)。
  query?: Record<string, string>;
}

export const MENU: MenuItem[] = [
  //  インフラ
  { path: "/spokes", label: "スポーク", group: "インフラ" },
  { path: "/clusters", label: "クラスター", group: "インフラ" },
  { path: "/nodes", label: "ノード", group: "インフラ" },
  { path: "/kubectl", label: "Kubectl", group: "インフラ" },

  //  タスク管理
  { path: "/projects", label: "プロジェクト", group: "タスク管理" },
  { path: "/modules", label: "モジュール", group: "タスク管理" },

  //  ビルド
  { path: "/spawns", label: "スポーン", group: "ビルド" },
  { path: "/chat", label: "チャット", group: "ビルド", adminOnly: true },
  { path: "/ci", label: "CI", group: "ビルド" },
  { path: "/fleet", label: "Fleet", group: "ビルド" },

  //  知識ベース
  //  知識ベースは 2 系統に分けて扱う。 自然言語の知見は
  //  Markdown、 構造的な設計は SysML v2。
  {
    path: "/knowledgebase",
    label: "知識ベース(Markdown)",
    group: "知識ベース",
    adminOnly: true,
    query: { rep: "markdown" },
  },
  {
    path: "/knowledgebase",
    label: "知識ベース(SysML v2)",
    group: "知識ベース",
    adminOnly: true,
    query: { rep: "sysml" },
  },

  //  監視
  { path: "/security", label: "脆弱性", group: "監視", adminOnly: true },
  { path: "/audit", label: "監査", group: "監視" },
  //  secret-share の点検。値は出さず、断片が本当に分散しているかだけを見る。
  { path: "/secret-share", label: "秘密分散", group: "監視", adminOnly: true },
  { path: "/cost", label: "コスト", group: "監視", adminOnly: true },

  //  管理
  { path: "/users", label: "利用者", group: "管理", adminOnly: true },
  //  一般ユーザーにも出す。カーネルは個人スコープ (scope_type=user) に
  //  対応していて、自分のトークンだけは登録・確認・削除できる。
  //  組織スコープは管理者のみで、画面側でも出し分ける。
  { path: "/credentials", label: "認証情報", group: "管理" },
];

export const GROUPS = [
  "インフラ",
  "タスク管理",
  "ビルド",
  "知識ベース",
  "監視",
  "管理",
];

export function visibleMenu(isAdmin: boolean, rolesKnown: boolean): MenuItem[] {
  //  ロールが読めないときは隠さない。実際の可否は kernel が判定する。
  if (!rolesKnown) return MENU;
  return MENU.filter((item) => !item.adminOnly || isAdmin);
}
