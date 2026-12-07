//! 保管役: 断片を 1 つずつ預かる。スポークで動く。
//!
//! 受け付けるのは窓口役の署名付きの依頼だけ。中身は不透明な断片なので、
//! ここが丸ごと読まれても 1 か所分では元の値は戻らない。
//!
//!   GET    /v1/shares               応答: 預かっている識別子と断片の要約
//!                                   (組・時刻・座標・長さ。断片の値は返さない)
//!   PUT    /v1/shares/{id}          本文: ShareSet (JSON)
//!   GET    /v1/shares/{id}          応答: Record (JSON)
//!   DELETE /v1/shares/{id}[?set=..] 組を指定すればその組だけ
//!   GET    /healthz

use crate::sign::{RequestVerifier, H_NONCE, H_SIG, H_TIME};
use crate::store::{valid_id, ShareSet, ShareStore};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde::Deserialize;
use std::sync::Arc;

pub struct Holder {
    pub store: ShareStore,
    pub verifier: RequestVerifier,
}

pub fn router(h: Arc<Holder>) -> Router {
    Router::new()
        .route("/v1/shares", get(list_shares))
        .route(
            "/v1/shares/:id",
            get(get_share).put(put_share).delete(delete_share),
        )
        .route("/healthz", get(|| async { "ok" }))
        .with_state(h)
}

fn check(
    h: &Holder,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), Response> {
    let pq = uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or_else(|| uri.path());
    let hv = |n: &str| headers.get(n).and_then(|v| v.to_str().ok());
    h.verifier
        .verify(method.as_str(), pq, hv(H_TIME), hv(H_NONCE), hv(H_SIG), body)
        .map_err(|m| {
            tracing::warn!(reason = m, method = %method, "rejected request");
            (StatusCode::UNAUTHORIZED, m).into_response()
        })
}

fn internal<E: std::fmt::Display>(err: E) -> Response {
    tracing::error!(error = %err, "store error");
    (StatusCode::INTERNAL_SERVER_ERROR, "store error").into_response()
}

async fn list_shares(
    State(h): State<Arc<Holder>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check(&h, &method, &uri, &headers, b"") {
        return r;
    }
    let st = h.store.clone();
    match tokio::task::spawn_blocking(move || st.list()).await {
        Ok(Ok(rows)) => {
            let items: Vec<serde_json::Value> = rows
                .into_iter()
                .map(|(id, sets)| serde_json::json!({ "id": id, "sets": sets }))
                .collect();
            Json(serde_json::json!({ "items": items })).into_response()
        }
        Ok(Err(e)) => internal(e),
        Err(e) => internal(e),
    }
}

async fn get_share(
    State(h): State<Arc<Holder>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(r) = check(&h, &method, &uri, &headers, b"") {
        return r;
    }
    if !valid_id(&id) {
        return (StatusCode::BAD_REQUEST, "bad id").into_response();
    }
    let st = h.store.clone();
    match tokio::task::spawn_blocking(move || st.get(&id)).await {
        Ok(Ok(Some(rec))) => Json(rec).into_response(),
        Ok(Ok(None)) => StatusCode::NOT_FOUND.into_response(),
        Ok(Err(e)) => internal(e),
        Err(e) => internal(e),
    }
}

async fn put_share(
    State(h): State<Arc<Holder>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    if let Err(r) = check(&h, &method, &uri, &headers, &body) {
        return r;
    }
    if !valid_id(&id) {
        return (StatusCode::BAD_REQUEST, "bad id").into_response();
    }
    let share: ShareSet = match serde_json::from_slice(&body) {
        Ok(s) => s,
        Err(_) => return (StatusCode::BAD_REQUEST, "bad body").into_response(),
    };
    let set_ok = share.set.len() == 16 && share.set.bytes().all(|b| b.is_ascii_hexdigit());
    if !set_ok || share.x == 0 || share.x == 255 || B64.decode(&share.y).is_err() {
        return (StatusCode::BAD_REQUEST, "bad share").into_response();
    }
    let st = h.store.clone();
    match tokio::task::spawn_blocking(move || st.put(&id, share)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => internal(e),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
struct DeleteQuery {
    set: Option<String>,
}

async fn delete_share(
    State(h): State<Arc<Holder>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<DeleteQuery>,
) -> Response {
    if let Err(r) = check(&h, &method, &uri, &headers, b"") {
        return r;
    }
    if !valid_id(&id) {
        return (StatusCode::BAD_REQUEST, "bad id").into_response();
    }
    let st = h.store.clone();
    match tokio::task::spawn_blocking(move || st.delete(&id, q.set.as_deref())).await {
        Ok(Ok(_)) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => internal(e),
        Err(e) => internal(e),
    }
}
