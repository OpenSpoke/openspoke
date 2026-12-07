//! 窓口役: ハブで動く。値を断片に分けて配り、集めて戻す。
//!
//! 用途 (namespace) と名前 (key) の組で、任意のバイト列を出し入れする。
//! 用途は限らない (トークン、パスワード、個人情報、鍵、設定 ...)。
//!
//!   PUT    /v1/secrets/{namespace}/{key...}   本文 = 値 (任意のバイト列)
//!   GET    /v1/secrets/{namespace}/{key...}   応答 = 値
//!   DELETE /v1/secrets/{namespace}/{key...}
//!   GET    /v1/inventory                       点検 (値は返さない。下を参照)
//!   GET    /v1/public-key                      保管役に設定する公開鍵
//!   GET    /healthz
//!
//! 断片の 1 つ目 (x=1) は窓口役が自分で保管し、残りは保管役に預ける。
//! 書き込みは全員に届いたときだけ成功、途中で失敗したら新しい組を消して
//! 1 つ前の値に戻す。読み出しは全員に並行して問い合わせ、最新の組が
//! しきい値の数だけ揃った時点で戻す (待つのは速いほうから数えた分だけ)。
//!
//! 点検 (/v1/inventory) は、本当に分散して保管されているかを確かめるための口。
//! 認可規則の inspect を持つ主体だけが呼べる。返すのは次のものだけで、
//! 値そのものも断片そのものも返さない。
//!   - 項目ごとの用途と名前 (名前の台帳に載っているもの。載っていなければ識別子だけ)
//!   - 保管先ごとの断片の有無・座標・長さ・時刻・照合用の印
//!     (印は断片のハッシュ。毎回変わる乱数を混ぜるので、表示をまたいだ照合や
//!      総当たりには使えない。同じ表示の中で断片どうしが違うことを見るためのもの)
//!   - 点検結果 (合否だけ): 断片が復元に要る数だけ揃っているか、座標が重ならないか、
//!     断片どうしが違うか、どの組み合わせで戻しても同じ値になるか、
//!     しきい値未満の断片が値と一致しないか。
//!     戻した値は窓口役の中で比べたらすぐ消す。

use crate::auth::{Authn, Op, PolicyHolder};
use crate::shamir;
use crate::sign::RequestSigner;
use crate::store::{valid_id, Name, Record, ShareSet, ShareStore};
use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use futures::stream::{FuturesUnordered, StreamExt};
use rand::RngCore;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct Front {
    pub local: ShareStore,
    pub remotes: Vec<String>,
    /// 保管先の表示名。0 番目が窓口役自身、以降が remotes と同じ順
    pub holder_names: Vec<String>,
    pub k: u8,
    pub signer: RequestSigner,
    pub http: reqwest::Client,
    pub timeout: Duration,
    pub max_bytes: usize,
    pub authn: Authn,
    pub policy: Arc<PolicyHolder>,
}

pub fn router(f: Arc<Front>) -> Router {
    let limit = f.max_bytes;
    Router::new()
        .route(
            "/v1/secrets/:ns/*key",
            get(get_secret).put(put_secret).delete(delete_secret),
        )
        .route("/v1/inventory", get(inventory))
        .route("/v1/public-key", get(public_key))
        .route("/healthz", get(|| async { "ok" }))
        .layer(DefaultBodyLimit::max(limit))
        .with_state(f)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn valid_namespace(ns: &str) -> bool {
    !ns.is_empty()
        && ns.len() <= 64
        && ns
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-'))
}

fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 1024 && !key.chars().any(|c| c.is_control())
}

/// 保管役に渡す識別子。用途と名前は保管役に見せない。
/// 署名鍵とは独立させる (鍵を作り直しても断片に届くように)。
fn share_id(ns: &str, key: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"openspoke-secret-share/id/v1\0");
    h.update(ns.as_bytes());
    h.update([0u8]);
    h.update(key.as_bytes());
    hex::encode(h.finalize())
}

fn err(status: StatusCode, msg: &'static str) -> Response {
    (status, msg).into_response()
}

/// 消してから手放す (戻した値や断片をメモリーに残さないため)
fn wipe(v: &mut [u8]) {
    for b in v.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

/// 照合用の印: 表示ごとの乱数と断片のハッシュ (先頭 6 バイト)
fn mark(salt: &[u8], y: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(salt);
    h.update(y);
    hex::encode(&h.finalize()[..6])
}

/// 0..n から k 個を選ぶ組み合わせ (添字)
fn choose(n: usize, k: usize) -> Vec<Vec<usize>> {
    fn rec(n: usize, k: usize, start: usize, cur: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
        if cur.len() == k {
            out.push(cur.clone());
            return;
        }
        for i in start..n {
            cur.push(i);
            rec(n, k, i + 1, cur, out);
            cur.pop();
        }
    }
    let mut out = vec![];
    if k <= n {
        rec(n, k, 0, &mut vec![], &mut out);
    }
    out
}

/// 点検結果。合否だけで、値に関わるものは入れない
#[derive(Serialize, Default, Debug, PartialEq)]
struct Checks {
    /// 最新の組の断片が、復元に要る数以上そろっている
    enough: bool,
    /// 断片の座標が重なっていない
    distinct_x: bool,
    /// 断片どうしがすべて違う
    shares_differ: bool,
    /// しきい値の数を選ぶどの組み合わせで戻しても同じ値になる
    combos_agree: bool,
    /// 試した組み合わせの数
    combos_checked: usize,
    /// しきい値未満の断片 (2-of-3 なら断片 1 つ) が、戻した値と一致しない
    below_threshold_hidden: bool,
}

fn check_shares(pts: &[(u8, Vec<u8>)], k: usize) -> Checks {
    let enough = pts.len() >= k;
    let distinct_x = {
        let mut xs: Vec<u8> = pts.iter().map(|p| p.0).collect();
        xs.sort_unstable();
        xs.dedup();
        xs.len() == pts.len()
    };
    let shares_differ =
        (0..pts.len()).all(|i| (i + 1..pts.len()).all(|j| pts[i].1 != pts[j].1));
    let mut c = Checks { enough, distinct_x, shares_differ, ..Default::default() };
    if !enough || !distinct_x || k < 2 {
        return c;
    }

    let mut restored: Option<Vec<u8>> = None;
    let mut agree = true;
    for combo in choose(pts.len(), k) {
        let use_pts: Vec<(u8, &[u8])> =
            combo.iter().map(|&i| (pts[i].0, pts[i].1.as_slice())).collect();
        match shamir::combine(&use_pts) {
            Ok(mut v) => {
                c.combos_checked += 1;
                if restored.is_none() {
                    restored = Some(v);
                } else {
                    if restored.as_ref() != Some(&v) {
                        agree = false;
                    }
                    wipe(&mut v);
                }
            }
            Err(_) => agree = false,
        }
    }
    c.combos_agree = agree && c.combos_checked > 0;

    if let Some(mut value) = restored {
        c.below_threshold_hidden = choose(pts.len(), k - 1).iter().all(|combo| {
            if combo.len() == 1 {
                return pts[combo[0]].1 != value;
            }
            let use_pts: Vec<(u8, &[u8])> =
                combo.iter().map(|&i| (pts[i].0, pts[i].1.as_slice())).collect();
            match shamir::combine(&use_pts) {
                Ok(mut v) => {
                    let differs = v != value;
                    wipe(&mut v);
                    differs
                }
                Err(_) => true,
            }
        });
        wipe(&mut value);
    }
    c
}

fn sort_key(v: &serde_json::Value) -> (String, String, String) {
    (
        v["namespace"].as_str().unwrap_or("\u{ffff}").to_string(),
        v["key"].as_str().unwrap_or("").to_string(),
        v["id"].as_str().unwrap_or("").to_string(),
    )
}

impl Front {
    fn n(&self) -> usize {
        1 + self.remotes.len()
    }

    fn holder_name(&self, idx: usize) -> String {
        self.holder_names
            .get(idx)
            .cloned()
            .unwrap_or_else(|| format!("holder{}", idx + 1))
    }

    async fn principal_of(&self, headers: &HeaderMap) -> Result<String, Response> {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "bearer token required"))?;
        self.authn.principal(bearer).await.map_err(|m| {
            tracing::warn!(target: "audit", reason = m, "authentication failed");
            err(StatusCode::UNAUTHORIZED, "authentication failed")
        })
    }

    async fn authorize(&self, headers: &HeaderMap, ns: &str, op: Op) -> Result<String, Response> {
        let principal = self.principal_of(headers).await?;
        if !self.policy.get().allows(&principal, ns, op) {
            tracing::warn!(target: "audit", principal = %principal, ns = ns, op = ?op, "denied");
            return Err(err(StatusCode::FORBIDDEN, "forbidden"));
        }
        Ok(principal)
    }

    /// 名前の台帳に載せる (まだ載っていなければ)。失敗しても本来の処理は止めない
    fn remember(&self, id: &str, ns: &str, key: &str) {
        let st = self.local.clone();
        let id = id.to_string();
        let name = Name { ns: ns.to_string(), key: key.to_string(), t: now_ms() };
        tokio::task::spawn_blocking(move || {
            if matches!(st.name_known(&id), Ok(true)) {
                return;
            }
            if let Err(e) = st.name_put(&id, &name) {
                tracing::warn!(error = %e, "name ledger write failed");
            }
        });
    }

    fn forget(&self, id: &str) {
        let st = self.local.clone();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = st.name_delete(&id) {
                tracing::warn!(error = %e, "name ledger delete failed");
            }
        });
    }

    async fn remote(
        &self,
        base: &str,
        method: reqwest::Method,
        path: String,
        body: Vec<u8>,
    ) -> Result<reqwest::Response, String> {
        let hdrs = self.signer.headers(method.as_str(), &path, &body);
        let mut rb = self
            .http
            .request(method, format!("{base}{path}"))
            .timeout(self.timeout);
        for (k, v) in hdrs {
            rb = rb.header(k, v);
        }
        if !body.is_empty() {
            rb = rb.header(header::CONTENT_TYPE, "application/json").body(body);
        }
        rb.send().await.map_err(|e| e.to_string())
    }

    async fn holder_put(&self, idx: usize, id: &str, s: ShareSet) -> Result<(), String> {
        if idx == 0 {
            let st = self.local.clone();
            let id = id.to_string();
            return tokio::task::spawn_blocking(move || st.put(&id, s))
                .await
                .map_err(|e| e.to_string())?;
        }
        let body = serde_json::to_vec(&s).map_err(|e| e.to_string())?;
        let r = self
            .remote(&self.remotes[idx - 1], reqwest::Method::PUT, format!("/v1/shares/{id}"), body)
            .await?;
        if r.status().is_success() {
            Ok(())
        } else {
            Err(format!("http {}", r.status().as_u16()))
        }
    }

    async fn holder_get(&self, idx: usize, id: &str) -> Result<Option<Record>, String> {
        if idx == 0 {
            let st = self.local.clone();
            let id = id.to_string();
            return tokio::task::spawn_blocking(move || st.get(&id))
                .await
                .map_err(|e| e.to_string())?;
        }
        let r = self
            .remote(&self.remotes[idx - 1], reqwest::Method::GET, format!("/v1/shares/{id}"), vec![])
            .await?;
        match r.status() {
            s if s == reqwest::StatusCode::NOT_FOUND => Ok(None),
            s if s.is_success() => r.json::<Record>().await.map(Some).map_err(|e| e.to_string()),
            s => Err(format!("http {}", s.as_u16())),
        }
    }

    /// 保管先が預かっている識別子の一覧
    async fn holder_list(&self, idx: usize) -> Result<Vec<String>, String> {
        if idx == 0 {
            let st = self.local.clone();
            return tokio::task::spawn_blocking(move || {
                st.list().map(|rows| rows.into_iter().map(|(id, _)| id).collect())
            })
            .await
            .map_err(|e| e.to_string())?;
        }
        let r = self
            .remote(&self.remotes[idx - 1], reqwest::Method::GET, "/v1/shares".to_string(), vec![])
            .await?;
        if !r.status().is_success() {
            return Err(format!("http {}", r.status().as_u16()));
        }
        let v: serde_json::Value = r.json().await.map_err(|e| e.to_string())?;
        Ok(v["items"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x["id"].as_str())
                    .filter(|s| valid_id(s))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn holder_delete(&self, idx: usize, id: &str, set: Option<&str>) -> Result<(), String> {
        if idx == 0 {
            let st = self.local.clone();
            let id = id.to_string();
            let set = set.map(str::to_string);
            return tokio::task::spawn_blocking(move || st.delete(&id, set.as_deref()).map(|_| ()))
                .await
                .map_err(|e| e.to_string())?;
        }
        let path = match set {
            Some(s) => format!("/v1/shares/{id}?set={s}"),
            None => format!("/v1/shares/{id}"),
        };
        let r = self
            .remote(&self.remotes[idx - 1], reqwest::Method::DELETE, path, vec![])
            .await?;
        if r.status().is_success() {
            Ok(())
        } else {
            Err(format!("http {}", r.status().as_u16()))
        }
    }

    pub async fn write(&self, id: &str, value: &[u8]) -> Result<(), String> {
        let n = self.n();
        let shares = shamir::split(value, n as u8, self.k, &mut |b| {
            rand::rngs::OsRng.fill_bytes(b)
        })
        .map_err(|e| e.to_string())?;
        let mut sb = [0u8; 8];
        rand::rngs::OsRng.fill_bytes(&mut sb);
        let set = hex::encode(sb);
        let t = now_ms();

        let results = futures::future::join_all(shares.into_iter().enumerate().map(|(i, y)| {
            let s = ShareSet { set: set.clone(), t, x: (i + 1) as u8, y: B64.encode(&y) };
            async move { (i, self.holder_put(i, id, s).await) }
        }))
        .await;

        let failed: Vec<String> = results
            .iter()
            .filter_map(|(i, r)| r.as_ref().err().map(|e| format!("holder{}: {e}", i + 1)))
            .collect();
        if failed.is_empty() {
            return Ok(());
        }
        // 届いた所から新しい組を消し、1 つ前の値に戻す
        let ok: Vec<usize> = results.iter().filter(|(_, r)| r.is_ok()).map(|(i, _)| *i).collect();
        futures::future::join_all(ok.iter().map(|&i| self.holder_delete(i, id, Some(&set)))).await;
        Err(failed.join(", "))
    }

    /// Ok(None) は「無い」、Err は「揃わない (保管役に届かない)」
    pub async fn read(&self, id: &str) -> Result<Option<Vec<u8>>, String> {
        let k = self.k as usize;
        let mut pending = FuturesUnordered::new();
        for i in 0..self.n() {
            pending.push(async move { (i, self.holder_get(i, id).await) });
        }
        let mut sets: HashMap<String, (i64, Vec<(u8, Vec<u8>)>)> = HashMap::new();
        let mut newest = i64::MIN;
        let mut errors: Vec<String> = vec![];

        while let Some((i, res)) = pending.next().await {
            match res {
                Ok(Some(rec)) => {
                    for s in rec.sets {
                        let Ok(y) = B64.decode(&s.y) else { continue };
                        let e = sets.entry(s.set).or_insert((s.t, vec![]));
                        if !e.1.iter().any(|(x, _)| *x == s.x) {
                            e.1.push((s.x, y));
                        }
                        newest = newest.max(s.t);
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    tracing::warn!(holder = i + 1, error = %e, "holder unavailable");
                    errors.push(e);
                }
            }
            // 今見えている最新の組が揃えば、残りを待たずに戻す
            if let Some((_, pts)) = sets.values().find(|(t, p)| *t == newest && p.len() >= k) {
                return Self::combine(pts, k).map(Some);
            }
        }
        // 全員の答えが出た: しきい値に届く組のうち最新を使う
        match sets.values().filter(|(_, p)| p.len() >= k).max_by_key(|(t, _)| *t) {
            Some((_, pts)) => Self::combine(pts, k).map(Some),
            None if errors.is_empty() => Ok(None),
            None => Err(format!("not enough holders: {}", errors.len())),
        }
    }

    fn combine(pts: &[(u8, Vec<u8>)], k: usize) -> Result<Vec<u8>, String> {
        let use_pts: Vec<(u8, &[u8])> = pts.iter().take(k).map(|(x, y)| (*x, y.as_slice())).collect();
        shamir::combine(&use_pts).map_err(|e| e.to_string())
    }

    /// 消せなかった保管役がしきい値未満なら、もう戻せないので成功とみなす
    pub async fn delete(&self, id: &str) -> Result<(), String> {
        let results =
            futures::future::join_all((0..self.n()).map(|i| self.holder_delete(i, id, None))).await;
        let failed: Vec<String> = results
            .iter()
            .enumerate()
            .filter_map(|(i, r)| r.as_ref().err().map(|e| format!("holder{}: {e}", i + 1)))
            .collect();
        if failed.len() < self.k as usize {
            if !failed.is_empty() {
                tracing::warn!(failed = %failed.join(", "), "delete partially failed (unrecoverable anyway)");
            }
            Ok(())
        } else {
            Err(failed.join(", "))
        }
    }

    /// 1 項目の点検。保管先ごとの断片の様子と、合否だけを返す
    async fn inspect_one(&self, id: &str, salt: &[u8], name: Option<&Name>) -> serde_json::Value {
        let recs = futures::future::join_all((0..self.n()).map(|i| self.holder_get(i, id))).await;

        // 全保管先を通して最新の組
        let mut newest: Option<(i64, String)> = None;
        for r in &recs {
            if let Ok(Some(rec)) = r {
                for s in &rec.sets {
                    if newest.as_ref().map_or(true, |(t, _)| s.t > *t) {
                        newest = Some((s.t, s.set.clone()));
                    }
                }
            }
        }

        let mut pts: Vec<(u8, Vec<u8>)> = vec![];
        let mut shares = vec![];
        for (i, r) in recs.iter().enumerate() {
            let holder = self.holder_name(i);
            let v = match r {
                Err(_) => serde_json::json!({ "holder": holder, "state": "unreachable" }),
                Ok(None) => serde_json::json!({ "holder": holder, "state": "absent" }),
                Ok(Some(rec)) => {
                    let latest = newest
                        .as_ref()
                        .and_then(|(_, set)| rec.sets.iter().find(|s| &s.set == set));
                    match latest {
                        None => serde_json::json!({
                            "holder": holder, "state": "stale", "sets": rec.sets.len()
                        }),
                        Some(s) => match B64.decode(&s.y) {
                            Ok(y) => {
                                let j = serde_json::json!({
                                    "holder": holder,
                                    "state": "ok",
                                    "x": s.x,
                                    "t": s.t,
                                    "len": y.len(),
                                    "mark": mark(salt, &y),
                                    "sets": rec.sets.len(),
                                });
                                pts.push((s.x, y));
                                j
                            }
                            Err(_) => serde_json::json!({ "holder": holder, "state": "broken" }),
                        },
                    }
                }
            };
            shares.push(v);
        }

        let checks = check_shares(&pts, self.k as usize);
        let length = pts.first().map(|p| p.1.len());
        for p in pts.iter_mut() {
            wipe(&mut p.1);
        }
        serde_json::json!({
            "id": id,
            "namespace": name.map(|n| n.ns.clone()),
            "key": name.map(|n| n.key.clone()),
            "named_at": name.map(|n| n.t),
            "length": length,
            "latest_t": newest.as_ref().map(|n| n.0),
            "set": newest.as_ref().map(|n| n.1.clone()),
            "shares": shares,
            "checks": checks,
        })
    }

    pub async fn inventory(&self) -> serde_json::Value {
        let lists = futures::future::join_all((0..self.n()).map(|i| self.holder_list(i))).await;
        let mut ids: BTreeSet<String> = BTreeSet::new();
        let mut holders = vec![];
        for (i, l) in lists.iter().enumerate() {
            let role = if i == 0 { "front" } else { "holder" };
            match l {
                Ok(v) => {
                    ids.extend(v.iter().cloned());
                    holders.push(serde_json::json!({
                        "name": self.holder_name(i), "role": role, "x": i + 1,
                        "reachable": true, "count": v.len()
                    }));
                }
                Err(e) => {
                    tracing::warn!(holder = i + 1, error = %e, "holder list unavailable");
                    holders.push(serde_json::json!({
                        "name": self.holder_name(i), "role": role, "x": i + 1,
                        "reachable": false, "count": null
                    }));
                }
            }
        }

        let st = self.local.clone();
        let names: HashMap<String, Name> = tokio::task::spawn_blocking(move || st.names())
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();
        ids.extend(names.keys().cloned());

        let mut salt = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        let names_ref = &names;
        let salt_ref = &salt[..];
        let mut items: Vec<serde_json::Value> = futures::stream::iter(ids.into_iter())
            .map(move |id| async move { self.inspect_one(&id, salt_ref, names_ref.get(&id)).await })
            .buffer_unordered(8)
            .collect()
            .await;
        wipe(&mut salt);
        items.sort_by_key(sort_key);

        serde_json::json!({
            "threshold": self.k,
            "holders": holders,
            "items": items,
            "generated_at": now_ms(),
        })
    }
}

fn audit(principal: &str, op: &str, ns: &str, id: &str, result: &str, started: Instant) {
    tracing::info!(
        target: "audit",
        principal = principal,
        op = op,
        ns = ns,
        id = &id[..12],
        result = result,
        ms = started.elapsed().as_millis() as u64,
    );
}

fn check_names(ns: &str, key: &str) -> Result<(), Response> {
    if !valid_namespace(ns) {
        return Err(err(StatusCode::BAD_REQUEST, "bad namespace"));
    }
    if !valid_key(key) {
        return Err(err(StatusCode::BAD_REQUEST, "bad key"));
    }
    Ok(())
}

fn no_store(mut r: Response) -> Response {
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn get_secret(
    State(f): State<Arc<Front>>,
    Path((ns, key)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let started = Instant::now();
    let key = key.trim_start_matches('/').to_string();
    if let Err(r) = check_names(&ns, &key) {
        return r;
    }
    let principal = match f.authorize(&headers, &ns, Op::Read).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let id = share_id(&ns, &key);
    match f.read(&id).await {
        Ok(Some(v)) => {
            f.remember(&id, &ns, &key);
            audit(&principal, "read", &ns, &id, "ok", started);
            no_store(
                ([(header::CONTENT_TYPE, "application/octet-stream")], v).into_response(),
            )
        }
        Ok(None) => {
            audit(&principal, "read", &ns, &id, "not_found", started);
            err(StatusCode::NOT_FOUND, "not found")
        }
        Err(e) => {
            tracing::error!(error = %e, "read failed");
            audit(&principal, "read", &ns, &id, "unavailable", started);
            err(StatusCode::SERVICE_UNAVAILABLE, "not enough holders")
        }
    }
}

async fn put_secret(
    State(f): State<Arc<Front>>,
    Path((ns, key)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let started = Instant::now();
    let key = key.trim_start_matches('/').to_string();
    if let Err(r) = check_names(&ns, &key) {
        return r;
    }
    let principal = match f.authorize(&headers, &ns, Op::Write).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let id = share_id(&ns, &key);
    match f.write(&id, &body).await {
        Ok(()) => {
            f.remember(&id, &ns, &key);
            audit(&principal, "write", &ns, &id, "ok", started);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "write failed; rolled back");
            audit(&principal, "write", &ns, &id, "unavailable", started);
            err(StatusCode::SERVICE_UNAVAILABLE, "holders unavailable; not stored")
        }
    }
}

async fn delete_secret(
    State(f): State<Arc<Front>>,
    Path((ns, key)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let started = Instant::now();
    let key = key.trim_start_matches('/').to_string();
    if let Err(r) = check_names(&ns, &key) {
        return r;
    }
    let principal = match f.authorize(&headers, &ns, Op::Write).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let id = share_id(&ns, &key);
    match f.delete(&id).await {
        Ok(()) => {
            f.forget(&id);
            audit(&principal, "delete", &ns, &id, "ok", started);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "delete failed");
            audit(&principal, "delete", &ns, &id, "unavailable", started);
            err(StatusCode::SERVICE_UNAVAILABLE, "holders unavailable")
        }
    }
}

async fn inventory(State(f): State<Arc<Front>>, headers: HeaderMap) -> Response {
    let started = Instant::now();
    let principal = match f.principal_of(&headers).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    if !f.policy.get().allows_inspect(&principal) {
        tracing::warn!(target: "audit", principal = %principal, op = "inspect", "denied");
        return err(StatusCode::FORBIDDEN, "forbidden");
    }
    let v = f.inventory().await;
    tracing::info!(
        target: "audit",
        principal = %principal,
        op = "inspect",
        items = v["items"].as_array().map(|a| a.len()).unwrap_or(0),
        ms = started.elapsed().as_millis() as u64,
    );
    no_store(Json(v).into_response())
}

async fn public_key(State(f): State<Arc<Front>>) -> Response {
    Json(serde_json::json!({ "public_key": f.signer.public_key_b64() })).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(valid_namespace("git_credentials"));
        assert!(valid_namespace("app-1.users"));
        assert!(!valid_namespace("Git"));
        assert!(!valid_namespace(""));
        assert!(!valid_namespace("a/b"));
        assert!(valid_key("org:github:your-org-name"));
        assert!(valid_key("利用者/山田"));
        assert!(!valid_key(""));
        assert!(!valid_key("a\nb"));
    }

    #[test]
    fn share_id_is_stable_and_separated() {
        assert_eq!(share_id("a", "b"), share_id("a", "b"));
        assert_ne!(share_id("a", "bc"), share_id("ab", "c"));
        assert_eq!(share_id("a", "b").len(), 64);
    }

    fn split3(secret: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let shares = shamir::split(secret, 3, 2, &mut |b| rand::rngs::OsRng.fill_bytes(b)).unwrap();
        shares.into_iter().enumerate().map(|(i, y)| ((i + 1) as u8, y)).collect()
    }

    #[test]
    fn checks_pass_for_real_shares() {
        let pts = split3(b"ghp_example_token_value_0123456789");
        let c = check_shares(&pts, 2);
        assert_eq!(
            c,
            Checks {
                enough: true,
                distinct_x: true,
                shares_differ: true,
                combos_agree: true,
                combos_checked: 3,
                below_threshold_hidden: true,
            }
        );
    }

    #[test]
    fn checks_fail_for_plain_copies() {
        // 分散せずに同じ値を 3 か所へ置いた場合は不合格になること
        let v = b"plain-value".to_vec();
        let pts = vec![(1u8, v.clone()), (2u8, v.clone()), (3u8, v)];
        let c = check_shares(&pts, 2);
        assert!(!c.shares_differ);
        assert!(!c.below_threshold_hidden);
    }

    #[test]
    fn checks_detect_tampered_share() {
        let mut pts = split3(b"another secret value");
        pts[2].1[0] ^= 0xff;
        let c = check_shares(&pts, 2);
        assert!(!c.combos_agree);
        assert_eq!(c.combos_checked, 3);
    }

    #[test]
    fn checks_with_two_holders_only() {
        let mut pts = split3(b"value with one holder down");
        pts.remove(1);
        let c = check_shares(&pts, 2);
        assert!(c.enough && c.combos_agree && c.below_threshold_hidden);
        assert_eq!(c.combos_checked, 1);
        let c1 = check_shares(&pts[..1], 2);
        assert!(!c1.enough && !c1.combos_agree);
    }

    #[test]
    fn choose_counts() {
        assert_eq!(choose(3, 2).len(), 3);
        assert_eq!(choose(3, 1).len(), 3);
        assert_eq!(choose(5, 3).len(), 10);
        assert!(choose(1, 2).is_empty());
    }
}
