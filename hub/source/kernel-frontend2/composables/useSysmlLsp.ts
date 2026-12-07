//  ブラウザだけで完結する SysML v2 の解析窓口。
//
//  言語サーバ (sysml-v2-lsp 0.40.0 の dist/server/browserServerMain.js) を
//  Web Worker で起こして、 LSP の JSON-RPC で話す。 本文を受け取ったら
//  textDocument/didOpen で登録し、 カスタム要求 sysml/model で、
//  要素 (elements) と関係 (relationships) を取り出す。
//
//  本体の browserServerMain.js と OMG の標準ライブラリ (sysml.library/) は
//  Dockerfile でコンテナの public/sysml-lsp/ に入れている。 Nuxt の静的
//  配信にそのまま乗り、 /sysml-lsp/browserServerMain.js で取れる。

//  言語サーバの要素 (ElementDTO 相当)。 実際の形は symbolToElementDTO の
//  返り値で、 type / name / displayName / symbolId / range / children /
//  attributes / relationships の 8 つ。 type は symbol.kind の素の文字列
//  ("package", "part", "part def", "port", "port def", "attribute",
//  "attribute def", "connection", "transition", "flow", "allocation",
//  "state", "state def", "action", "action def", "requirement",
//  "requirement def", "use case", "use case def", "item", "item def",
//  "view", "viewpoint", "metadata", "interface", "import", "comment",
//  "doc" など)。 type に空白が入ることに注意 (def と usage は空白で区切る)。
export interface SysmlElement {
  type?: string;
  name?: string;
  displayName?: string;
  symbolId?: string;
  range?: { start?: { line: number; character: number }; end?: { line: number; character: number } };
  children?: SysmlElement[];
  attributes?: Record<string, string | number | boolean | null>;
  relationships?: SysmlRelationship[];
}

//  要素のあいだの関係 (extractRelationships の戻り値相当)。 source と target
//  はいずれも要素の name 文字列。 外の型との関係 (typing, specializes) は、
//  target が このモデルの中に出てこない名前のこともある (外のライブラリ)。
export interface SysmlRelationship {
  type: string;                //  "typing" | "specializes" | "connection" | "transition" | "allocation" | "flow" | その他
  source: string;
  target: string;
  sourceId?: string;
  symbolId?: string;
  name?: string;
}

//  言語サーバが activityDiagrams scope で返してくるアクティビティ図の形。
//  各 action def の中で 「first X then Y」 の連鎖を flows に、 start/end や
//  decision ノードを actions/decisions にまとめて返す。
export interface SysmlActivityAction {
  name: string;
  type?: string;               //  "initial" | "final" | "action" | "decision" など
  isDefinition?: boolean;
}
export interface SysmlActivityFlow {
  from: string;
  to: string;
  guard?: string;
}
export interface SysmlActivityDiagram {
  name: string;
  actions: SysmlActivityAction[];
  decisions?: SysmlActivityAction[];
  flows: SysmlActivityFlow[];
}

//  sequenceDiagrams 用。 現状の本モデル群では空で返ることが多い。
export interface SysmlSequenceDiagram {
  name: string;
  lifelines?: { name: string }[];
  messages?: { from: string; to: string; name: string; order?: number }[];
}

export interface SysmlModel {
  version: number;
  elements: SysmlElement[];
  relationships: SysmlRelationship[];
  activityDiagrams?: SysmlActivityDiagram[];
  sequenceDiagrams?: SysmlSequenceDiagram[];
  diagnostics?: unknown[];
  stats?: Record<string, unknown>;
  error?: string;              //  解析が失敗したとき
}

//  SysML v2 の本文かどうかの速い当たり付け。 package と、 def 系の宣言が
//  両方あれば SysML v2 とみなす。 旧 useSysmlDiagram.looksLikeSysml と同じ。
export function looksLikeSysml(text: string): boolean {
  if (!text) return false;
  if (!/^\s*package\s+\w/m.test(text)) return false;
  return /\b(part\s+def|enum\s+def|attribute\s+def|requirement\s+def|action\s+def|state\s+def|item\s+def)\b/.test(
    text,
  );
}

//  SysML v2 のうち 「中身が構造的なモデル」 かどうかの速い当たり付け。
//  2026-10-30 以降は知識ベースが SysML v2 必須だが、 中身は
//  2 種類ある:
//    (a) 構造モデル型: def が複数、 def 間の参照 (part の `: Type` など) や
//        specializes / connection / transition / flow / allocation がある
//        → BDD 図にする価値がある
//    (b) 知見型: 文法は SysML v2 で、 中身はほぼ doc コメント
//        (スライド構成記録、 経緯、 判断、 手順など)。 図にしても意味が薄く、
//        doc が長くてノードからはみ出す。 本文の <pre> で読むのが良い。
//  ここでは本文からヒューリスティックで (a) を判定する。 Web Worker の
//  言語サーバを立ち上げない。
export function looksStructuralSysml(text: string): boolean {
  if (!looksLikeSysml(text)) return false;
  //  doc コメントを除いた素のコードを見る。 /* ... */ と // 行コメントは落とす。
  const code = text
    .replace(/\/\*[\s\S]*?\*\//g, " ")
    .replace(/^\s*\/\/.*$/gm, " ");
  //  def 宣言の数 (package は除く)
  const defs = code.match(
    /\b(part|enum|attribute|action|state|requirement|port|item|use\s+case|view|viewpoint|connection|interface|calc|metadata)\s+def\b/g,
  );
  const defCount = defs ? defs.length : 0;
  //  構造的な関係語の出現
  const hasRel =
    /\b(specializes|subsets|redefines|connect(?:ion)?\b|transition\b|allocates?|flow\s+of|first\s+\w|then\s+\w|include\s+\w|exhibit\s+\w)/.test(
      code,
    );
  //  型参照 (`: Type` 形) の数。 pattern は `: Xxxx` と大文字始まりの識別子だけ
  //  (ScalarValues::Integer のような型も catch)。
  const typeRefMatches = code.match(/:\s*[A-Z][\w:]*/g);
  const typeRefCount = typeRefMatches ? typeRefMatches.length : 0;
  //  2 つ以上の def があって (型参照が 3 以上 || 構造語が出てくる)。
  //  または def が 4 つ以上あればもう構造型とみなす (relationships が
  //  言語サーバ側でだけ見える ケースの保険)。
  return (defCount >= 2 && (typeRefCount >= 3 || hasRel)) || defCount >= 4;
}

//  LSP の JSON-RPC (簡単に使える型)。 大きな依存を増やさないため、
//  vscode-jsonrpc のクラスは使わず、 postMessage の生の形で話す。
type JsonValue = unknown;

interface JsonRpcRequest {
  jsonrpc: "2.0";
  id: number;
  method: string;
  params?: JsonValue;
}

interface JsonRpcNotification {
  jsonrpc: "2.0";
  method: string;
  params?: JsonValue;
}

interface JsonRpcResponse {
  jsonrpc: "2.0";
  id: number;
  result?: JsonValue;
  error?: { code: number; message: string };
}

//  同じタブで 1 本だけ生かし使い回す。 言語サーバの初期化 (標準ライブラリの
//  読み込み) は数秒かかるので、 立て直さない。
let _worker: Worker | null = null;
let _initPromise: Promise<void> | null = null;
let _reqId = 0;
const _pending = new Map<number, (r: JsonRpcResponse) => void>();

function workerUrl(): string {
  //  Nuxt の useRuntimeConfig().app.baseURL は "/" で始まる。
  //  Dockerfile で public/sysml-lsp/ に置いた本体を名指しで指す。
  return "/sysml-lsp/browserServerMain.js";
}

function libraryUrlBase(): string {
  return "/sysml-lsp/sysml.library/";
}

function ensureWorker(): Worker {
  if (_worker) return _worker;
  //  browserServerMain.js は esbuild で IIFE にビルドされていて、 module
  //  ではないので type は classic (指定なし) で起こす。 module 型で起こすと
  //  "Cannot use import.meta outside a module" ではなく、 単に import 文が
  //  無い classic として走らないだけだが、 Chromium の実装差を避けるため
  //  明示的に classic 側にする。
  const w = new Worker(workerUrl(), { name: "sysml-v2-lsp" });
  w.onmessage = (ev: MessageEvent<JsonRpcResponse | JsonRpcNotification>) => {
    const msg = ev.data as any;
    if (msg && typeof msg === "object" && "id" in msg) {
      const cb = _pending.get(msg.id as number);
      if (cb) {
        _pending.delete(msg.id as number);
        cb(msg as JsonRpcResponse);
      }
    }
    //  通知 (notification) はいま使っていないので捨てる。
  };
  w.onerror = (err) => {
    //  Worker が落ちた時は initPromise も要求待ちも全部諦めて、
    //  次の呼び出しで建て直す。
    for (const [, cb] of _pending) {
      cb({
        jsonrpc: "2.0",
        id: -1,
        error: { code: -32000, message: String(err.message || err) },
      });
    }
    _pending.clear();
    _worker = null;
    _initPromise = null;
  };
  _worker = w;
  return w;
}

function request<T = JsonValue>(method: string, params?: JsonValue): Promise<T> {
  const w = ensureWorker();
  const id = ++_reqId;
  const msg: JsonRpcRequest = { jsonrpc: "2.0", id, method, params };
  return new Promise<T>((resolve, reject) => {
    _pending.set(id, (r) => {
      if (r.error) reject(new Error(r.error.message));
      else resolve(r.result as T);
    });
    w.postMessage(msg);
  });
}

function notify(method: string, params?: JsonValue): void {
  const w = ensureWorker();
  const msg: JsonRpcNotification = { jsonrpc: "2.0", method, params };
  w.postMessage(msg);
}

async function ensureInitialized(): Promise<void> {
  if (_initPromise) return _initPromise;
  _initPromise = (async () => {
    //  initialize。 processId は null、 rootUri は / (ブラウザ版はローカル
    //  ファイルを持たない)、 capabilities はほぼ空。 initializationOptions に
    //  標準ライブラリの場所と、 「クライアントが HTTP で取ってくる」 旨を伝える。
    await request("initialize", {
      processId: null,
      clientInfo: { name: "openspoke-frontend", version: "1" },
      rootUri: null,
      workspaceFolders: null,
      capabilities: {
        workspace: { configuration: false, workspaceFolders: false },
        textDocument: {
          synchronization: { didSave: false, willSave: false },
          publishDiagnostics: { relatedInformation: false },
        },
      },
      initializationOptions: {
        //  Nuxt の public 配信から取れる場所を伝える。 サーバ側でここを
        //  見てくれなくても、 ライブラリは sysml/libraryContent で画面が
        //  配る (下の supplyLibrary) 経路に乗る。
        libraryUri: libraryUrlBase(),
      },
    });
    notify("initialized", {});
  })();
  return _initPromise;
}

const LSP_URI = "inmemory://openspoke/current.sysml";

//  本文を 1 回解析して、 要素と関係を返す。 同じ本文でも開き直しで
//  差分同期せず、 丸ごと置き換える (画面 1 回ごとの一発解析しかしない)。
export async function parseSysml(content: string): Promise<SysmlModel> {
  try {
    await ensureInitialized();

    //  前回ぶんがあれば閉じてから開く。 失敗しても止めない。
    try {
      notify("textDocument/didClose", {
        textDocument: { uri: LSP_URI },
      });
    } catch {
      //  初回はまだ開いていないので何も起きない。
    }

    notify("textDocument/didOpen", {
      textDocument: {
        uri: LSP_URI,
        languageId: "sysml",
        version: 1,
        text: content,
      },
    });

    //  sysml/model (daltskin/sysml-v2-lsp 独自)。 6 種類の図 (BDD / State /
    //  Activity / Requirement / IBD / Sequence) すべてを描けるよう、 すべての
    //  scope をもらう。 relationships で state 遷移 / connection / typing、
    //  activityDiagrams で action の flow、 sequenceDiagrams でメッセージ列。
    const model = await request<SysmlModel>("sysml/model", {
      textDocument: { uri: LSP_URI },
      scope: [
        "elements",
        "relationships",
        "activityDiagrams",
        "sequenceDiagrams",
        "resolvedTypes",
        "diagnostics",
      ],
    });
    return {
      version: model?.version ?? 1,
      elements: Array.isArray(model?.elements) ? model!.elements : [],
      relationships: Array.isArray(model?.relationships)
        ? model!.relationships
        : [],
      activityDiagrams: Array.isArray(model?.activityDiagrams)
        ? model!.activityDiagrams
        : [],
      sequenceDiagrams: Array.isArray(model?.sequenceDiagrams)
        ? model!.sequenceDiagrams
        : [],
      diagnostics: model?.diagnostics,
      stats: model?.stats,
    };
  } catch (err: unknown) {
    return {
      version: -1,
      elements: [],
      relationships: [],
      error: err instanceof Error ? err.message : String(err),
    };
  }
}

//  デバッグ用: 言語サーバのキャッシュを捨てる (本文が変わらず再解析
//  したいときのみ)。 今の画面では使わない。
export async function clearSysmlCache(): Promise<void> {
  try {
    await ensureInitialized();
    await request("sysml/clearCache", {});
  } catch {
    //  飲む
  }
}
