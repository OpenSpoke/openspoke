<template>
  <div class="sysml-viz" :class="{ 'sysml-viz--fullscreen': fullscreen }">
    <!--  ツールバーとタブは常に見せる。 材料が無い図を選んだとき、 他のタブに
          すぐ戻れるように (2026-11-07 UX 改善)。 -->
    <div v-if="!busy" class="sysml-viz__toolbar">
      <div v-if="tabs.length > 1" class="sysml-viz__tabs">
        <button
          v-for="t in tabs"
          :key="t.kind"
          class="tab"
          :class="{ on: kind === t.kind }"
          @click="switchKind(t.kind)"
        >{{ t.label }}</button>
      </div>
      <span class="spacer" />
      <span class="muted small">{{ stats }}</span>
      <button class="quiet small" :disabled="!!err" @click="fitNow">全体を見る</button>
      <button class="quiet small" @click="toggleFullscreen">
        {{ fullscreen ? "ふつうの大きさ" : "ひろげる" }}
      </button>
    </div>
    <div v-if="busy" class="muted small">モデルを解析しています。</div>
    <div v-else-if="err" class="note ng" style="margin-top: 6px">{{ err }}</div>
    <div v-show="!busy && !err" ref="hostEl" class="sysml-viz__canvas" :style="canvasStyle" />
  </div>
</template>

<script setup lang="ts">
import {
  parseSysml,
  type SysmlElement,
  type SysmlRelationship,
  type SysmlModel,
} from "~/composables/useSysmlLsp";

//  SysML v2 の 6 標準図 (BDD / State / Activity / Requirement / IBD / Sequence)。
//  言語サーバ (sysml-v2-lsp 0.40.0) が返す情報 + 本文の正規表現で足りないところを
//  補いながら描く。 BDD は HTML コンパートメント、 他は Cytoscape のシェイプで。

//  initialKind: 最初に開く図。 記録コンパイラーが生成した topic は、 記録の種類に
//  合った図を渡される。
interface Props { content: string; height?: number; initialKind?: string; }
const props = withDefaults(defineProps<Props>(), { height: 720, initialKind: "bdd" });

type DiagKind = "bdd" | "state" | "activity" | "requirement" | "ibd" | "sequence";
const KIND_LABEL: Record<DiagKind, string> = {
  bdd: "ブロック (BDD)",
  state: "状態機械",
  activity: "アクティビティ",
  requirement: "要求",
  ibd: "内部構造 (IBD)",
  sequence: "シーケンス",
};

const hostEl = ref<HTMLDivElement | null>(null);
const busy = ref(true);
const err = ref("");
const stats = ref("");
const fullscreen = ref(false);
const DIAG_KINDS: DiagKind[] = ["bdd","state","activity","requirement","ibd","sequence"];
const kind = ref<DiagKind>(
  (DIAG_KINDS as string[]).includes(props.initialKind) ? (props.initialKind as DiagKind) : "bdd",
);
const available = ref<Set<DiagKind>>(new Set(["bdd"]));
const tabs = computed(() =>
  (["bdd","state","activity","requirement","ibd","sequence"] as DiagKind[])
    .filter((k) => available.value.has(k))
    .map((k) => ({ kind: k, label: KIND_LABEL[k] })),
);

let lastModel: SysmlModel | null = null;
let lastContent = "";

const canvasStyle = computed(() => fullscreen.value
  ? { height: "calc(100vh - 64px)", minHeight: "400px", resize: "none" } as const
  : { height: props.height + "px", minHeight: "240px", resize: "vertical" } as const);

function fitNow(): void {
  const el: any = hostEl.value;
  if (el?.__cy) { try { el.__cy.resize(); el.__cy.fit(undefined, 30); } catch {} }
}
function toggleFullscreen(): void { fullscreen.value = !fullscreen.value; nextTick(fitNow); }
let resizeTimer: ReturnType<typeof setTimeout> | null = null;
let ro: ResizeObserver | null = null;
function watchResize(el: HTMLElement): void {
  if (typeof ResizeObserver === "undefined") return;
  ro = new ResizeObserver(() => {
    if (resizeTimer) clearTimeout(resizeTimer);
    resizeTimer = setTimeout(fitNow, 50);
  });
  ro.observe(el);
}

//  共通 ================================================================
function esc(s: string): string {
  return String(s ?? "").replace(/&/g,"&amp;").replace(/</g,"&lt;").replace(/>/g,"&gt;").replace(/"/g,"&quot;");
}
function typeOf(el: SysmlElement): string { return (el.type || "").trim().toLowerCase(); }
function isDefKind(type: string): boolean {
  const t = (type || "").toLowerCase().trim();
  if (t === "package") return true;
  if (t.endsWith(" def")) return true;
  if (t === "def") return true;
  return false;
}
function flattenElements(roots: SysmlElement[]): SysmlElement[] {
  const out: SysmlElement[] = [];
  function visit(e: SysmlElement) { out.push(e); for (const c of e.children || []) visit(c); }
  for (const r of roots) visit(r);
  return out;
}
function stripComments(text: string): string {
  return text.replace(/\/\*[\s\S]*?\*\//g, " ").replace(/^\s*\/\/.*$/gm, " ");
}

//  (1) BDD の builder ==================================================
const NODE_WIDTH = 240;
const LINE_HEIGHT = 16;
const HEADER_HEIGHT = 42;
const COMPARTMENT_LABEL_HEIGHT = 18;
const COMPARTMENT_PADDING = 8;
const NODE_PADDING = 10;

interface DefNode {
  id: string; stereotype: string; name: string; doc: string;
  attributes: string[]; parts: string[]; ports: string[];
  states: string[]; actions: string[]; requirements: string[]; enumValues: string[];
  width: number; height: number; parent?: string; isPackage: boolean;
  typeRefs: string[];
}
function isNoise(type: string): boolean {
  const t = (type || "").toLowerCase().trim();
  return t === "import" || t === "comment" || t === "doc";
}
function slotOf(type: string): keyof DefNode | null {
  const t = (type || "").toLowerCase().trim();
  if (t === "attribute") return "attributes";
  if (t === "enum") return "enumValues";
  if (t === "part") return "parts";
  if (t === "port") return "ports";
  if (t === "state") return "states";
  if (t === "action") return "actions";
  if (t === "requirement") return "requirements";
  if (t === "item" || t === "use case") return "parts";
  if (t === "ref") return "attributes";
  if (t === "entry" || t === "exit" || t === "do") return "states";
  return null;
}
function lineOf(el: SysmlElement): string {
  const name = el.name || el.displayName || "";
  const a = el.attributes || {};
  const type = (a.partType || a.portType || a.flowType || "") as string;
  const mult = (a.multiplicity || "") as string;
  const value = (a.value || "") as string;
  let s = name;
  if (type) s += " : " + type;
  if (mult) s += " [" + mult + "]";
  if (value) s += " = " + value;
  return s;
}
function docOf(el: SysmlElement): string {
  const a = el.attributes || {};
  if (a.documentation) return String(a.documentation);
  for (const c of el.children || []) {
    const t = typeOf(c);
    if (t === "doc" || t === "comment") {
      const n = c.displayName || c.name || "";
      if (n) return n;
    }
  }
  return "";
}
function compartmentHeight(lines: string[]): number {
  if (!lines.length) return 0;
  return COMPARTMENT_LABEL_HEIGHT + lines.length * LINE_HEIGHT + COMPARTMENT_PADDING;
}
function measureHeight(n: DefNode): number {
  let h = HEADER_HEIGHT;
  if (n.doc) h += COMPARTMENT_LABEL_HEIGHT + LINE_HEIGHT + COMPARTMENT_PADDING;
  h += compartmentHeight(n.attributes) + compartmentHeight(n.enumValues)
     + compartmentHeight(n.parts) + compartmentHeight(n.ports)
     + compartmentHeight(n.states) + compartmentHeight(n.actions)
     + compartmentHeight(n.requirements);
  h += NODE_PADDING * 2;
  return Math.max(70, h);
}
function typeRefsOf(el: SysmlElement): string[] {
  const a = el.attributes || {};
  const buf: string[] = [];
  for (const k of ["partType","portType","flowType"]) {
    const v = a[k];
    if (typeof v === "string" && v) for (const n of v.split(",").map((s)=>s.trim()).filter(Boolean)) buf.push(n);
  }
  return buf;
}
function buildBdd(model: SysmlModel): { nodes: any[]; edges: any[] } {
  const nodes: DefNode[] = [];
  const defIdByName = new Map<string, string>();
  let anon = 0;
  const nextId = (el: SysmlElement) => el.symbolId || `anon:${anon++}`;
  function makeNode(el: SysmlElement, parent?: string): DefNode {
    const t = (el.type || "").trim();
    return {
      id: nextId(el), stereotype: t,
      name: el.displayName || el.name || "", doc: docOf(el),
      attributes: [], parts: [], ports: [], states: [], actions: [], requirements: [], enumValues: [],
      width: NODE_WIDTH, height: 0, parent,
      isPackage: t.toLowerCase() === "package", typeRefs: [],
    };
  }
  function register(el: SysmlElement, n: DefNode) {
    if (el.name) defIdByName.set(el.name, n.id);
    if (el.displayName && el.displayName !== el.name) defIdByName.set(el.displayName, n.id);
  }
  function visit(el: SysmlElement, parent?: string) {
    if (isNoise(el.type || "")) return;
    const t = (el.type || "").trim();
    if (!isDefKind(t)) return;
    const n = makeNode(el, parent);
    nodes.push(n);
    register(el, n);
    const children = el.children || [];
    if (n.isPackage) {
      for (const c of children) {
        if (isNoise(c.type || "")) continue;
        if (isDefKind(c.type || "")) visit(c, n.id);
      }
      n.width = 0; n.height = 0;
      return;
    }
    for (const c of children) {
      if (isNoise(c.type || "")) continue;
      if (isDefKind(c.type || "")) { visit(c, parent); continue; }
      const slot = slotOf(c.type || ""); if (!slot) continue;
      (n[slot] as string[]).push(lineOf(c));
      for (const r of typeRefsOf(c)) n.typeRefs.push(r);
    }
    n.height = measureHeight(n);
  }
  for (const el of model.elements) visit(el);

  const edges: any[] = [];
  const seen = new Set<string>();
  let seq = 0;
  const push = (src: string, dst: string, relType: string, label = "") => {
    if (src === dst) return;
    const k = `${relType}|${src}|${dst}`;
    if (seen.has(k)) return;
    seen.add(k);
    edges.push({ data: { id: `e:${seq++}`, source: src, target: dst, relType, label } });
  };
  const keep = new Set(["specializes","connection","transition","flow","allocation"]);
  for (const r of model.relationships) {
    if (!keep.has(r.type)) continue;
    const src = defIdByName.get(r.source); const dst = defIdByName.get(r.target);
    if (!src || !dst) continue;
    push(src, dst, r.type, r.name || (r.type === "specializes" ? "" : r.type));
  }
  for (const n of nodes) {
    if (n.isPackage) continue;
    for (const t of n.typeRefs) {
      const dst = defIdByName.get(t); if (!dst) continue;
      push(n.id, dst, "typing", "");
    }
  }
  const nodeData = nodes.map((n) => ({
    data: { id: n.id, label: n.name, width: n.width, height: n.height, def: n,
            isPackage: n.isPackage, parent: n.parent, kind: "bdd" },
  }));
  return { nodes: nodeData, edges };
}
function labelHtmlBdd(n: DefNode): string {
  const comp = (title: string, lines: string[], marker: string) => {
    if (!lines.length) return "";
    const rows = lines.map((l) => `<div class="row">${marker} ${esc(l)}</div>`).join("");
    return `<div class="compartment"><div class="comp-label">${esc(title)}</div>${rows}</div>`;
  };
  const docBlock = n.doc
    ? `<div class="compartment"><div class="comp-label">Doc</div><div class="row doc">${esc(n.doc)}</div></div>` : "";
  return `
    <div class="sv-node">
      <div class="stereotype">«${esc(n.stereotype)}»</div>
      <div class="name">${esc(n.name || "(無名)")}</div>
      ${docBlock}
      ${comp("Attributes", n.attributes, "◇")}
      ${comp("Values",     n.enumValues, "◆")}
      ${comp("Parts",      n.parts,     "■")}
      ${comp("Ports",      n.ports,     "●")}
      ${comp("States",     n.states,    "▸")}
      ${comp("Actions",    n.actions,   "▶")}
      ${comp("Requirements", n.requirements, "✦")}
    </div>`;
}

//  (2) State Machine builder ===========================================
function buildStateMachine(model: SysmlModel): { nodes: any[]; edges: any[] } {
  const nodes: any[] = [];
  const idByName = new Map<string, string>();
  const flat = flattenElements(model.elements);

  function addState(name: string, kindTag: string, parent?: string, symbolId?: string): string | null {
    if (!name) return null;
    const existing = idByName.get(name);
    if (existing) return existing;
    const id = symbolId || `st:${name}:${nodes.length}`;
    nodes.push({ data: { id, label: name, parent, kind: kindTag } });
    idByName.set(name, id);
    return id;
  }
  function kindOfState(name: string): string {
    const n = (name || "").toLowerCase();
    if (n === "entry" || n === "initial" || n === "start") return "state-initial";
    if (n === "exit" || n === "final" || n === "end") return "state-final";
    return "state";
  }

  for (const el of flat) {
    if (typeOf(el) !== "state def") continue;
    const cid = el.symbolId || `sd:${el.name}:${nodes.length}`;
    nodes.push({ data: { id: cid, label: el.name || "state def", isCompound: true, kind: "state-container" } });
    if (el.name) idByName.set(el.name, cid);
    for (const c of el.children || []) {
      const t = typeOf(c);
      if (t === "state") addState(c.name || "", kindOfState(c.name || ""), cid, c.symbolId);
      else if (t === "entry") addState("entry", "state-initial", cid, c.symbolId);
      else if (t === "exit")  addState("exit",  "state-final",   cid, c.symbolId);
    }
  }
  for (const el of flat) {
    if (typeOf(el) !== "state") continue;
    addState(el.name || "", kindOfState(el.name || ""), undefined, el.symbolId);
  }
  //  transition relationships から未登録の state を補う
  for (const r of model.relationships) {
    if (r.type !== "transition") continue;
    if (r.source && !idByName.has(r.source)) addState(r.source, kindOfState(r.source));
    if (r.target && !idByName.has(r.target)) addState(r.target, kindOfState(r.target));
  }
  const edges: any[] = []; let seq = 0;
  for (const r of model.relationships) {
    if (r.type !== "transition") continue;
    const src = idByName.get(r.source); const dst = idByName.get(r.target);
    if (!src || !dst) continue;
    edges.push({ data: {
      id: `e:${seq++}`, source: src, target: dst,
      relType: "transition", label: r.name || "",
    }});
  }
  return { nodes, edges };
}

//  (3) Activity Diagram builder ========================================
function buildActivity(model: SysmlModel): { nodes: any[]; edges: any[]; note?: string } {
  const nodes: any[] = [];
  const edges: any[] = [];
  let seq = 0;
  const flat = flattenElements(model.elements);
  let note: string | undefined;

  //  言語サーバの activityDiagrams があればそれを描く
  for (const d of model.activityDiagrams || []) {
    const cid = `act:${d.name}`;
    nodes.push({ data: { id: cid, label: d.name || "activity", isCompound: true, kind: "activity-container" } });
    for (const a of (d.actions || [])) {
      const t = (a.type || "action").toLowerCase();
      const aid = `${cid}/${a.name || `anon${seq++}`}`;
      nodes.push({ data: { id: aid, label: a.name || "", parent: cid,
        kind: t === "initial" ? "activity-initial"
             : t === "final"   ? "activity-final"
             : t === "decision" ? "activity-decision"
             : "activity-action" } });
    }
    for (const a of d.decisions || []) {
      const aid = `${cid}/${a.name || `dec${seq++}`}`;
      nodes.push({ data: { id: aid, label: a.name || "", parent: cid, kind: "activity-decision" } });
    }
    for (const f of d.flows || []) {
      edges.push({ data: { id: `e:${seq++}`,
        source: `${cid}/${f.from}`, target: `${cid}/${f.to}`,
        relType: "flow", label: f.guard || "" } });
    }
  }

  //  activityDiagrams が無くても、 action def を枠にして
  //  中に in/out パラメータを展開する (BDD より詳しい表示)。
  //  ただし 「first X then Y」 がモデルに書かれていないので矢印は無し。
  //  その旨を note に残し、 利用者に見せる。
  if (nodes.length === 0) {
    const actionDefs = flat.filter((e) => typeOf(e) === "action def");
    if (actionDefs.length > 0) {
      note = "このモデルは action def に first / then の順序を書いていないため、 アクション間の矢印は描けません。 実行順序は状態機械タブの transition を見てください。";
    }
    for (const el of flat) {
      if (typeOf(el) !== "action def") continue;
      const cid = el.symbolId || `ad:${el.name}:${nodes.length}`;
      nodes.push({ data: { id: cid, label: el.name || "action def", isCompound: true, kind: "activity-container" } });
      const ins: SysmlElement[] = [];
      const outs: SysmlElement[] = [];
      for (const c of el.children || []) {
        const t = typeOf(c);
        if (t !== "ref" && t !== "attribute" && t !== "port") continue;
        //  本文で "in name :" / "out name :" / " name :" を検出
        //  LSP は in/out の区別を返さないので、 名前が id/result なら out、 他は in の仮判定
        const nm = (c.name || "").toLowerCase();
        if (nm === "id" || nm === "result" || nm === "out") outs.push(c); else ins.push(c);
      }
      for (const [idx, c] of ins.entries()) {
        const a = c.attributes || {};
        const type = (a.partType || a.portType || "") as string;
        const aid = `${cid}/in:${c.name || idx}`;
        nodes.push({ data: { id: aid, parent: cid, kind: "activity-in",
          label: (c.name || "") + (type ? " : " + type : "") } });
      }
      for (const [idx, c] of outs.entries()) {
        const a = c.attributes || {};
        const type = (a.partType || a.portType || "") as string;
        const aid = `${cid}/out:${c.name || idx}`;
        nodes.push({ data: { id: aid, parent: cid, kind: "activity-out",
          label: (c.name || "") + (type ? " : " + type : "") } });
      }
    }
  }
  return { nodes, edges, note };
}

//  (4) Requirement builder =============================================
//  node は Cytoscape の素のラベル (改行付き) を使う。 shape は cut-rectangle
//  (SysML の要求記号)。 HTML label は使わない (width/height を自分で持つ必要が
//  なく、 label に合わせて自動で広がる)。
function buildRequirement(model: SysmlModel): { nodes: any[]; edges: any[] } {
  const nodes: any[] = [];
  const idByName = new Map<string, string>();
  const flat = flattenElements(model.elements);
  for (const el of flat) {
    const t = typeOf(el);
    if (t !== "requirement def" && t !== "requirement") continue;
    const id = el.symbolId || `rq:${el.name}:${nodes.length}`;
    const a = el.attributes || {};
    const lines: string[] = [`«${t}»`, el.name || "(無名)"];
    for (const k of ["subject","assume","require","text"]) {
      if (a[k]) lines.push(`${k}: ${String(a[k])}`);
    }
    for (const c of el.children || []) {
      const ct = typeOf(c);
      if (["subject","assume","require","text"].includes(ct)) {
        lines.push(`${ct}: ${c.name || ""}`);
      }
    }
    //  doc の 1 行目を 60 文字で切って足す (長文は BDD で読んでもらう)
    const docLine = docOf(el);
    if (docLine) lines.push(docLine.length > 60 ? docLine.slice(0, 60) + "…" : docLine);
    const label = lines.join("\n");
    nodes.push({ data: {
      id, label,
      kind: t === "requirement def" ? "req-def" : "req-usage",
    } });
    if (el.name) idByName.set(el.name, id);
  }
  const edges: any[] = []; let seq = 0;
  const keep = new Set(["satisfy","verify","derive","refine","specializes","subsets"]);
  for (const r of model.relationships) {
    if (!keep.has(r.type)) continue;
    const src = idByName.get(r.source); const dst = idByName.get(r.target);
    if (!src || !dst) continue;
    edges.push({ data: { id: `e:${seq++}`, source: src, target: dst, relType: r.type, label: r.type } });
  }
  return { nodes, edges };
}

//  (5) IBD builder =====================================================
//  本文の connection def ブロックを正規表現で解析し、 end の名前と参照型を復元。
//  (言語サーバは connection def の children を空で返す。)
interface ParsedConnection {
  name: string;
  ends: { name: string; typeName: string }[];
}
function parseConnectionsFromSource(src: string): ParsedConnection[] {
  const code = stripComments(src);
  const out: ParsedConnection[] = [];
  //  connection def NAME { ... } の中の end NAME : TYPE; を拾う。 { } の対応は
  //  単純な深さカウントで追う (入れ子無し前提、 現実の SysML v2 コードで十分)。
  const re = /connection\s+def\s+(\w+)\s*\{/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(code))) {
    const name = m[1];
    const start = re.lastIndex;
    let depth = 1; let end = -1;
    for (let i = start; i < code.length; i++) {
      if (code[i] === "{") depth++;
      else if (code[i] === "}") { depth--; if (depth === 0) { end = i; break; } }
    }
    if (end < 0) continue;
    const body = code.slice(start, end);
    const ends: { name: string; typeName: string }[] = [];
    const endRe = /end\s+(\w+)\s*:\s*([\w:]+)/g;
    let em: RegExpExecArray | null;
    while ((em = endRe.exec(body))) {
      ends.push({ name: em[1], typeName: em[2] });
    }
    out.push({ name, ends });
  }
  return out;
}
function buildIbd(model: SysmlModel, source: string): { nodes: any[]; edges: any[] } {
  const nodes: any[] = [];
  const idByName = new Map<string, string>();
  const flat = flattenElements(model.elements);

  for (const el of flat) {
    if (typeOf(el) !== "part def") continue;
    const cid = el.symbolId || `pd:${el.name}:${nodes.length}`;
    nodes.push({ data: { id: cid, label: el.name || "part def", isCompound: true, kind: "ibd-container" } });
    if (el.name) idByName.set(el.name, cid);
    for (const c of el.children || []) {
      const t = typeOf(c);
      if (t !== "part" && t !== "port" && t !== "connection") continue;
      const nid = c.symbolId || `${cid}/${c.name || t}:${nodes.length}`;
      const a = c.attributes || {};
      const typeStr = (a.partType || a.portType || "") as string;
      nodes.push({ data: {
        id: nid, parent: cid,
        label: (c.name || "") + (typeStr ? " : " + typeStr : ""),
        kind: t === "port" ? "ibd-port" : t === "connection" ? "ibd-connector" : "ibd-part",
      } });
      if (c.name) idByName.set(c.name, nid);
      if (c.name && el.name) idByName.set(`${el.name}.${c.name}`, nid);
    }
  }

  //  本文から復元した connection def も 2 端の part def を結ぶ辺として描く
  const edges: any[] = []; let seq = 0;
  for (const cd of parseConnectionsFromSource(source)) {
    if (cd.ends.length !== 2) continue;
    const [a, b] = cd.ends;
    const src = idByName.get(a.typeName) || idByName.get(a.name);
    const dst = idByName.get(b.typeName) || idByName.get(b.name);
    if (!src || !dst) continue;
    edges.push({ data: {
      id: `e:${seq++}`, source: src, target: dst,
      relType: "connection", label: cd.name,
    } });
  }
  for (const r of model.relationships) {
    if (r.type !== "connection" && r.type !== "flow") continue;
    const src = idByName.get(r.source); const dst = idByName.get(r.target);
    if (!src || !dst) continue;
    edges.push({ data: {
      id: `e:${seq++}`, source: src, target: dst,
      relType: r.type, label: r.name || "",
    } });
  }
  return { nodes, edges };
}

//  (6) Sequence builder ================================================
function buildSequence(model: SysmlModel): { nodes: any[]; edges: any[] } {
  const nodes: any[] = []; const edges: any[] = []; let seq = 0;
  for (const d of model.sequenceDiagrams || []) {
    for (const ll of d.lifelines || []) {
      nodes.push({ data: { id: `ll:${d.name}:${ll.name}`, label: ll.name, kind: "seq-lifeline" } });
    }
    for (const m of d.messages || []) {
      edges.push({ data: {
        id: `e:${seq++}`,
        source: `ll:${d.name}:${m.from}`,
        target: `ll:${d.name}:${m.to}`,
        relType: "message", label: m.name || "",
      } });
    }
  }
  return { nodes, edges };
}

//  判定: タブは常に 6 種類ぜんぶ出す (隠さない)。
//  材料が無い図を選んだときは、 描画側で 「このモデルには<図>の材料がない」 と
//  はっきり出す。
function detectAvailable(_model: SysmlModel, _source: string): Set<DiagKind> {
  return new Set<DiagKind>(["bdd", "state", "activity", "requirement", "ibd", "sequence"]);
}

//  スタイル & レイアウト ===============================================
function stylesFor(k: DiagKind): any[] {
  const edgeBase = {
    "curve-style": "bezier",
    "width": 1.2,
    "line-color": "#4ec9b0",
    "opacity": 0.8,
    "target-arrow-shape": "triangle",
    "target-arrow-color": "#4ec9b0",
    "arrow-scale": 0.9,
    "label": "data(label)",
    "font-size": 10,
    "color": "#9cdcfe",
    "text-background-color": "#0f1216",
    "text-background-opacity": 0.85,
    "text-background-padding": 2,
  };
  const compoundBase = {
    "background-opacity": 0.06,
    "background-color": "#4ec9b0",
    "border-color": "#4ec9b0",
    "border-width": 1,
    "shape": "round-rectangle",
    "padding": 24,
    "label": "data(label)",
    "color": "#4ec9b0",
    "font-size": 12,
    "text-valign": "top",
    "text-halign": "center",
    "text-margin-y": -6,
  };
  const common: any[] = [
    { selector: "node[?isCompound]", style: compoundBase },
    { selector: "edge", style: edgeBase },
    { selector: "edge[relType='specializes']", style: { "line-style": "dashed", "target-arrow-shape": "triangle-tee" } },
    { selector: "edge[relType='transition']",  style: { "line-color": "#6ab04c", "target-arrow-color": "#6ab04c" } },
    { selector: "edge[relType='connection']",  style: { "line-color": "#d9a441", "target-arrow-color": "#d9a441", "target-arrow-shape": "none" } },
    { selector: "edge[relType='flow']",        style: { "line-color": "#569cd6", "target-arrow-color": "#569cd6" } },
    { selector: "edge[relType='allocation']",  style: { "line-style": "dashed", "line-color": "#c586c0", "target-arrow-color": "#c586c0" } },
    { selector: "edge[relType='satisfy']",     style: { "line-style": "dashed", "line-color": "#c586c0", "target-arrow-color": "#c586c0" } },
    { selector: "edge[relType='verify']",      style: { "line-style": "dashed", "line-color": "#d9a441", "target-arrow-color": "#d9a441" } },
    { selector: "edge[relType='derive']",      style: { "line-style": "dashed" } },
    { selector: "edge[relType='message']",     style: { "line-color": "#569cd6", "target-arrow-color": "#569cd6" } },
  ];
  if (k === "bdd") {
    //  BDD だけ HTML label (compartment) を使うので width/height を data から取る
    return [
      { selector: "node[!isCompound]", style: {
        "shape": "round-rectangle",
        "background-color": "#121820",
        "background-opacity": 0.95,
        "border-color": "#4ec9b0",
        "border-width": 1,
        "border-style": "dashed",
        "width": "data(width)",
        "height": "data(height)",
        "label": "",
      } },
      ...common,
    ];
  }
  const leafBase: any = {
    "label": "data(label)",
    "color": "#d4d4d4",
    "font-size": 11,
    "text-valign": "center",
    "text-halign": "center",
    "text-wrap": "wrap",
    "text-max-width": "160px",
    "padding": 8,
    "background-color": "#121820",
    "border-color": "#4ec9b0",
    "border-width": 1,
    "width": "label",
    "height": "label",
  };
  return [
    ...common,
    //  State
    { selector: "node[kind='state']",         style: { ...leafBase, "shape": "round-rectangle" } },
    { selector: "node[kind='state-initial']", style: { ...leafBase, "shape": "ellipse", "background-color": "#4ec9b0", "color": "#0f1216", "width": 28, "height": 28 } },
    { selector: "node[kind='state-final']",   style: { ...leafBase, "shape": "ellipse", "border-width": 3, "width": 28, "height": 28 } },
    //  Activity
    { selector: "node[kind='activity-action']",   style: { ...leafBase, "shape": "round-rectangle" } },
    { selector: "node[kind='activity-initial']",  style: { ...leafBase, "shape": "ellipse", "background-color": "#4ec9b0", "color": "#0f1216", "width": 24, "height": 24 } },
    { selector: "node[kind='activity-final']",    style: { ...leafBase, "shape": "ellipse", "border-width": 3, "width": 24, "height": 24 } },
    { selector: "node[kind='activity-decision']", style: { ...leafBase, "shape": "diamond" } },
    { selector: "node[kind='activity-in']",       style: { ...leafBase, "shape": "right-rhomboid", "background-color": "#1a3030", "border-color": "#569cd6" } },
    { selector: "node[kind='activity-out']",      style: { ...leafBase, "shape": "left-rhomboid",  "background-color": "#301a30", "border-color": "#d9a441" } },
    //  IBD
    { selector: "node[kind='ibd-part']",      style: { ...leafBase, "shape": "round-rectangle" } },
    { selector: "node[kind='ibd-port']",      style: { ...leafBase, "shape": "rectangle", "background-color": "#d9a441", "border-color": "#d9a441", "width": 14, "height": 14, "label": "" } },
    { selector: "node[kind='ibd-connector']", style: { ...leafBase, "shape": "rectangle", "border-style": "dashed" } },
    //  Requirement
    { selector: "node[kind='req-def']",   style: { ...leafBase, "shape": "cut-rectangle", "border-color": "#c586c0", "color": "#c586c0", "text-max-width": "220px" } },
    { selector: "node[kind='req-usage']", style: { ...leafBase, "shape": "cut-rectangle", "text-max-width": "220px" } },
    //  Sequence
    { selector: "node[kind='seq-lifeline']",  style: { ...leafBase, "shape": "rectangle", "text-valign": "top" } },
  ];
}

function layoutFor(k: DiagKind): any {
  const direction = (k === "state" || k === "activity") ? "DOWN"
                  : (k === "sequence") ? "RIGHT" : "DOWN";
  return {
    name: "elk",
    elk: {
      algorithm: "layered",
      "elk.direction": direction,
      "elk.spacing.nodeNode": 40,
      "elk.layered.spacing.nodeNodeBetweenLayers": 60,
      "elk.padding": "[top=24,left=24,bottom=24,right=24]",
    },
  };
}

//  描画 ================================================================
//  Mermaid 側 (state / activity / sequence / requirement は Mermaid で描く) ====
//  SysML v2 / UML の標準的な見た目を素直に描ける Mermaid を使う。 言語サーバの
//  結果から Mermaid のソースに変換し、 dynamic import で SVG にレンダリング
//  して canvas div にそのまま貼る。 Cytoscape は BDD と IBD のみ。

function mmdEscape(s: string): string {
  //  Mermaid のテキスト中で使えないメタ文字を軽く逃がす
  return String(s ?? "").replace(/["]/g, "'").replace(/[\r\n]+/g, " ");
}
//  名前から Mermaid の id を作る。 日本語の名前は英数字以外がすべて _ になり、
//  同じ長さの名前どうしが同じ id になっていた。 名前ごとに一意な id を貸し出す
//  (2026-11-11)。 同じ名前にはいつも同じ id を返す。
const _mmdIds = new Map<string, string>();
const _mmdUsed = new Set<string>();
function safeId(s: string): string {
  const key = s || "anon";
  const hit = _mmdIds.get(key);
  if (hit) return hit;
  let r = key.replace(/[^A-Za-z0-9_]/g, "_");
  if (/^[0-9]/.test(r)) r = "n_" + r;
  if (r !== key || _mmdUsed.has(r)) {
    r = (r.replace(/_+/g, "_").replace(/^_|_$/g, "").slice(0, 32) || "n") + "_" + _mmdIds.size;
  }
  _mmdIds.set(key, r);
  _mmdUsed.add(r);
  return r;
}

function buildStateMermaid(model: SysmlModel): string {
  //  stateDiagram-v2 (本家 UML)。 [*] が初期/終了。
  const flat = flattenElements(model.elements);
  const stateNames = new Set<string>();
  for (const el of flat) {
    if (typeOf(el) === "state def") {
      for (const c of el.children || []) {
        if (typeOf(c) === "state" && c.name) stateNames.add(c.name);
      }
    } else if (typeOf(el) === "state" && el.name) {
      stateNames.add(el.name);
    }
  }
  const lines: string[] = ["stateDiagram-v2"];
  for (const n of stateNames) lines.push(`    ${safeId(n)} : ${mmdEscape(n)}`);
  //  entry / then の初期遷移 (state def 直下にある "entry" の次に state ある)
  for (const el of flat) {
    if (typeOf(el) !== "state def") continue;
    const children = el.children || [];
    //  entry があれば最初の state を初期状態にする
    const hasEntry = children.some((c) => typeOf(c) === "entry");
    if (hasEntry) {
      //  entry の次に来る state を初期にする (SysML の "entry; then X" 構文)
      let firstState: string | undefined;
      let seenEntry = false;
      for (const c of children) {
        if (typeOf(c) === "entry") { seenEntry = true; continue; }
        if (seenEntry && typeOf(c) === "state" && c.name) { firstState = c.name; break; }
      }
      if (firstState) lines.push(`    [*] --> ${safeId(firstState)}`);
    }
  }
  //  transitions
  for (const r of model.relationships) {
    if (r.type !== "transition") continue;
    const src = safeId(r.source); const dst = safeId(r.target);
    if (!src || !dst) continue;
    const lab = r.name ? ` : ${mmdEscape(r.name)}` : "";
    lines.push(`    ${src} --> ${dst}${lab}`);
  }
  return lines.join("\n");
}

function buildActivityMermaid(model: SysmlModel): string {
  const diags = model.activityDiagrams || [];
  const lines: string[] = ["flowchart TD"];
  if (diags.length > 0) {
    for (const d of diags) {
      const prefix = safeId(d.name) + "_";
      let anon = 0;
      for (const a of d.actions || []) {
        const rawName = a.name || "";
        const id = prefix + safeId(rawName || `anon${anon++}`);
        const t = (a.type || "action").toLowerCase();
        //  Mermaid は空ラベルを受けないので、 名前なしのときはタイプに応じて
        //  それらしい表示に差し替える。
        if (t === "initial") lines.push(`    ${id}(("start"))`);
        else if (t === "final") lines.push(`    ${id}((("end")))`);
        else if (t === "decision") lines.push(`    ${id}{"${mmdEscape(rawName || "?")}"}`);
        else lines.push(`    ${id}["${mmdEscape(rawName || "(action)")}"]`);
      }
      for (const f of d.flows || []) {
        const src = prefix + safeId(f.from || "");
        const dst = prefix + safeId(f.to || "");
        if (!f.from || !f.to) continue;
        const g = f.guard ? `|${mmdEscape(f.guard)}|` : "";
        lines.push(`    ${src} -->${g} ${dst}`);
      }
    }
    return lines.join("\n");
  }
  //  activityDiagrams が空: action def を枠ごとに並べ、 中に in/out を記述
  const flat = flattenElements(model.elements);
  let i = 0;
  for (const el of flat) {
    if (typeOf(el) !== "action def") continue;
    const cid = "sub" + (i++);
    lines.push(`    subgraph ${cid} [${mmdEscape(el.name || "action")}]`);
    const ins: string[] = [];
    const outs: string[] = [];
    for (const c of el.children || []) {
      const t = typeOf(c);
      if (t !== "ref" && t !== "attribute" && t !== "port") continue;
      const a = c.attributes || {};
      const ty = (a.partType || a.portType || "") as string;
      const line = `${c.name || ""}${ty ? " : " + ty : ""}`;
      const nm = (c.name || "").toLowerCase();
      if (nm === "id" || nm === "result" || nm === "out") outs.push(line);
      else ins.push(line);
    }
    if (ins.length) lines.push(`      ${cid}_in["in: ${mmdEscape(ins.join(", "))}"]`);
    if (outs.length) lines.push(`      ${cid}_out["out: ${mmdEscape(outs.join(", "))}"]`);
    //  subgraph は中身が空だと Mermaid が parse 失敗するので placeholder を入れる
    if (!ins.length && !outs.length) {
      lines.push(`      ${cid}_empty["(パラメータなし)"]`);
    }
    lines.push(`    end`);
  }
  return lines.join("\n");
}

function buildSequenceMermaid(model: SysmlModel): string {
  const diags = model.sequenceDiagrams || [];
  if (diags.length === 0) return "";
  const lines: string[] = ["sequenceDiagram"];
  const parts = new Set<string>();
  for (const d of diags) for (const ll of d.lifelines || []) if (ll.name) parts.add(ll.name);
  for (const p of parts) lines.push(`    participant ${safeId(p)} as ${mmdEscape(p)}`);
  for (const d of diags) {
    for (const m of d.messages || []) {
      const src = safeId(m.from); const dst = safeId(m.to);
      if (!src || !dst) continue;
      lines.push(`    ${src}->>${dst}: ${mmdEscape(m.name || "")}`);
    }
  }
  return lines.join("\n");
}

function buildRequirementMermaid(model: SysmlModel): string {
  //  requirementDiagram (Mermaid v10+)
  const flat = flattenElements(model.elements);
  const reqs = flat.filter((e) => typeOf(e).includes("requirement"));
  if (!reqs.length) return "";
  const lines: string[] = ["requirementDiagram"];
  let i = 0;
  const idByName = new Map<string, string>();
  for (const el of reqs) {
    const name = el.name || `req${i++}`;
    const id = safeId(name);
    idByName.set(el.name || "", id);
    const a = el.attributes || {};
    const doc = docOf(el).slice(0, 80);
    const text = mmdEscape((a.text as string) || doc || "(no description)");
    lines.push(`    requirement ${id} {`);
    lines.push(`      id: "${mmdEscape(name)}"`);
    lines.push(`      text: "${text}"`);
    lines.push(`      risk: medium`);
    lines.push(`      verifymethod: test`);
    lines.push(`    }`);
  }
  //  要求を満たす部品 (part の usage) も要素として出す (2026-11-11)。
  //  以前は要求どうしの関係だけで、 部品 → 要求の satisfy は線にならなかった。
  const partNames = new Set<string>(
    flat.filter((e) => typeOf(e) === "part" && e.name).map((e) => e.name as string),
  );
  for (const r of model.relationships) {
    if (r.type !== "satisfy") continue;
    if (!r.source || !partNames.has(r.source) || !idByName.has(r.target)) continue;
    if (idByName.has(r.source)) continue;
    const id = safeId("part:" + r.source);
    idByName.set(r.source, id);
    lines.push(`    element ${id} {`);
    lines.push(`      type: "${mmdEscape(r.source)}"`);
    lines.push(`    }`);
  }
  //  satisfy / verify / derive 関係
  const seenRel = new Set<string>();
  for (const r of model.relationships) {
    if (!(["satisfy","verify","derive","refine"].includes(r.type))) continue;
    const src = idByName.get(r.source); const dst = idByName.get(r.target);
    if (!src || !dst || src === dst) continue;
    const relKey = `${r.type}|${src}|${dst}`;
    if (seenRel.has(relKey)) continue;
    seenRel.add(relKey);
    const verb = r.type === "satisfy" ? "satisfies" : r.type === "verify" ? "verifies" : r.type === "derive" ? "derives" : "refines";
    lines.push(`    ${src} - ${verb} -> ${dst}`);
  }
  return lines.join("\n");
}

async function renderMermaid(src: string): Promise<void> {
  if (!hostEl.value) return;
  const el: any = hostEl.value;
  if (el.__cy) { try { el.__cy.destroy(); } catch {}; delete el.__cy; }
  if (!src.trim()) { el.innerHTML = ""; return; }
  const { default: mermaid } = await import("mermaid");
  mermaid.initialize({
    startOnLoad: false, theme: "dark", securityLevel: "loose",
    themeVariables: {
      primaryColor: "#121820", primaryTextColor: "#d4d4d4", primaryBorderColor: "#4ec9b0",
      lineColor: "#4ec9b0", background: "#0f1216",
      mainBkg: "#121820", secondBkg: "#1a3b3b",
      tertiaryColor: "#1a3b3b",
    },
  });
  try {
    const id = "mmd-" + Math.random().toString(36).slice(2, 10);
    const { svg } = await mermaid.render(id, src);
    el.innerHTML = `<div class="sv-mermaid-wrap" style="overflow:auto;width:100%;height:100%;padding:12px;box-sizing:border-box">${svg}</div>`;
  } catch (e: any) {
    el.innerHTML = `<pre class="log" style="color:#ff6b6b;padding:12px">Mermaid の描画に失敗しました:\n${esc(e?.message || String(e))}\n\n---ソース---\n${esc(src)}</pre>`;
  }
}

async function renderCurrent(): Promise<void> {
  if (!lastModel || !hostEl.value) return;

  //  Mermaid で描く 4 種 (state / activity / sequence / requirement)
  if (kind.value === "state" || kind.value === "activity"
     || kind.value === "sequence" || kind.value === "requirement") {
    let src = "";
    let noteText = "";
    if (kind.value === "state") {
      src = buildStateMermaid(lastModel);
      const sm = buildStateMachine(lastModel);
      if (!sm.nodes.length) { err.value = "このモデルには state def / transition がありません。"; stats.value = ""; return; }
      stats.value = `${KIND_LABEL[kind.value]}: 状態 ${sm.nodes.filter((n: any) => !n.data.isCompound).length} / 遷移 ${sm.edges.length}`;
    } else if (kind.value === "activity") {
      src = buildActivityMermaid(lastModel);
      const flat = flattenElements(lastModel.elements);
      const actCount = flat.filter((e) => typeOf(e) === "action def").length;
      const diagCount = (lastModel.activityDiagrams || []).length;
      if (actCount === 0 && diagCount === 0) { err.value = "このモデルには action def / activityDiagrams がありません。"; stats.value = ""; return; }
      if (diagCount === 0 && actCount > 0) {
        noteText = "  ·  このモデルは action def に first / then の順序を書いていないため、 アクション間の矢印は描けません。 実行順序は状態機械タブを見てください。";
      }
      stats.value = `${KIND_LABEL[kind.value]}: アクション ${actCount} / activityDiagrams ${diagCount}${noteText}`;
    } else if (kind.value === "sequence") {
      src = buildSequenceMermaid(lastModel);
      const diagCount = (lastModel.sequenceDiagrams || []).length;
      if (!src || diagCount === 0) { err.value = "このモデルには sequenceDiagrams (lifelines + messages) がありません。"; stats.value = ""; return; }
      stats.value = `${KIND_LABEL[kind.value]}: sequenceDiagrams ${diagCount}`;
    } else {
      src = buildRequirementMermaid(lastModel);
      const flat = flattenElements(lastModel.elements);
      const reqCount = flat.filter((e) => typeOf(e).includes("requirement")).length;
      if (!src || reqCount === 0) { err.value = "このモデルには requirement def / satisfy 等の関係がありません。"; stats.value = ""; return; }
      stats.value = `${KIND_LABEL[kind.value]}: 要求 ${reqCount}`;
    }
    err.value = "";
    await renderMermaid(src);
    if (!ro && hostEl.value) watchResize(hostEl.value);
    return;
  }

  //  Cytoscape で描く残り (BDD / IBD)
  const [{ default: cytoscape }, { default: cytoscapeElk }, htmlLabelMod] = await Promise.all([
    import("cytoscape"),
    import("cytoscape-elk"),
    import("cytoscape-node-html-label"),
  ]);
  const nodeHtmlLabel = (htmlLabelMod as any).default || (htmlLabelMod as any);
  (cytoscape as any).use(cytoscapeElk);
  (cytoscape as any).use(nodeHtmlLabel);

  let built: { nodes: any[]; edges: any[]; note?: string };
  switch (kind.value) {
    case "ibd":  built = buildIbd(lastModel, lastContent); break;
    case "bdd":
    default:     built = buildBdd(lastModel); break;
  }
  //  以前の innerHTML を消す (Mermaid 側で挿入されていることがある)
  const elHost: any = hostEl.value;
  if (elHost && elHost.innerHTML && !elHost.__cy) elHost.innerHTML = "";
  if (!built.nodes.length) {
    //  材料が無くてもタブは残す (利用者が切り替え続けられるように)。
    //  canvas は空にして、 代わりに err 欄に理由を出す。
    const el2: any = hostEl.value;
    if (el2?.__cy) { try { el2.__cy.destroy(); } catch {}; delete el2.__cy; }
    const whyBy: Record<DiagKind, string> = {
      bdd: "このモデルには定義 (def) がありません。",
      state: "このモデルには state def / transition がありません。",
      activity: "このモデルには action def / activityDiagrams がありません。",
      requirement: "このモデルには requirement def / satisfy 等の関係がありません。",
      ibd: "このモデルには connection / part の内部構造がありません。",
      sequence: "このモデルには sequenceDiagrams (lifelines + messages) がありません。",
    };
    err.value = `${KIND_LABEL[kind.value]} にできる材料がこのモデルにはありません。 (${whyBy[kind.value]})`;
    stats.value = "";
    return;
  }
  const el: any = hostEl.value;
  if (el.__cy) { try { el.__cy.destroy(); } catch {}; delete el.__cy; }
  await nextTick();

  const cy = cytoscape({
    container: hostEl.value,
    elements: built,
    wheelSensitivity: 0.3,
    style: stylesFor(kind.value),
    layout: layoutFor(kind.value) as any,
  });
  el.__cy = cy;

  if (kind.value === "bdd") {
    (cy as any).nodeHtmlLabel([
      { query: "node", halign:"center", valign:"center", halignBox:"center", valignBox:"center",
        tpl: (data: any) => {
          const def = data?.def as DefNode | undefined;
          if (!def || def.isPackage) return "";
          return labelHtmlBdd(def);
        } },
    ]);
  }
  cy.fit(undefined, 30);
  const noteText = built.note ? `  ·  ${built.note}` : "";
  stats.value = `${KIND_LABEL[kind.value]}: 要素 ${built.nodes.length} / 辺 ${built.edges.length}${noteText}`;
  if (!ro && hostEl.value) watchResize(hostEl.value);
}

function switchKind(k: DiagKind): void {
  kind.value = k; err.value = "";
  nextTick(renderCurrent);
}

async function render(): Promise<void> {
  busy.value = true; err.value = ""; stats.value = "";
  if (!props.content) { busy.value = false; return; }
  const model = await parseSysml(props.content);
  if (model.error) { err.value = `解析できません: ${model.error}`; busy.value = false; return; }
  lastModel = model;
  lastContent = props.content;
  available.value = detectAvailable(model, props.content);
  if (!available.value.has(kind.value)) {
    kind.value = (tabs.value[0]?.kind as DiagKind) || "bdd";
  }
  await renderCurrent();
  busy.value = false;
}

watch(() => props.content, render, { immediate: false });
onMounted(render);
onBeforeUnmount(() => {
  if (ro) { try { ro.disconnect(); } catch {}; ro = null; }
  const el: any = hostEl.value;
  if (el && el.__cy) { try { el.__cy.destroy(); } catch {}; delete el.__cy; }
});
</script>

<style>
.sysml-viz { font-family: -apple-system, "Segoe UI", Roboto, "Hiragino Sans", "Noto Sans JP", sans-serif; }
.sysml-viz__toolbar { display: flex; align-items: center; gap: 8px; margin-bottom: 6px; flex-wrap: wrap; }
.sysml-viz__toolbar .spacer { flex: 1; }
.sysml-viz__tabs { display: flex; gap: 4px; flex-wrap: wrap; }
.sysml-viz__tabs .tab {
  padding: 2px 10px; font-size: 12px; background: #0f1216; color: #9cdcfe;
  border: 1px solid #314852; border-radius: 3px; cursor: pointer;
}
.sysml-viz__tabs .tab.on { background: #1a3b3b; color: #4ec9b0; border-color: #4ec9b0; }
.sysml-viz__canvas {
  width: 100%; border: 1px solid #333; border-radius: 4px; background: #0f1216; overflow: hidden;
}
.sysml-viz--fullscreen {
  position: fixed; inset: 0; z-index: 9000; background: #0f1216;
  padding: 12px; box-sizing: border-box; display: flex; flex-direction: column;
}
.sysml-viz--fullscreen .sysml-viz__canvas { flex: 1; border-radius: 0; }

.sv-node {
  width: 220px; padding: 6px 10px; color: #d4d4d4;
  font-size: 12px; line-height: 1.35; text-align: left;
}
.sv-node .stereotype { color: #9cdcfe; font-size: 10px; text-align: center; opacity: 0.85; }
.sv-node .name { color: #4ec9b0; font-weight: 700; font-size: 13px; text-align: center; margin-bottom: 4px; }
.sv-node .compartment { border-top: 1px dashed #314852; padding-top: 4px; margin-top: 4px; }
.sv-node .comp-label { color: #7fb3d5; font-size: 10px; text-transform: uppercase; letter-spacing: 0.04em; margin-bottom: 2px; }
.sv-node .row {
  font-size: 11px; color: #d4d4d4;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.sv-node .row.doc {
  white-space: normal; color: #c0c0c0; font-size: 11px; opacity: 0.9;
  display: -webkit-box; -webkit-line-clamp: 3; -webkit-box-orient: vertical; overflow: hidden;
}
</style>
