//! AWS Signature V4 の検証実装。
//!
//! S3 クライアント (mc, minio-go, boto3, aws-cli) は Authorization ヘッダに
//! `AWS4-HMAC-SHA256 Credential=..., SignedHeaders=..., Signature=...` を載せて
//! リクエストを送ってくる。 本モジュールはリクエスト情報から Canonical Request /
//! String to Sign / Signing Key を再構築し、 送られてきた署名と照合する。
//!
//! 現状の対応範囲:
//! - Authorization ヘッダによる署名
//! - presigned URL (クエリー文字列に X-Amz-Signature を載せる方式、 M8 で対応)
//!   GitLab は object storage から読み戻すときに presigned URL を使うので、
//!   これが無いと avatar や LFS や成果物の取得が 403 になる。
//! - path-style S3 (`/<bucket>/<key>`) — S3 minio-go, aws-cli --endpoint 使用時の既定
//! - `x-amz-content-sha256` に `UNSIGNED-PAYLOAD` または 実 payload の SHA256 hex
//!   (`STREAMING-*-PAYLOAD` は M7 で対応予定)
//!
//! テストベクトルは AWS 公式の aws4_testsuite に準拠する tests モジュールを参照。

use axum::http::{HeaderMap, HeaderName, Method, Uri};
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
use hmac::{Hmac, Mac};
use percent_encoding::percent_decode_str;
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// 有効な credential 情報。 access_key_id が一致した時の secret_access_key を返す
/// クロージャで注入する。
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
}

/// 認証結果。 access_key_id はログや監査に使う。
#[derive(Debug, Clone)]
pub struct Signed {
    pub access_key_id: String,
    #[allow(dead_code)]
    pub signed_headers: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum VerifyError {
    #[error("no authorization header (anonymous)")]
    MissingAuthorization,
    #[error("malformed Authorization header: {0}")]
    Malformed(String),
    #[error("unknown access key: {0}")]
    UnknownAccessKey(String),
    #[error("signature mismatch")]
    SignatureMismatch,
    #[error("presigned url has expired")]
    ExpiredPresignedUrl,
    #[error("clock skew or invalid amz-date")]
    InvalidDate,
    #[error("missing header: {0}")]
    MissingHeader(&'static str),
    #[error("body sha256 required but not provided")]
    BodyShaRequired,
}

/// Authorization ヘッダの中身。 例:
///   `AWS4-HMAC-SHA256 Credential=AKIA.../20260916/us-east-1/s3/aws4_request,
///    SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=abcd...`
#[derive(Debug)]
struct AuthHeader {
    access_key_id: String,
    scope_date: String, // YYYYMMDD
    region: String,
    service: String,
    signed_headers: Vec<String>, // 小文字、 ソート済み
    signature_hex: String,
}

fn parse_authorization(raw: &str) -> Result<AuthHeader, VerifyError> {
    let rest = raw
        .strip_prefix("AWS4-HMAC-SHA256")
        .ok_or_else(|| VerifyError::Malformed("must start with AWS4-HMAC-SHA256".into()))?
        .trim_start();
    let mut credential: Option<&str> = None;
    let mut signed_headers: Option<&str> = None;
    let mut signature: Option<&str> = None;
    for part in rest.split(',') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("Credential=") {
            credential = Some(v);
        } else if let Some(v) = part.strip_prefix("SignedHeaders=") {
            signed_headers = Some(v);
        } else if let Some(v) = part.strip_prefix("Signature=") {
            signature = Some(v);
        }
    }
    let credential = credential.ok_or_else(|| VerifyError::Malformed("missing Credential".into()))?;
    let signed_headers =
        signed_headers.ok_or_else(|| VerifyError::Malformed("missing SignedHeaders".into()))?;
    let signature = signature.ok_or_else(|| VerifyError::Malformed("missing Signature".into()))?;

    // Credential=AK/DATE/REGION/SERVICE/aws4_request
    let cred_parts: Vec<&str> = credential.split('/').collect();
    if cred_parts.len() != 5 || cred_parts[4] != "aws4_request" {
        return Err(VerifyError::Malformed(format!(
            "credential scope must be AK/DATE/REGION/SERVICE/aws4_request (got {})",
            credential
        )));
    }

    let mut sh: Vec<String> = signed_headers.split(';').map(|s| s.to_string()).collect();
    // 念のためソート (仕様上ソート済みで来るはず)
    sh.sort();

    Ok(AuthHeader {
        access_key_id: cred_parts[0].to_string(),
        scope_date: cred_parts[1].to_string(),
        region: cred_parts[2].to_string(),
        service: cred_parts[3].to_string(),
        signed_headers: sh,
        signature_hex: signature.to_string(),
    })
}

/// RFC 3986 の unreserved (A-Za-z0-9-._~) 以外を %HH に。 S3 は path 内 '/' を保持する。
fn uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.as_bytes() {
        let c = *b as char;
        let unreserved = c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~');
        if unreserved {
            out.push(c);
        } else if c == '/' && !encode_slash {
            out.push('/');
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Canonical URI: path 部を pct-encode。 空なら "/"。 Slash は preserve。
/// AWS SigV4 は path segments を URI-encode 1 度だけ。 warp / minio-go / aws-sdk などは
/// 既に percent-encoded な path を送ってくる (例: `(` → `%28`)。 これを検出して再 encode
/// しないと `%28` → `%2528` の double-encoded になり signature 不一致になる。
/// 対策: まず decode してから canonical_uri 用に uni-encode し直す。
fn canonical_uri(uri: &Uri) -> String {
    let raw = uri.path();
    if raw.is_empty() {
        return "/".to_string();
    }
    let decoded = percent_decode_str(raw).decode_utf8_lossy().into_owned();
    uri_encode(&decoded, false)
}

/// Canonical Query String: key/value ごとに URI-encode、 key で安定ソート、 '&' 区切り。
/// 値なしのキー (`?acl` など) は "key=" と表現する (仕様準拠)。
fn canonical_query(uri: &Uri) -> String {
    canonical_query_filtered(uri, None)
}

/// `canonical_query` と同じだが、 `exclude` に与えた名前のキーを除く。
/// presigned URL では X-Amz-Signature 自身を canonical query から外して
/// 署名を計算するため、 その用途で使う (名前の比較は大文字小文字を無視する)。
fn canonical_query_filtered(uri: &Uri, exclude: Option<&str>) -> String {
    let raw = uri.query().unwrap_or("");
    if raw.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    for kv in raw.split('&') {
        if kv.is_empty() {
            continue;
        }
        // AWS SigV4: query values are URI-encoded exactly once in the
        // canonical form. Since the client already sends them encoded
        // (e.g. delimiter=%2F), we percent-decode here first and re-encode
        // uniformly. Otherwise %2F becomes %252F (double encoded) and the
        // signature never matches.
        let (k, v) = match kv.split_once('=') {
            Some((k, v)) => (
                percent_decode_str(k).decode_utf8_lossy().into_owned(),
                percent_decode_str(v).decode_utf8_lossy().into_owned(),
            ),
            None => (
                percent_decode_str(kv).decode_utf8_lossy().into_owned(),
                String::new(),
            ),
        };
        if let Some(ex) = exclude {
            if k.eq_ignore_ascii_case(ex) {
                continue;
            }
        }
        pairs.push((k, v));
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    pairs
        .into_iter()
        .map(|(k, v)| format!("{}={}", uri_encode(&k, true), uri_encode(&v, true)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Canonical Headers: SignedHeaders に載っているヘッダだけを小文字化 name + ':' + trim(value) + '\n' で連結。
fn canonical_headers(headers: &HeaderMap, signed: &[String]) -> Result<String, VerifyError> {
    let mut out = String::new();
    for name in signed {
        let hn = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| VerifyError::Malformed(format!("bad signed header name: {}", name)))?;
        let value = headers
            .get(&hn)
            .ok_or(VerifyError::MissingHeader(match name.as_str() {
                "host" => "host",
                "x-amz-date" => "x-amz-date",
                "x-amz-content-sha256" => "x-amz-content-sha256",
                _ => "signed-header",
            }))?;
        let v_str = value
            .to_str()
            .map_err(|_| VerifyError::Malformed(format!("non-ascii header value: {}", name)))?;
        // trim leading/trailing whitespace + collapse inner sequential whitespace
        let trimmed = v_str.trim();
        let mut collapsed = String::with_capacity(trimmed.len());
        let mut prev_ws = false;
        for c in trimmed.chars() {
            if c == ' ' || c == '\t' {
                if !prev_ws {
                    collapsed.push(' ');
                    prev_ws = true;
                }
            } else {
                collapsed.push(c);
                prev_ws = false;
            }
        }
        out.push_str(name);
        out.push(':');
        out.push_str(&collapsed);
        out.push('\n');
    }
    Ok(out)
}

/// SigV4 の HMAC-SHA256 (バイト列を返す)
fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac key length is arbitrary");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// AWS 公式の signing key 導出。
///   kSecret = "AWS4" + secret_key
///   kDate    = HMAC(kSecret, date_stamp)   // "YYYYMMDD"
///   kRegion  = HMAC(kDate, region)
///   kService = HMAC(kRegion, service)
///   kSigning = HMAC(kService, "aws4_request")
fn derive_signing_key(secret: &str, date_stamp: &str, region: &str, service: &str) -> Vec<u8> {
    let k_secret = format!("AWS4{}", secret);
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

/// 主要 API: Authorization ヘッダから access key を取り出し、 lookup で secret を引き、
/// 送られてきた署名と自前で計算した署名を比較する。
///
/// `body_sha256_hex` は `x-amz-content-sha256` ヘッダの値をそのまま渡す (大文字小文字保持)。
/// UNSIGNED-PAYLOAD の場合はこの値がそのまま Hashed Payload に使われる (AWS 仕様)。
pub fn verify(
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body_sha256_hex: &str,
    cred_lookup: impl FnOnce(&str) -> Option<Credentials>,
) -> Result<Signed, VerifyError> {
    let auth_raw = headers
        .get("authorization")
        .ok_or(VerifyError::MissingAuthorization)?
        .to_str()
        .map_err(|_| VerifyError::Malformed("non-ascii Authorization".into()))?;
    let ah = parse_authorization(auth_raw)?;

    let creds = cred_lookup(&ah.access_key_id)
        .ok_or_else(|| VerifyError::UnknownAccessKey(ah.access_key_id.clone()))?;

    // amz-date は "YYYYMMDDTHHMMSSZ"、 scope の date は先頭 8 文字と一致すべし。
    let amz_date = headers
        .get("x-amz-date")
        .ok_or(VerifyError::MissingHeader("x-amz-date"))?
        .to_str()
        .map_err(|_| VerifyError::Malformed("non-ascii x-amz-date".into()))?;
    if amz_date.len() < 8 || &amz_date[..8] != ah.scope_date {
        return Err(VerifyError::InvalidDate);
    }

    // Canonical Request
    let c_method = method.as_str();
    let c_uri = canonical_uri(uri);
    let c_query = canonical_query(uri);
    let c_headers = canonical_headers(headers, &ah.signed_headers)?;
    let signed_headers_joined = ah.signed_headers.join(";");
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        c_method, c_uri, c_query, c_headers, signed_headers_joined, body_sha256_hex
    );
    let cr_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));

    // Credential Scope + String to Sign
    let scope = format!(
        "{}/{}/{}/aws4_request",
        ah.scope_date, ah.region, ah.service
    );
    let string_to_sign = format!("AWS4-HMAC-SHA256\n{}\n{}\n{}", amz_date, scope, cr_hash);

    // Signing key と Signature
    let signing_key = derive_signing_key(
        &creds.secret_access_key,
        &ah.scope_date,
        &ah.region,
        &ah.service,
    );
    let sig_bytes = hmac_sha256(&signing_key, string_to_sign.as_bytes());
    let sig_hex = hex::encode(sig_bytes);

    // 定数時間比較
    if !constant_time_eq(sig_hex.as_bytes(), ah.signature_hex.as_bytes()) {
        // 詳細診断: warp のような並列クライアントで再現する mismatch の原因調査用。
        // canonical_request の各行と、 期待/受信 signature を dump する。
        tracing::warn!(
            "SigV4 signature mismatch:\n  method={}\n  uri={}\n  body_sha256_header={}\n  signed_headers=[{}]\n  expected_signature={}\n  received_signature={}\n  canonical_request:\n---\n{}\n---\n  string_to_sign:\n---\n{}\n---",
            c_method,
            uri,
            body_sha256_hex,
            signed_headers_joined,
            sig_hex,
            ah.signature_hex,
            canonical_request,
            string_to_sign,
        );
        return Err(VerifyError::SignatureMismatch);
    }

    Ok(Signed {
        access_key_id: creds.access_key_id,
        signed_headers: ah.signed_headers,
    })
}

/// Credential の `AK/DATE/REGION/SERVICE/aws4_request` を分解する。
fn parse_credential(credential: &str) -> Result<(String, String, String, String), VerifyError> {
    let parts: Vec<&str> = credential.split('/').collect();
    if parts.len() != 5 || parts[4] != "aws4_request" {
        return Err(VerifyError::Malformed(format!(
            "credential scope must be AK/DATE/REGION/SERVICE/aws4_request (got {})",
            credential
        )));
    }
    Ok((
        parts[0].to_string(),
        parts[1].to_string(),
        parts[2].to_string(),
        parts[3].to_string(),
    ))
}

/// クエリー文字列を percent-decode した (名前, 値) の一覧にする。
fn decoded_query_params(uri: &Uri) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for kv in uri.query().unwrap_or("").split('&') {
        if kv.is_empty() {
            continue;
        }
        let (k, v) = match kv.split_once('=') {
            Some((k, v)) => (
                percent_decode_str(k).decode_utf8_lossy().into_owned(),
                percent_decode_str(v).decode_utf8_lossy().into_owned(),
            ),
            None => (
                percent_decode_str(kv).decode_utf8_lossy().into_owned(),
                String::new(),
            ),
        };
        out.push((k, v));
    }
    out
}

/// presigned URL (クエリー文字列に署名を載せる方式) の検証。
///
/// Authorization ヘッダー方式との違いは 3 点だけ。
///   1. 署名の材料がヘッダーではなくクエリー文字列から来る
///      (X-Amz-Algorithm / X-Amz-Credential / X-Amz-Date / X-Amz-Expires /
///       X-Amz-SignedHeaders / X-Amz-Signature)
///   2. canonical query string からは X-Amz-Signature 自身を除く
///   3. hashed payload は既定で `UNSIGNED-PAYLOAD`
///      (S3 の presigned URL は本文に署名しない)
///
/// canonical URI と canonical query の作り方、 署名鍵の導出、 定数時間比較は
/// ヘッダー方式と同じ関数を共有するので、 両者の正準形は必ず一致する。
///
/// X-Amz-Date + X-Amz-Expires を過ぎた URL は `ExpiredPresignedUrl` で落とす。
/// X-Amz-Signature が無いときは `MissingAuthorization` を返すので、 呼び出し側は
/// 匿名リクエストとして扱える。
pub fn verify_presigned(
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    cred_lookup: impl FnOnce(&str) -> Option<Credentials>,
) -> Result<Signed, VerifyError> {
    let params = decoded_query_params(uri);
    let pick = |name: &str| -> Option<String> {
        params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };

    // 署名が無ければ presigned URL ではない。
    let signature_hex = pick("X-Amz-Signature").ok_or(VerifyError::MissingAuthorization)?;

    let algorithm = pick("X-Amz-Algorithm")
        .ok_or_else(|| VerifyError::Malformed("missing X-Amz-Algorithm".into()))?;
    if algorithm != "AWS4-HMAC-SHA256" {
        return Err(VerifyError::Malformed(format!(
            "unsupported X-Amz-Algorithm: {}",
            algorithm
        )));
    }

    let credential = pick("X-Amz-Credential")
        .ok_or_else(|| VerifyError::Malformed("missing X-Amz-Credential".into()))?;
    let (access_key_id, scope_date, region, service) = parse_credential(&credential)?;

    let amz_date =
        pick("X-Amz-Date").ok_or_else(|| VerifyError::Malformed("missing X-Amz-Date".into()))?;
    let expires_raw = pick("X-Amz-Expires")
        .ok_or_else(|| VerifyError::Malformed("missing X-Amz-Expires".into()))?;
    let signed_headers_raw = pick("X-Amz-SignedHeaders")
        .ok_or_else(|| VerifyError::Malformed("missing X-Amz-SignedHeaders".into()))?;

    // scope の日付と X-Amz-Date の先頭 8 文字は一致すべし。
    match amz_date.get(..8) {
        Some(d) if d == scope_date.as_str() => {}
        _ => return Err(VerifyError::InvalidDate),
    }

    // 期限。 S3 の上限は 7 日 (604800 秒)。
    let expires: i64 = expires_raw
        .parse()
        .map_err(|_| VerifyError::Malformed(format!("bad X-Amz-Expires: {}", expires_raw)))?;
    if !(1..=604_800).contains(&expires) {
        return Err(VerifyError::Malformed(format!(
            "X-Amz-Expires out of range: {}",
            expires
        )));
    }
    let naive = NaiveDateTime::parse_from_str(&amz_date, "%Y%m%dT%H%M%SZ")
        .map_err(|_| VerifyError::InvalidDate)?;
    let signed_at: DateTime<Utc> = Utc.from_utc_datetime(&naive);
    let now = Utc::now();
    if now > signed_at + chrono::Duration::seconds(expires) {
        return Err(VerifyError::ExpiredPresignedUrl);
    }
    // 未来に飛んでいる署名は時計のずれとして 15 分まで許す。
    if signed_at - now > chrono::Duration::seconds(900) {
        return Err(VerifyError::InvalidDate);
    }

    let creds = cred_lookup(&access_key_id)
        .ok_or_else(|| VerifyError::UnknownAccessKey(access_key_id.clone()))?;

    let mut signed_headers: Vec<String> = signed_headers_raw
        .split(';')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect();
    signed_headers.sort();

    // presigned URL は本文に署名しない。 クライアントが明示した場合はそれに従う。
    let payload_hash = pick("X-Amz-Content-Sha256")
        .or_else(|| {
            headers
                .get("x-amz-content-sha256")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "UNSIGNED-PAYLOAD".to_string());

    let c_method = method.as_str();
    let c_uri = canonical_uri(uri);
    let c_query = canonical_query_filtered(uri, Some("X-Amz-Signature"));
    let c_headers = canonical_headers(headers, &signed_headers)?;
    let signed_headers_joined = signed_headers.join(";");
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        c_method, c_uri, c_query, c_headers, signed_headers_joined, payload_hash
    );
    let cr_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));

    let scope = format!("{}/{}/{}/aws4_request", scope_date, region, service);
    let string_to_sign = format!("AWS4-HMAC-SHA256\n{}\n{}\n{}", amz_date, scope, cr_hash);

    let signing_key = derive_signing_key(&creds.secret_access_key, &scope_date, &region, &service);
    let sig_hex = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()));

    if !constant_time_eq(sig_hex.as_bytes(), signature_hex.as_bytes()) {
        tracing::warn!(
            "SigV4 presigned signature mismatch:\n  method={}\n  uri={}\n  signed_headers=[{}]\n  payload_hash={}\n  expected_signature={}\n  received_signature={}\n  canonical_request:\n---\n{}\n---\n  string_to_sign:\n---\n{}\n---",
            c_method,
            uri,
            signed_headers_joined,
            payload_hash,
            sig_hex,
            signature_hex,
            canonical_request,
            string_to_sign,
        );
        return Err(VerifyError::SignatureMismatch);
    }

    Ok(Signed {
        access_key_id: creds.access_key_id,
        signed_headers,
    })
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut r = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        r |= x ^ y;
    }
    r == 0
}

// ─────────────────────────────────────────────
// テスト (AWS 公式 aws4_testsuite の get-vanilla ケースを再現)
// ─────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    // AWS 公式テストベクトル (get-vanilla) の署名鍵導出を確認する。
    // secret = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY"
    // date_stamp = "20150830", region = "us-east-1", service = "iam"
    // 期待される kSigning = c4afb1cc5771d871763a393e44b703571b55cc28424d1a5e86da6ed3c154a4b9
    #[test]
    fn derive_signing_key_official() {
        let sk = derive_signing_key(
            "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
            "20150830",
            "us-east-1",
            "iam",
        );
        assert_eq!(
            hex::encode(&sk),
            "c4afb1cc5771d871763a393e44b703571b55cc28424d1a5e86da6ed3c154a4b9"
        );
    }

    // AWS 公式 get-vanilla テストベクトル。
    //   method: GET, uri: /, query: (none), host: example.amazonaws.com,
    //   x-amz-date: 20150830T123600Z, signed_headers: host;x-amz-date,
    //   payload: (empty) → sha256 = e3b0c44...
    //   期待 signature = 5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31
    #[test]
    fn verify_get_vanilla() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "host",
            HeaderValue::from_static("example.amazonaws.com"),
        );
        headers.insert(
            "x-amz-date",
            HeaderValue::from_static("20150830T123600Z"),
        );
        headers.insert(
            "authorization",
            HeaderValue::from_static(
                "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
                 SignedHeaders=host;x-amz-date, \
                 Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31",
            ),
        );
        let uri: Uri = "/".parse().unwrap();
        let body_sha = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let result = verify(&Method::GET, &uri, &headers, body_sha, |ak| {
            if ak == "AKIDEXAMPLE" {
                Some(Credentials {
                    access_key_id: ak.into(),
                    secret_access_key: "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY".into(),
                })
            } else {
                None
            }
        });
        assert!(result.is_ok(), "verify failed: {:?}", result.err());
    }

    #[test]
    fn parse_authorization_ok() {
        let raw = "AWS4-HMAC-SHA256 Credential=AKIA/20260916/us-east-1/s3/aws4_request, \
                   SignedHeaders=host;x-amz-content-sha256;x-amz-date, \
                   Signature=deadbeef";
        let a = parse_authorization(raw).unwrap();
        assert_eq!(a.access_key_id, "AKIA");
        assert_eq!(a.scope_date, "20260916");
        assert_eq!(a.region, "us-east-1");
        assert_eq!(a.service, "s3");
        assert_eq!(
            a.signed_headers,
            vec!["host", "x-amz-content-sha256", "x-amz-date"]
        );
        assert_eq!(a.signature_hex, "deadbeef");
    }

    #[test]
    fn missing_auth_is_anonymous_marker() {
        let headers = HeaderMap::new();
        let uri: Uri = "/bucket".parse().unwrap();
        let e = verify(&Method::GET, &uri, &headers, "UNSIGNED-PAYLOAD", |_| None).unwrap_err();
        assert!(matches!(e, VerifyError::MissingAuthorization));
    }

    // ─── presigned URL (M8) ───

    const TEST_AK: &str = "AKIDEXAMPLE";
    const TEST_SK: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    const TEST_HOST: &str = "silo.example";

    /// 指定時刻を X-Amz-Date として presigned URL を組み立てる。
    /// GitLab が avatar を読み戻すときと同じ形 (GET、 SignedHeaders=host、
    /// 本文は UNSIGNED-PAYLOAD) を作る。
    fn build_presigned(path: &str, signed_at: DateTime<Utc>, expires: i64) -> Uri {
        let region = "us-east-1";
        let service = "s3";
        let amz_date = signed_at.format("%Y%m%dT%H%M%SZ").to_string();
        let date_stamp = signed_at.format("%Y%m%d").to_string();
        let scope = format!("{}/{}/{}/aws4_request", date_stamp, region, service);
        // canonical query はキーの昇順。 X-Amz-Signature 以外を並べる。
        let query = format!(
            "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={}&X-Amz-Date={}\
             &X-Amz-Expires={}&X-Amz-SignedHeaders=host",
            uri_encode(&format!("{}/{}", TEST_AK, scope), true),
            amz_date,
            expires
        );
        let canonical_request = format!(
            "GET\n{}\n{}\nhost:{}\n\nhost\nUNSIGNED-PAYLOAD",
            path, query, TEST_HOST
        );
        let cr_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
        let string_to_sign = format!("AWS4-HMAC-SHA256\n{}\n{}\n{}", amz_date, scope, cr_hash);
        let key = derive_signing_key(TEST_SK, &date_stamp, region, service);
        let sig = hex::encode(hmac_sha256(&key, string_to_sign.as_bytes()));
        format!("{}?{}&X-Amz-Signature={}", path, query, sig)
            .parse()
            .unwrap()
    }

    fn test_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("host", HeaderValue::from_static(TEST_HOST));
        h
    }

    fn lookup(ak: &str) -> Option<Credentials> {
        if ak == TEST_AK {
            Some(Credentials {
                access_key_id: ak.into(),
                secret_access_key: TEST_SK.into(),
            })
        } else {
            None
        }
    }

    // GitLab の avatar と同じ経路。 これが 403 になっていたのが M8 の動機。
    #[test]
    fn verify_presigned_roundtrip() {
        let uri = build_presigned(
            "/gitlab-uploads/user/avatar/1/avatar.png",
            Utc::now(),
            600,
        );
        let r = verify_presigned(&Method::GET, &uri, &test_headers(), lookup);
        assert!(r.is_ok(), "presigned verify failed: {:?}", r.err());
    }

    // canonical URI は decode → re-encode で正規化するので、 percent-encode が
    // 必要な key でも通ること。
    #[test]
    fn verify_presigned_encoded_key() {
        let uri = build_presigned(
            "/contracts/%E9%9B%9B%E5%9E%8B%2810%29.docx",
            Utc::now(),
            600,
        );
        let r = verify_presigned(&Method::GET, &uri, &test_headers(), lookup);
        assert!(r.is_ok(), "presigned verify failed: {:?}", r.err());
    }

    #[test]
    fn verify_presigned_expired() {
        let signed_at = Utc::now() - chrono::Duration::seconds(3600);
        let uri = build_presigned("/b/k", signed_at, 600);
        let e = verify_presigned(&Method::GET, &uri, &test_headers(), lookup).unwrap_err();
        assert!(
            matches!(e, VerifyError::ExpiredPresignedUrl),
            "expected expiry, got {:?}",
            e
        );
    }

    #[test]
    fn verify_presigned_tampered_signature() {
        let uri = build_presigned("/b/k", Utc::now(), 600);
        let tampered: Uri = uri
            .to_string()
            .replace("X-Amz-Signature=", "X-Amz-Signature=00")
            .parse()
            .unwrap();
        let e = verify_presigned(&Method::GET, &tampered, &test_headers(), lookup).unwrap_err();
        assert!(
            matches!(e, VerifyError::SignatureMismatch),
            "expected mismatch, got {:?}",
            e
        );
    }

    // 署名の無い URL は匿名として扱わせる (bucket policy 評価に回す)。
    #[test]
    fn verify_presigned_without_signature_is_anonymous() {
        let uri: Uri = "/bucket/key?versionId=abc".parse().unwrap();
        let e = verify_presigned(&Method::GET, &uri, &test_headers(), lookup).unwrap_err();
        assert!(matches!(e, VerifyError::MissingAuthorization));
    }

    #[test]
    fn verify_presigned_unknown_access_key() {
        let uri = build_presigned("/b/k", Utc::now(), 600);
        let e = verify_presigned(&Method::GET, &uri, &test_headers(), |_| None).unwrap_err();
        assert!(matches!(e, VerifyError::UnknownAccessKey(_)));
    }

    // X-Amz-Signature は canonical query から除く。 除外が効いていなければ
    // roundtrip が成立しないので、 除外の対象が 1 つだけであることを直接見る。
    #[test]
    fn canonical_query_excludes_only_named_key() {
        let uri: Uri = "/b/k?X-Amz-Expires=600&X-Amz-Signature=dead&a=1"
            .parse()
            .unwrap();
        assert_eq!(
            canonical_query_filtered(&uri, Some("X-Amz-Signature")),
            "X-Amz-Expires=600&a=1"
        );
        assert_eq!(
            canonical_query_filtered(&uri, None),
            "X-Amz-Expires=600&X-Amz-Signature=dead&a=1"
        );
    }
}
