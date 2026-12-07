//! 窓口役の呼び出し元の確認と認可。
//!
//! 呼び出し元は Kubernetes の ServiceAccount トークンを
//! `Authorization: Bearer ...` で付ける。 principal は 2 つの経路で得る:
//!
//!   1) 自クラスター (rag) の SA token: TokenReview で確かめる (従来どおり)
//!   2) 他クラスターの SA token: config で登録した issuer の
//!      OIDC JWKS で JWT を検証し、 sub (`system:serviceaccount:<名前空間>:<名前>`) を principal とする
//!
//! 他クラスターが self-signed CA のオンプレ (rke2 など) の場合は、 trusted_issuers の
//! 各エントリに ca_cert (PEM) を書けば、 その CA を root にして JWKS 取得の TLS を検証する。
//! LKE のように public CA が入っている場合は ca_cert を省略する。
//!
//! 判別は JWT として parse を試み、 iss が trusted_issuers のどれかと一致すれば
//! OIDC 経路、 一致しなければ TokenReview 経路に回す。 iss が同じクラスターで
//! 複数ある場合 (LKE や RKE2 では iss = `https://kubernetes.default.svc.cluster.local`
//! で全クラスター同じ) は、 JWT ヘッダの kid と各 JWKS の key を照合して
//! どの issuer の token か決める。

use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const SA_DIR: &str = "/var/run/secrets/kubernetes.io/serviceaccount";
const CACHE_TTL: Duration = Duration::from_secs(60);
const CACHE_MAX: usize = 10_000;
const JWKS_REFRESH: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Read,
    Write,
}

#[derive(Deserialize, Default, Debug)]
pub struct Policy {
    #[serde(default)]
    rules: Vec<Rule>,
}

#[derive(Deserialize, Debug)]
struct Rule {
    namespace: String,
    #[serde(default)]
    read: Vec<String>,
    #[serde(default)]
    write: Vec<String>,
    #[serde(default)]
    inspect: Vec<String>,
}

fn pattern_match(pattern: &str, value: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => value.starts_with(prefix),
        None => pattern == value,
    }
}

impl Policy {
    pub fn allows(&self, principal: &str, namespace: &str, op: Op) -> bool {
        self.rules.iter().any(|r| {
            pattern_match(&r.namespace, namespace) && {
                let list = match op {
                    Op::Read => &r.read,
                    Op::Write => &r.write,
                };
                list.iter().any(|p| pattern_match(p, principal))
            }
        })
    }

    pub fn allows_inspect(&self, principal: &str) -> bool {
        self.rules
            .iter()
            .any(|r| r.namespace == "*" && r.inspect.iter().any(|p| pattern_match(p, principal)))
    }
}

pub struct PolicyHolder {
    path: PathBuf,
    current: RwLock<(String, Arc<Policy>)>,
}

impl PolicyHolder {
    pub fn load(path: PathBuf) -> Arc<Self> {
        let (raw, p) = Self::read(&path).unwrap_or_else(|e| {
            tracing::error!(error = %e, path = %path.display(), "policy load failed; deny all");
            (String::new(), Policy::default())
        });
        tracing::info!(rules = p.rules.len(), "policy loaded");
        let me = Arc::new(Self { path, current: RwLock::new((raw, Arc::new(p))) });
        let bg = me.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                bg.reload();
            }
        });
        me
    }

    fn read(path: &PathBuf) -> Result<(String, Policy), String> {
        let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let p: Policy = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        Ok((raw, p))
    }

    fn reload(&self) {
        match Self::read(&self.path) {
            Ok((raw, p)) => {
                let changed = self.current.read().unwrap().0 != raw;
                if changed {
                    tracing::info!(rules = p.rules.len(), "policy reloaded");
                    *self.current.write().unwrap() = (raw, Arc::new(p));
                }
            }
            Err(e) => tracing::warn!(error = %e, "policy reload failed; keep previous"),
        }
    }

    pub fn get(&self) -> Arc<Policy> {
        self.current.read().unwrap().1.clone()
    }
}

// --------- OIDC: 他クラスターの SA token (JWT) 検証 ---------

#[derive(Debug)]
pub struct OidcSource {
    pub name: String,
    pub issuer: String,
    pub jwks_uri: String,
    pub audience: String,
    http: reqwest::Client, // JWKS 取得専用 (ca_cert を注入したクライアント)
    /// JWKS 取得時に Bearer で送るトークンのファイル。 毎回読み直す。
    jwks_bearer_file: Option<PathBuf>,
    jwks: RwLock<Option<JwkSet>>,
}

#[derive(Deserialize, Debug, Clone)]
pub struct OidcSourceConfig {
    pub name: String,
    pub issuer: String,
    pub jwks_uri: String,
    pub audience: String,
    /// JWKS 取得時の TLS root 証明書 (PEM)。 省略なら OS/webpki の既定を使う。
    /// self-signed CA のオンプレクラスター用。
    #[serde(default)]
    pub ca_cert: Option<String>,
    /// JWKS を直接埋め込む (--anonymous-auth=false の RKE2 等、 jwks_uri への
    /// 匿名アクセスが拒否される環境用)。
    #[serde(default)]
    pub jwks_inline: Option<serde_json::Value>,
    /// jwks_uri を読むときに Bearer で送るトークンのファイル。
    /// --anonymous-auth=false のクラスターでも、 相手クラスターの ServiceAccount
    /// トークン (system:service-account-issuer-discovery 権限) で読める。
    #[serde(default)]
    pub jwks_bearer_file: Option<String>,
}

#[derive(Deserialize, Debug, Default)]
pub struct OidcConfig {
    #[serde(default)]
    pub sources: Vec<OidcSourceConfig>,
}

#[derive(Deserialize, Debug)]
struct Claims {
    sub: String,
    iss: String,
}

pub struct OidcVerifier {
    sources: Vec<Arc<OidcSource>>,
}

impl OidcVerifier {
    pub async fn load(path: &std::path::Path) -> Result<Option<Self>, String> {
        if !path.exists() {
            tracing::info!(path = %path.display(), "trusted-issuers config not found; OIDC path disabled");
            return Ok(None);
        }
        let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let cfg: OidcConfig = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        if cfg.sources.is_empty() {
            tracing::info!("trusted-issuers config has no sources; OIDC path disabled");
            return Ok(None);
        }
        let mut sources = Vec::with_capacity(cfg.sources.len());
        for s in cfg.sources {
            let http = build_http(&s.name, s.ca_cert.as_deref())?;
            let src = Arc::new(OidcSource {
                name: s.name.clone(),
                issuer: s.issuer,
                jwks_uri: s.jwks_uri,
                audience: s.audience,
                http,
                jwks_bearer_file: s.jwks_bearer_file.map(PathBuf::from),
                jwks: RwLock::new(None),
            });
            if let Some(inline) = s.jwks_inline {
                match serde_json::from_value::<JwkSet>(inline) {
                    Ok(jwks) => {
                        let n = jwks.keys.len();
                        *src.jwks.write().unwrap() = Some(jwks);
                        tracing::info!(name = %src.name, keys = n, "OIDC source loaded (inline JWKS)");
                    }
                    Err(e) => {
                        tracing::warn!(name = %src.name, error = %e, "inline JWKS parse failed");
                    }
                }
                if src.jwks_bearer_file.is_some() {
                    match Self::refresh(&src).await {
                        Ok(()) => tracing::info!(name = %src.name, "JWKS fetched with bearer token"),
                        Err(e) => tracing::warn!(name = %src.name, error = %e, "JWKS fetch with bearer failed; keep inline"),
                    }
                }
            } else if let Err(e) = Self::refresh(&src).await {
                tracing::warn!(name = %src.name, uri = %src.jwks_uri, error = %e, "initial JWKS fetch failed");
            } else {
                tracing::info!(name = %src.name, issuer = %src.issuer, "OIDC source loaded");
            }
            sources.push(src);
        }
        let v = Self { sources };
        let bg_sources = v.sources.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(JWKS_REFRESH).await;
                for s in &bg_sources {
                    if let Err(e) = Self::refresh(s).await {
                        tracing::warn!(name = %s.name, error = %e, "JWKS refresh failed; keep previous");
                    }
                }
            }
        });
        Ok(Some(v))
    }

    async fn refresh(s: &Arc<OidcSource>) -> Result<(), String> {
        let mut req = s.http.get(&s.jwks_uri);
        if let Some(p) = &s.jwks_bearer_file {
            let tok = std::fs::read_to_string(p)
                .map_err(|e| format!("bearer file {}: {e}", p.display()))?;
            req = req.bearer_auth(tok.trim());
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("http {}", resp.status()));
        }
        let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
        let jwks: JwkSet = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let n = jwks.keys.len();
        *s.jwks.write().unwrap() = Some(jwks);
        tracing::info!(name = %s.name, keys = n, "JWKS updated");
        Ok(())
    }

    pub fn verify(&self, token: &str) -> Option<String> {
        let header = decode_header(token).ok()?;
        let kid = header.kid?;
        for s in &self.sources {
            let guard = s.jwks.read().unwrap();
            let jwks = match guard.as_ref() {
                Some(j) => j,
                None => continue,
            };
            let jwk = match jwks.find(&kid) {
                Some(j) => j,
                None => continue,
            };
            let dk = match DecodingKey::from_jwk(jwk) {
                Ok(dk) => dk,
                Err(e) => {
                    tracing::warn!(name = %s.name, kid = %kid, error = %e, "DecodingKey build failed");
                    continue;
                }
            };
            let mut v = Validation::new(Algorithm::RS256);
            v.set_audience(&[&s.audience]);
            v.set_issuer(&[&s.issuer]);
            v.validate_exp = true;
            match decode::<Claims>(token, &dk, &v) {
                Ok(td) if td.claims.iss == s.issuer => {
                    // 他クラスターの主体には必ずクラスター名を前置する。 前置しないと、
                    // 他クラスターで同じ名前空間 ・ 名前の ServiceAccount を作るだけで
                    // 自クラスター (TokenReview 経路) の主体になりすませる。
                    return Some(format!("{}:{}", s.name, td.claims.sub));
                }
                Ok(_) => continue,
                Err(e) => {
                    tracing::debug!(name = %s.name, error = %e, "OIDC decode failed");
                    continue;
                }
            }
        }
        None
    }
}

fn build_http(name: &str, ca_cert: Option<&str>) -> Result<reqwest::Client, String> {
    let mut b = reqwest::Client::builder().timeout(Duration::from_secs(5));
    if let Some(pem) = ca_cert {
        match reqwest::Certificate::from_pem(pem.as_bytes()) {
            Ok(cert) => {
                b = b.add_root_certificate(cert);
                tracing::info!(name = name, "OIDC source: custom CA root loaded");
            }
            Err(e) => {
                tracing::warn!(name = name, error = %e, "OIDC source: CA PEM parse failed; using default roots");
            }
        }
    }
    b.build().map_err(|e| e.to_string())
}

// --------- Authn: TokenReview + OIDC 併設 ---------

pub struct Authn {
    client: reqwest::Client,
    api: String,
    cache: Mutex<HashMap<String, (String, Instant)>>,
    oidc: Option<Arc<OidcVerifier>>,
}

impl Authn {
    pub fn new(api: String, oidc: Option<Arc<OidcVerifier>>) -> Result<Self, String> {
        let ca = std::fs::read(format!("{SA_DIR}/ca.crt")).map_err(|e| format!("ca.crt: {e}"))?;
        let cert = reqwest::Certificate::from_pem(&ca).map_err(|e| format!("ca.crt: {e}"))?;
        let client = reqwest::Client::builder()
            .add_root_certificate(cert)
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { client, api, cache: Mutex::new(HashMap::new()), oidc })
    }

    pub async fn principal(&self, bearer: &str) -> Result<String, &'static str> {
        let key = hex::encode(Sha256::digest(bearer.as_bytes()));
        {
            let c = self.cache.lock().unwrap();
            if let Some((p, at)) = c.get(&key) {
                if at.elapsed() < CACHE_TTL {
                    return Ok(p.clone());
                }
            }
        }

        if let Some(oidc) = &self.oidc {
            if let Some(sub) = oidc.verify(bearer) {
                self.remember(key, &sub);
                return Ok(sub);
            }
        }

        let own = tokio::fs::read_to_string(format!("{SA_DIR}/token"))
            .await
            .map_err(|_| "own token unavailable")?;
        let body = serde_json::json!({
            "apiVersion": "authentication.k8s.io/v1",
            "kind": "TokenReview",
            "spec": { "token": bearer }
        });
        let resp = self
            .client
            .post(format!("{}/apis/authentication.k8s.io/v1/tokenreviews", self.api))
            .bearer_auth(own.trim())
            .json(&body)
            .send()
            .await
            .map_err(|_| "tokenreview unreachable")?;
        if !resp.status().is_success() {
            return Err("tokenreview refused");
        }
        let v: serde_json::Value = resp.json().await.map_err(|_| "tokenreview unreadable")?;
        if v["status"]["authenticated"].as_bool() != Some(true) {
            return Err("unauthenticated");
        }
        let user = v["status"]["user"]["username"]
            .as_str()
            .ok_or("no username")?
            .to_string();
        self.remember(key, &user);
        Ok(user)
    }

    fn remember(&self, key: String, principal: &str) {
        let mut c = self.cache.lock().unwrap();
        if c.len() >= CACHE_MAX {
            c.retain(|_, (_, at)| at.elapsed() < CACHE_TTL);
            if c.len() >= CACHE_MAX {
                c.clear();
            }
        }
        c.insert(key, (principal.to_string(), Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_rules() {
        let p: Policy = serde_json::from_str(
            r#"{"rules":[
              {"namespace":"git_credentials","read":["sa:a"],"write":["sa:a"]},
              {"namespace":"app-*","read":["sa:apps:*"]},
              {"namespace":"app-1","inspect":["sa:narrow"]},
              {"namespace":"*","inspect":["sa:viewer"]}
            ]}"#,
        )
        .unwrap();
        assert!(p.allows("sa:a", "git_credentials", Op::Read));
        assert!(p.allows("sa:a", "git_credentials", Op::Write));
        assert!(!p.allows("sa:b", "git_credentials", Op::Read));
        assert!(p.allows("sa:apps:x", "app-1", Op::Read));
        assert!(!p.allows("sa:apps:x", "app-1", Op::Write));
        assert!(!p.allows("sa:apps:x", "other", Op::Read));
        assert!(!Policy::default().allows("sa:a", "git_credentials", Op::Read));
        assert!(p.allows_inspect("sa:viewer"));
        assert!(!p.allows("sa:viewer", "git_credentials", Op::Read));
        assert!(!p.allows_inspect("sa:narrow"));
        assert!(!p.allows_inspect("sa:a"));
        assert!(!Policy::default().allows_inspect("sa:viewer"));
    }

    #[test]
    fn oidc_source_config_parse() {
        let c: OidcConfig = serde_json::from_str(
            r#"{"sources":[{"name":"rke2","issuer":"https://kubernetes.default.svc.cluster.local","jwks_uri":"https://203.0.113.20:6443/openid/v1/jwks","audience":"secret-share","ca_cert":"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n"}]}"#,
        )
        .unwrap();
        assert_eq!(c.sources.len(), 1);
        assert_eq!(c.sources[0].name, "rke2");
        assert!(c.sources[0].ca_cert.is_some());
    }
}
