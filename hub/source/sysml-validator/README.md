# sysml-validator

OpenSpoke の知識ベースに書く SysML v2 本文を調べる HTTP サービス。

知識ベースに 2026-10-30 以降に記録する知見は本文を SysML v2 のテキスト記法で書く。
kernel の知識ベース書き込み (`backends.py` の `MemgraphHandoffStore.topic_upsert`) が
書き込みの直前にこのサービスを呼び、合格しない本文は書き込まない。
AI が任意に呼ぶ道具ではなく、書き込みの経路に組み込まれた仕組みとして動く。

## 調べるもの

| 部品 | 見るもの |
|---|---|
| 構文チェッカー `sysml2` 0.3.1 | 構文のみ |

参照の解決 (未定義の型、再定義先の誤り、式の中の名前) は調べない。
以前は 2 段目としてバリデーター `mercurio-sysml` 0.86.0 で調べていたが、
`mercurio-sysml` が crates.io から取り下げられて組み立てられなくなったため外した
(2026-12-07。開発元は後継の Intersect に移っている)。

## 口

- `GET /healthz` → `ok`
- `POST /validate` 本文 `{"content": "<SysML v2 テキスト>"}`
  - 返り `{"ok", "syntax": {"ok", "diagnostics": [...]}, "semantic": {...}, "elements", "elapsed_ms", "tools"}`
  - `diagnostics` の各要素は `{"line", "column", "code", "message"}`
  - `semantic` は常に `{"ok": true, "diagnostics": [], "skipped": true}`、`elements` は `null`
    (呼び出し側を変えずに済むよう、返りの形は従来と同じにしてある)
- `POST /parse` → `/validate` と同じ判定に `"ast": null` を加えて返す (互換のために残している)

## 組み立て

`install.sh` の build の段が、クラスターの中で BuildKit を使って組み立てる。

組み立てのたびに `cargo test` で `tests/cases` を流す。`ok_*` は合格、`ng_*` は不合格で
なければならない。1 件でも外れたらイメージを作らない。ただし `ng_unresolved_redef.sysml` と
`ng_unresolved_type.sysml` は参照の解決でしか落とせないので、今は判定に使っていない
(何を調べていないかの記録として残している)。
