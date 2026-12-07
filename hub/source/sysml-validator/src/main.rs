//! sysml-validator: OpenSpoke の知識ベースに書く SysML v2 本文を調べる HTTP サービス。
//!
//! 構文チェッカー sysml2 (tree-sitter による構文解析) で調べる。
//!
//! 以前は 2 段目としてバリデーター mercurio-sysml (型・再定義先・式中の名前の解決) も
//! 使っていたが、mercurio-sysml は crates.io から取り下げられて組み立てられなくなった
//! (2026-12-07 確認、開発元は後継の Intersect に移行)。そのため今は構文だけを調べ、
//! 参照の解決 (未定義の型や再定義先の誤り) は調べない。
//! 返りの形は従来と同じにしてあり、"semantic" は常に合格 (skipped: true) を返す。
//!
//! 口:
//!   GET  /healthz   → 200 "ok"
//!   POST /validate  → 本文 {"content": "<SysML v2 テキスト>"}
//!                     返り {"ok", "syntax": {...}, "semantic": {...}, "elements", "elapsed_ms", "tools"}
//!   POST /parse     → /validate と同じ判定に "ast": null を加えて返す (互換のために残す)。
//!
//! kernel の知識ベース書き込み (backends.py の topic_upsert) から呼ばれる。
//! AI が任意に呼ぶものではなく、書き込みの経路に組み込まれた仕組みとして使う。

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::time::Instant;
use tiny_http::{Header, Method, Response, Server};

const SYSML2_VERSION: &str = "0.3.1";
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct ValidateRequest {
    content: String,
}

#[derive(Serialize)]
struct Diagnostic {
    line: usize,
    column: usize,
    code: String,
    message: String,
}

#[derive(Serialize)]
struct StageResult {
    ok: bool,
    diagnostics: Vec<Diagnostic>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    skipped: bool,
}

#[derive(Serialize)]
struct ValidateResponse {
    ok: bool,
    syntax: StageResult,
    semantic: StageResult,
    elements: Option<usize>,
    elapsed_ms: u128,
    tools: serde_json::Value,
}

#[derive(Serialize)]
struct ParseResponse {
    ok: bool,
    syntax: StageResult,
    semantic: StageResult,
    elements: Option<usize>,
    ast: Option<serde_json::Value>,
    elapsed_ms: u128,
    tools: serde_json::Value,
}

fn tools() -> serde_json::Value {
    serde_json::json!({
        "syntax_checker": {"name": "sysml2", "version": SYSML2_VERSION},
        "validator": null,
    })
}

/// 構文チェッカー。sysml2 はファイル経路を受け取るので、一時ディレクトリーに書いて渡す。
fn check_syntax(content: &str) -> StageResult {
    let dir = match tempfile::tempdir() {
        Ok(d) => d,
        Err(e) => return internal_error("syntax.io", format!("一時ディレクトリーを作れない: {e}")),
    };
    let path = dir.path().join("topic.sysml");
    if let Err(e) = std::fs::File::create(&path).and_then(|mut f| f.write_all(content.as_bytes())) {
        return internal_error("syntax.io", format!("一時ファイルに書けない: {e}"));
    }
    match sysml::check_paths(&[path]) {
        Ok(report) => {
            let diagnostics: Vec<Diagnostic> = report
                .files
                .into_iter()
                .flat_map(|f| f.diagnostics)
                .map(|d| Diagnostic {
                    line: d.span.start_line,
                    column: d.span.start_column,
                    code: d.code,
                    message: d.message,
                })
                .collect();
            StageResult { ok: report.valid && diagnostics.is_empty(), diagnostics, skipped: false }
        }
        Err(e) => internal_error("syntax.error", e.to_string()),
    }
}

/// 参照の解決を調べる段。今は調べる部品が無いので、常に合格 (skipped) を返す。
fn semantic_skipped() -> StageResult {
    StageResult { ok: true, diagnostics: vec![], skipped: true }
}

fn internal_error(code: &str, message: String) -> StageResult {
    StageResult {
        ok: false,
        diagnostics: vec![Diagnostic { line: 0, column: 0, code: code.into(), message }],
        skipped: false,
    }
}

fn json_response(status: u16, body: &impl Serialize) -> Response<std::io::Cursor<Vec<u8>>> {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    Response::from_data(bytes)
        .with_status_code(status)
        .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json; charset=utf-8"[..]).unwrap())
}

/// 本文を読み、JSON の {"content": ...} として解釈する。
fn read_body(req: &mut tiny_http::Request) -> Result<ValidateRequest, String> {
    let mut raw = Vec::new();
    match req.as_reader().take(MAX_BODY_BYTES as u64 + 1).read_to_end(&mut raw) {
        Err(e) => Err(format!("本文を読めない: {e}")),
        Ok(_) if raw.len() > MAX_BODY_BYTES => Err(format!("本文が大きすぎる (上限 {MAX_BODY_BYTES} バイト)")),
        Ok(_) => serde_json::from_slice(&raw).map_err(|e| format!("JSON として読めない: {e}")),
    }
}

fn main() {
    let addr = std::env::var("LISTEN_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let server = Server::http(&addr).expect("待ち受けに失敗");
    eprintln!("[sysml-validator] listening on {addr} (sysml2 {SYSML2_VERSION}, 参照の解決は調べない)");

    for mut req in server.incoming_requests() {
        let path = req.url().split('?').next().unwrap_or("").to_string();
        let is_parse = match (req.method(), path.as_str()) {
            (Method::Get, "/healthz") => {
                let _ = req.respond(Response::from_string("ok").with_status_code(200));
                continue;
            }
            (Method::Post, "/validate") => false,
            (Method::Post, "/parse") => true,
            _ => {
                let _ = req.respond(Response::from_string("not found").with_status_code(404));
                continue;
            }
        };

        let started = Instant::now();
        let body = match read_body(&mut req) {
            Ok(b) => b,
            Err(msg) => {
                let _ = req.respond(json_response(400, &serde_json::json!({"ok": false, "error": msg})));
                continue;
            }
        };
        let syntax = check_syntax(&body.content);
        let semantic = semantic_skipped();
        let ok = syntax.ok && semantic.ok;
        eprintln!(
            "[sysml-validator] {} ok={} bytes={} ms={}",
            if is_parse { "parse" } else { "validate" },
            ok,
            body.content.len(),
            started.elapsed().as_millis()
        );
        let _ = if is_parse {
            req.respond(json_response(
                200,
                &ParseResponse {
                    ok,
                    syntax,
                    semantic,
                    elements: None,
                    ast: None,
                    elapsed_ms: started.elapsed().as_millis(),
                    tools: tools(),
                },
            ))
        } else {
            req.respond(json_response(
                200,
                &ValidateResponse {
                    ok,
                    syntax,
                    semantic,
                    elements: None,
                    elapsed_ms: started.elapsed().as_millis(),
                    tools: tools(),
                },
            ))
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 参照の解決でしか落とせない試験材料。構文チェッカーだけでは落とせないので、
    /// 今は判定に使わない (ファイルは、何を調べていないかの記録として残す)。
    const SEMANTIC_ONLY: &[&str] = &["ng_unresolved_redef.sysml", "ng_unresolved_type.sysml"];

    /// tests/cases の ok_* は合格し、ng_* (SEMANTIC_ONLY を除く) は落ちること。
    /// ng_* が 1 件でも通ったら、仕組みとして役に立たないのでイメージを作らせない。
    #[test]
    fn cases() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cases");
        let mut seen = (0, 0);
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if SEMANTIC_ONLY.contains(&name.as_str()) {
                continue;
            }
            let content = std::fs::read_to_string(&path).unwrap();
            let ok = check_syntax(&content).ok;
            if name.starts_with("ok_") {
                assert!(ok, "{name} は合格するはず");
                seen.0 += 1;
            } else if name.starts_with("ng_") {
                assert!(!ok, "{name} は落ちるはず");
                seen.1 += 1;
            }
        }
        assert!(seen.0 >= 3 && seen.1 >= 3, "試験の材料が足りない: {seen:?}");
    }
}
