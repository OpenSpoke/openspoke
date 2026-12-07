//! silo — S3-compatible object storage server, XL v3 (xl-single) native format.

mod backend;
mod sigv4;
mod xl_meta;

use std::{
    fs,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Instant,
};

use anyhow::{Context, Result};
use axum::{
    body::Body,
    extract::{Path as AxumPath, Query, Request as AxumRequest, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::any,
    Router,
};
use chrono::{DateTime, SecondsFormat, Utc};
use clap::{Parser, Subcommand};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use backend::{PartInfo, StoreError, VersioningStatus, XlFsBackend};

// ─────────────────────────────────────────────
// CLI
// ─────────────────────────────────────────────

#[derive(Parser)]
#[command(name = "silo", version, about = "S3-compatible object storage server (Rust, XL v3)")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Start the object storage server.
    Server(ServerArgs),
    /// Probe server health (returns exit code 0 if healthy).
    Healthcheck(HealthcheckArgs),
    /// Parse and dump on-disk XL v3 artefacts (used for M1 read verification).
    Inspect(InspectArgs),
}

#[derive(Parser)]
struct ServerArgs {
    /// Root data directory (buckets and objects live under here).
    #[arg(default_value = "/data")]
    data_dir: String,
    /// Bind address for the S3 API.
    #[arg(long, default_value = "0.0.0.0:9000")]
    address: String,
    /// Bind address for the console (currently a placeholder, returns 501).
    #[arg(long, default_value = "0.0.0.0:9001")]
    console_address: String,
    /// Access Key ID (両方セットでこのキーとの Signature V4 を検証する)。
    /// 環境変数 SILO_ACCESS_KEY_ID からもロード可能。 未設定なら匿名モード。
    #[arg(long, env = "SILO_ACCESS_KEY_ID")]
    access_key_id: Option<String>,
    /// Secret Access Key。 環境変数 SILO_SECRET_ACCESS_KEY からもロード可能。
    #[arg(long, env = "SILO_SECRET_ACCESS_KEY")]
    secret_access_key: Option<String>,
}

#[derive(Parser)]
struct HealthcheckArgs {
    #[arg(long, default_value = "http://127.0.0.1:9000")]
    endpoint: String,
    #[arg(default_value = "live")]
    what: String,
}

#[derive(Parser)]
struct InspectArgs {
    #[command(subcommand)]
    what: InspectKind,
}

#[derive(Subcommand)]
enum InspectKind {
    /// Parse a single xl.meta file and dump its structure.
    XlMeta {
        /// Path to the xl.meta file.
        path: String,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Command::Server(args) => {
            let rt = tokio::runtime::Runtime::new()?;
            rt.block_on(run_server(args))
        }
        Command::Healthcheck(args) => {
            println!("silo healthcheck ({}): stub OK", args.what);
            let _ = args.endpoint;
            Ok(())
        }
        Command::Inspect(args) => run_inspect(args),
    }
}

// ─────────────────────────────────────────────
// inspect (M1 の xl.meta 読み込み検証用)
// ─────────────────────────────────────────────

fn run_inspect(args: InspectArgs) -> Result<()> {
    match args.what {
        InspectKind::XlMeta { path } => inspect_xl_meta(&path),
    }
}

fn inspect_xl_meta(path: &str) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path))?;
    println!("path={} size={}", path, bytes.len());
    if bytes.len() >= 13 {
        let major = u16::from_le_bytes([bytes[4], bytes[5]]);
        let minor = u16::from_le_bytes([bytes[6], bytes[7]]);
        let outer_marker = bytes[8];
        let payload_len =
            u32::from_be_bytes([bytes[9], bytes[10], bytes[11], bytes[12]]);
        println!(
            "magic={:?} major={} minor={} outer_marker=0x{:02x} payload_len={}",
            std::str::from_utf8(&bytes[0..4]).unwrap_or("??"),
            major,
            minor,
            outer_marker,
            payload_len,
        );
    }

    let meta = xl_meta::XlMeta::parse(&bytes)
        .with_context(|| format!("parse {}", path))?;
    println!("versions={}", meta.versions.len());
    for (i, v) in meta.versions.iter().enumerate() {
        let vid = hex::encode(v.header.version_id);
        let sig = hex::encode(v.header.signature);
        println!(
            "  [{}] header: type={} flags=0x{:02x} ec_n={} ec_m={} mod_time_ns={} version_id={} signature={}",
            i, v.header.ty, v.header.flags, v.header.ec_n, v.header.ec_m,
            v.header.mod_time, vid, sig,
        );
        println!(
            "      meta: type={} written_by_version=0x{:x}",
            v.meta.ty, v.meta.written_by_version,
        );
        if let Some(o) = &v.meta.v2 {
            let ddir = hex::encode(o.ddir);
            let id = hex::encode(o.id);
            println!(
                "      V2Obj: id={} ddir={} size={} mtime={} ec_m={} ec_n={} bsize={} idx={} algo={} csum={}",
                id, ddir, o.size, o.mtime, o.ec_m, o.ec_n, o.ec_bsize, o.ec_index,
                o.ec_algo, o.csum_algo,
            );
            println!(
                "             part_nums={:?} part_sizes={:?} part_asizes={:?} part_etags={:?}",
                o.part_nums, o.part_sizes, o.part_asizes, o.part_etags,
            );
            if let Some(m) = &o.meta_sys {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                println!("      MetaSys keys ({}): {:?}", m.len(), keys);
                for (k, mv) in m {
                    let val_str = std::str::from_utf8(mv).unwrap_or("<non-utf8>");
                    if val_str.len() <= 120 {
                        println!("        {:?} = {:?}", k, val_str);
                    } else {
                        println!(
                            "        {:?} = {:?} ... ({} bytes)",
                            k, &val_str[..80], val_str.len(),
                        );
                    }
                }
            }
            if let Some(m) = &o.meta_user {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                println!("      MetaUsr keys ({}): {:?}", m.len(), keys);
                for (k, mv) in m {
                    if mv.len() <= 120 {
                        println!("        {:?} = {:?}", k, mv);
                    } else {
                        println!(
                            "        {:?} = {:?} ... ({} bytes)",
                            k, &mv[..80], mv.len(),
                        );
                    }
                }
            }
        }
        if let Some(d) = &v.meta.del {
            println!("      DelObj: id={} mtime={}", hex::encode(d.id), d.mtime);
        }
    }
    println!("inline_data.entries={}", meta.inline_data.len());
    for (k, v) in &meta.inline_data {
        let hh = if v.len() >= 32 {
            hex::encode(&v[..32])
        } else {
            hex::encode(v)
        };
        let data_len = v.len().saturating_sub(32);
        println!(
            "  key={:?} total={} highwayhash_stored={} data_len={}",
            k, v.len(), hh, data_len,
        );
    }
    Ok(())
}

// ─────────────────────────────────────────────
// サーバー起動
// ─────────────────────────────────────────────

async fn run_server(args: ServerArgs) -> Result<()> {
    let backend = Arc::new(XlFsBackend::open(&args.data_dir).await?);
    info!(
        "silo starting data_dir={} api_addr={} console_addr={}",
        args.data_dir, args.address, args.console_address
    );

    let credentials = match (args.access_key_id, args.secret_access_key) {
        (Some(k), Some(s)) if !k.is_empty() && !s.is_empty() => {
            info!("SigV4 auth enabled: access_key_id={}", k);
            Some(Arc::new(sigv4::Credentials {
                access_key_id: k,
                secret_access_key: s,
            }))
        }
        _ => {
            warn!("no credentials configured, running in ANONYMOUS mode (all requests accepted)");
            None
        }
    };

    let state = AppState {
        backend,
        credentials,
    };
    let app = Router::new()
        .route("/", any(root_handler))
        .route("/:bucket", any(bucket_handler))
        .route("/:bucket/", any(bucket_handler))
        .route("/:bucket/*key", any(object_handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .layer(middleware::from_fn(request_log_middleware))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&args.address)
        .await
        .with_context(|| format!("bind {}", args.address))?;
    info!("API listening on {}", args.address);
    warn!("console 9001 は未実装、 9000 の S3 API のみ動作");
    axum::serve(listener, app).await?;
    Ok(())
}

/// リクエスト単位のアクセスログ。 受信時に 「start」、 応答ヘッダー確定時に
/// 「done」 を出す。 返らないリクエストは start だけが残るので、 どの API で
/// 止まったかをサーバー側から特定できる。 なお streaming GET は本体送出前に
/// done が出るため、 done が出ているのに client 側が待ち続ける場合は
/// 「応答ヘッダーは返したが本体が流れ切っていない」 と切り分けられる。
static REQ_SEQ: AtomicU64 = AtomicU64::new(0);

async fn request_log_middleware(req: AxumRequest, next: Next) -> Response {
    let id = REQ_SEQ.fetch_add(1, Ordering::Relaxed);
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().unwrap_or("").to_string();
    let clen = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();
    let sha = req
        .headers()
        .get("x-amz-content-sha256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();
    let range = req
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();
    info!(
        "req#{} start {} {}?{} req_len={} sha={} range={}",
        id, method, path, query, clen, sha, range
    );
    let t0 = Instant::now();
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    let resp_len = resp
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("-")
        .to_string();
    info!(
        "req#{} done {} {}?{} status={} resp_len={} elapsed_ms={}",
        id,
        method,
        path,
        query,
        status,
        resp_len,
        t0.elapsed().as_millis()
    );
    resp
}

/// Signature V4 検証 middleware。 credentials が未設定なら匿名で全パス、
/// 設定されていれば Authorization ヘッダを検証し NG なら S3 エラーで返す。
async fn auth_middleware(
    State(state): State<AppState>,
    req: AxumRequest,
    next: Next,
) -> Response {
    let Some(creds) = state.credentials.as_ref() else {
        return next.run(req).await;
    };
    let method = req.method().clone();
    let uri = req.uri().clone();
    let headers = req.headers().clone();
    let body_sha = headers
        .get("x-amz-content-sha256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("UNSIGNED-PAYLOAD")
        .to_string();
    let ak_want = creds.access_key_id.clone();
    let sk_want = creds.secret_access_key.clone();
    let result = sigv4::verify(&method, &uri, &headers, &body_sha, |ak| {
        if ak == ak_want {
            Some(sigv4::Credentials {
                access_key_id: ak_want.clone(),
                secret_access_key: sk_want.clone(),
            })
        } else {
            None
        }
    });
    match result {
        Ok(_signed) => next.run(req).await,
        Err(sigv4::VerifyError::MissingAuthorization) => {
            // Authorization ヘッダーが無い場合、 まず presigned URL
            // (クエリー文字列に X-Amz-Signature を載せる方式) を見る。
            // GitLab は object storage から読み戻すときにこの形を使うので、
            // ここを通さないと avatar や LFS や成果物の取得が 403 になる。
            let ak2 = creds.access_key_id.clone();
            let sk2 = creds.secret_access_key.clone();
            match sigv4::verify_presigned(&method, &uri, &headers, move |ak| {
                if ak == ak2 {
                    Some(sigv4::Credentials {
                        access_key_id: ak2.clone(),
                        secret_access_key: sk2.clone(),
                    })
                } else {
                    None
                }
            }) {
                Ok(_signed) => return next.run(req).await,
                // 署名が無い = presigned URL ではない。 匿名として続ける。
                Err(sigv4::VerifyError::MissingAuthorization) => {}
                Err(sigv4::VerifyError::ExpiredPresignedUrl) => {
                    return s3_error(
                        StatusCode::FORBIDDEN,
                        "AccessDenied",
                        "Request has expired".into(),
                        uri.path().to_string(),
                    );
                }
                Err(sigv4::VerifyError::UnknownAccessKey(k)) => {
                    return s3_error(
                        StatusCode::FORBIDDEN,
                        "InvalidAccessKeyId",
                        format!("unknown access key: {}", k),
                        uri.path().to_string(),
                    );
                }
                Err(sigv4::VerifyError::SignatureMismatch) => {
                    return s3_error(
                        StatusCode::FORBIDDEN,
                        "SignatureDoesNotMatch",
                        "the request signature does not match the one calculated by silo".into(),
                        uri.path().to_string(),
                    );
                }
                Err(e) => {
                    return s3_error(
                        StatusCode::BAD_REQUEST,
                        "InvalidRequest",
                        format!("presigned url: {}", e),
                        uri.path().to_string(),
                    );
                }
            }
            // 認証ヘッダーが無い匿名リクエスト → bucket policy を評価して該当なら通す。
            if is_anonymous_request_allowed(&state, &method, uri.path(), uri.query().unwrap_or(""))
                .await
            {
                return next.run(req).await;
            }
            s3_error(
                StatusCode::FORBIDDEN,
                "AccessDenied",
                "authorization required".into(),
                uri.path().to_string(),
            )
        }
        Err(sigv4::VerifyError::UnknownAccessKey(k)) => s3_error(
            StatusCode::FORBIDDEN,
            "InvalidAccessKeyId",
            format!("unknown access key: {}", k),
            uri.path().to_string(),
        ),
        Err(sigv4::VerifyError::SignatureMismatch) => s3_error(
            StatusCode::FORBIDDEN,
            "SignatureDoesNotMatch",
            "the request signature does not match the one calculated by silo".into(),
            uri.path().to_string(),
        ),
        Err(e) => s3_error(
            StatusCode::BAD_REQUEST,
            "InvalidRequest",
            format!("{}", e),
            uri.path().to_string(),
        ),
    }
}

/// 匿名リクエスト (SigV4 header 無し) を bucket policy で通すか判定する。
/// 管理系 sub-resource (`?policy` / `?tagging` / `?acl` / `?versioning` / `?cors` /
/// `?lifecycle` / `?notification` / `?replication` / `?website` / `?logging` /
/// `?encryption`) は policy 評価しない (常に認証必須)。
async fn is_anonymous_request_allowed(
    state: &AppState,
    method: &Method,
    path: &str,
    query: &str,
) -> bool {
    // ?<flag> or ?<flag>=... どちらも拾う
    let has_flag = |flag: &str| {
        query.split('&').any(|kv| {
            let k = kv.split_once('=').map(|(a, _)| a).unwrap_or(kv);
            k == flag
        })
    };
    let admin_flags = [
        "policy",
        "tagging",
        "acl",
        "versioning",
        "cors",
        "lifecycle",
        "notification",
        "replication",
        "website",
        "logging",
        "encryption",
    ];
    if admin_flags.iter().any(|f| has_flag(f)) {
        return false;
    }
    let (bucket_opt, key_opt) = split_bucket_key(path);
    let Some(bucket) = bucket_opt else {
        return false;
    };
    let action = match infer_s3_action(method, key_opt.is_some(), path, query) {
        Some(a) => a,
        None => return false,
    };
    let policy_bytes = match state.backend.get_bucket_policy(&bucket).await {
        Ok(Some(b)) => b,
        _ => return false,
    };
    is_anonymous_action_allowed(&policy_bytes, action, &bucket, key_opt.as_deref())
}

#[derive(Clone)]
struct AppState {
    backend: Arc<XlFsBackend>,
    credentials: Option<Arc<sigv4::Credentials>>,
}

// ─────────────────────────────────────────────
// ルーティング
// ─────────────────────────────────────────────

async fn root_handler(State(state): State<AppState>, method: Method) -> Response {
    match method {
        Method::GET => list_all_my_buckets(state).await,
        _ => not_implemented(),
    }
}

async fn bucket_handler(
    State(state): State<AppState>,
    method: Method,
    AxumPath(bucket): AxumPath<String>,
    Query(query): Query<BucketQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match method {
        Method::GET => {
            if query.tagging.is_some() {
                get_bucket_tagging_handler(state, bucket).await
            } else if query.policy.is_some() {
                get_bucket_policy_handler(state, bucket).await
            } else if query.versioning.is_some() {
                get_bucket_versioning_handler(state, bucket).await
            } else if query.location.is_some() {
                get_bucket_location(state, bucket).await
            } else if query.versions.is_some() {
                list_object_versions(state, bucket, query).await
            } else if query.uploads.is_some() {
                list_multipart_uploads_handler(state, bucket, query).await
            } else if query.list_type.as_deref() == Some("2") {
                list_objects_v2(state, bucket, query).await
            } else {
                list_objects_v1(state, bucket, query).await
            }
        }
        Method::POST => {
            if query.delete.is_some() {
                multi_object_delete(state, bucket, headers, body).await
            } else {
                not_implemented()
            }
        }
        Method::PUT => {
            if query.tagging.is_some() {
                put_bucket_tagging_handler(state, bucket, body).await
            } else if query.policy.is_some() {
                put_bucket_policy_handler(state, bucket, body).await
            } else if query.versioning.is_some() {
                put_bucket_versioning_handler(state, bucket, body).await
            } else {
                create_bucket(state, bucket).await
            }
        }
        Method::HEAD => head_bucket(state, bucket).await,
        Method::DELETE => {
            if query.tagging.is_some() {
                delete_bucket_tagging_handler(state, bucket).await
            } else if query.policy.is_some() {
                delete_bucket_policy_handler(state, bucket).await
            } else {
                delete_bucket(state, bucket).await
            }
        }
        _ => not_implemented(),
    }
}

async fn object_handler(
    State(state): State<AppState>,
    method: Method,
    AxumPath((bucket, key)): AxumPath<(String, String)>,
    Query(query): Query<ObjectQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    match method {
        Method::PUT => {
            // ?tagging: PutObjectTagging (body に Tagging XML)。 他のフラグより優先。
            if query.tagging.is_some() {
                return put_object_tagging_handler(state, bucket, key, body).await;
            }
            // CopyObject / UploadPartCopy: PUT with x-amz-copy-source header (body は空)。
            // partNumber + uploadId が付いていれば UploadPartCopy (multipart 内の 1 part を別 object から流用)。
            let copy_src = headers
                .get("x-amz-copy-source")
                .and_then(|v| v.to_str().ok())
                .map(String::from);
            let copy_range = headers
                .get("x-amz-copy-source-range")
                .and_then(|v| v.to_str().ok())
                .map(String::from);
            if let (Some(cs), Some(part), Some(uid)) = (
                copy_src.as_ref(),
                query.part_number,
                query.upload_id.as_ref(),
            ) {
                upload_part_copy_handler(state, uid.clone(), part, cs.clone(), copy_range).await
            } else if let Some(cs) = copy_src {
                copy_object(state, bucket, key, cs, headers).await
            } else if let (Some(part), Some(uid)) = (query.part_number, query.upload_id.as_ref()) {
                upload_part(state, uid.clone(), part, headers, body).await
            } else {
                put_object(state, bucket, key, headers, body).await
            }
        }
        Method::POST => {
            if query.uploads.is_some() {
                init_multipart_upload(state, bucket, key, headers).await
            } else if let Some(uid) = query.upload_id.as_ref() {
                complete_multipart_upload(state, bucket, key, uid.clone(), body).await
            } else {
                not_implemented()
            }
        }
        Method::GET => {
            if query.tagging.is_some() {
                get_object_tagging_handler(state, bucket, key).await
            } else if let Some(uid) = query.upload_id.as_ref() {
                list_parts_handler(state, bucket, key, uid.clone(), query).await
            } else if query.attributes.is_some() {
                get_object_attributes(state, bucket, key, headers).await
            } else {
                let vid = query.version_id.clone();
                get_object(state, bucket, key, headers, false, vid).await
            }
        }
        Method::HEAD => {
            if query.attributes.is_some() {
                get_object_attributes(state, bucket, key, headers).await
            } else {
                let vid = query.version_id.clone();
                get_object(state, bucket, key, headers, true, vid).await
            }
        }
        Method::DELETE => {
            if query.tagging.is_some() {
                delete_object_tagging_handler(state, bucket, key).await
            } else if let Some(uid) = query.upload_id.as_ref() {
                abort_multipart_upload(state, uid.clone()).await
            } else {
                delete_object(state, bucket, key, query.version_id.clone()).await
            }
        }
        _ => not_implemented(),
    }
}

#[derive(Debug, Deserialize)]
struct ObjectQuery {
    /// `?uploads` は InitiateMultipartUpload のフラグ (POST)。
    uploads: Option<String>,
    /// `?uploadId=X` は UploadPart / CompleteMultipartUpload / AbortMultipartUpload / ListParts の id。
    #[serde(rename = "uploadId")]
    upload_id: Option<String>,
    /// `?partNumber=N` は UploadPart / UploadPartCopy のパート番号。
    #[serde(rename = "partNumber")]
    part_number: Option<u32>,
    /// `?attributes` は GetObjectAttributes のフラグ (S3 標準、 header `x-amz-object-attributes` で属性を指定)。
    attributes: Option<String>,
    /// ListParts の pagination cursor (この番号より大きい part_number を返す)。
    #[serde(rename = "part-number-marker")]
    part_number_marker: Option<u32>,
    /// ListParts の最大件数。 default 1000。
    #[serde(rename = "max-parts")]
    max_parts: Option<u32>,
    /// `?tagging` は GetObjectTagging / PutObjectTagging / DeleteObjectTagging のフラグ。
    /// serde は値なしの query キー (`?tagging`) も Some("") で拾う。
    tagging: Option<String>,
    /// `?versionId=X` は特定バージョンの GET / HEAD / DELETE / TAG を指定する (M12)。
    #[serde(rename = "versionId")]
    version_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BucketQuery {
    #[serde(rename = "list-type")]
    list_type: Option<String>,
    /// `?location=` は GetBucketLocation のフラグ。 mcli/boto3 の alias probe で使われる。
    /// serde は値なしの query キー (`?location`) も Some("") で拾う。
    location: Option<String>,
    /// `?versions=` は ListObjectVersions のフラグ。 mcli rb --force / rm --recursive の probe で使う。
    versions: Option<String>,
    /// `?delete=` は POST Multi-Object Delete のフラグ。 body に <Delete><Object><Key>...</Key></Object>... が入る。
    delete: Option<String>,
    /// `?uploads` は ListMultipartUploads のフラグ。 in-progress な multipart 一覧を返す。
    uploads: Option<String>,
    prefix: Option<String>,
    delimiter: Option<String>,
    #[serde(rename = "continuation-token")]
    continuation_token: Option<String>,
    /// v1 ListObjects の pagination marker (v2 の continuation-token とは別、 rclone / boto3 一部が使う)。
    marker: Option<String>,
    /// ListMultipartUploads の pagination marker (key ベース)。
    #[serde(rename = "key-marker")]
    key_marker: Option<String>,
    /// ListMultipartUploads の pagination marker (upload-id ベース)。
    #[serde(rename = "upload-id-marker")]
    upload_id_marker: Option<String>,
    /// ListMultipartUploads の最大件数。 default 1000。
    #[serde(rename = "max-uploads")]
    max_uploads: Option<usize>,
    #[serde(rename = "max-keys")]
    max_keys: Option<usize>,
    #[serde(rename = "start-after")]
    start_after: Option<String>,
    #[serde(rename = "encoding-type")]
    encoding_type: Option<String>,
    /// `?tagging` は GetBucketTagging / PutBucketTagging / DeleteBucketTagging のフラグ。
    tagging: Option<String>,
    /// `?policy` は GetBucketPolicy / PutBucketPolicy / DeleteBucketPolicy のフラグ。
    policy: Option<String>,
    /// `?versioning` は GetBucketVersioning / PutBucketVersioning のフラグ (DELETE 非対応)。
    versioning: Option<String>,
}

// ─────────────────────────────────────────────
// XML 応答型
// ─────────────────────────────────────────────

const S3_NS: &str = "http://s3.amazonaws.com/doc/2006-03-01/";

#[derive(Serialize)]
#[serde(rename = "ListAllMyBucketsResult")]
struct ListAllMyBucketsResult {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "Owner")]
    owner: Owner,
    #[serde(rename = "Buckets")]
    buckets: BucketsList,
}

#[derive(Serialize)]
struct Owner {
    #[serde(rename = "ID")]
    id: String,
    #[serde(rename = "DisplayName")]
    display_name: String,
}

#[derive(Serialize)]
struct BucketsList {
    #[serde(rename = "Bucket")]
    buckets: Vec<BucketEntry>,
}

#[derive(Serialize)]
struct BucketEntry {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "CreationDate")]
    creation_date: String,
}

#[derive(Serialize)]
#[serde(rename = "ListBucketResult")]
struct ListBucketResultV2 {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Prefix")]
    prefix: String,
    #[serde(rename = "KeyCount")]
    key_count: usize,
    #[serde(rename = "MaxKeys")]
    max_keys: usize,
    #[serde(rename = "IsTruncated")]
    is_truncated: bool,
    #[serde(rename = "ContinuationToken", skip_serializing_if = "Option::is_none")]
    continuation_token: Option<String>,
    #[serde(rename = "NextContinuationToken", skip_serializing_if = "Option::is_none")]
    next_continuation_token: Option<String>,
    #[serde(rename = "Contents", default, skip_serializing_if = "Vec::is_empty")]
    contents: Vec<ContentEntry>,
    #[serde(
        rename = "CommonPrefixes",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    common_prefixes: Vec<CommonPrefixEntry>,
}

#[derive(Serialize)]
struct ContentEntry {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "LastModified")]
    last_modified: String,
    #[serde(rename = "ETag")]
    etag: String,
    #[serde(rename = "Size")]
    size: u64,
    #[serde(rename = "StorageClass")]
    storage_class: &'static str,
}

#[derive(Serialize)]
struct CommonPrefixEntry {
    #[serde(rename = "Prefix")]
    prefix: String,
}

/// ListObjectVersions (?versions=) 応答。 silo-rust は versioning 未対応なので、 各 object を
/// 単一の current version (VersionId=null, IsLatest=true) として返す。
#[derive(Serialize)]
#[serde(rename = "ListVersionsResult")]
struct ListVersionsResult {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Prefix")]
    prefix: String,
    #[serde(rename = "KeyMarker")]
    key_marker: String,
    #[serde(rename = "VersionIdMarker")]
    version_id_marker: String,
    #[serde(rename = "MaxKeys")]
    max_keys: usize,
    #[serde(rename = "IsTruncated")]
    is_truncated: bool,
    #[serde(rename = "Version", default, skip_serializing_if = "Vec::is_empty")]
    versions: Vec<VersionEntry>,
    #[serde(
        rename = "DeleteMarker",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    delete_markers: Vec<DeleteMarkerEntry>,
    #[serde(
        rename = "CommonPrefixes",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    common_prefixes: Vec<CommonPrefixEntry>,
}

#[derive(Serialize)]
struct VersionEntry {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "VersionId")]
    version_id: String,
    #[serde(rename = "IsLatest")]
    is_latest: bool,
    #[serde(rename = "LastModified")]
    last_modified: String,
    #[serde(rename = "ETag")]
    etag: String,
    #[serde(rename = "Size")]
    size: u64,
    #[serde(rename = "StorageClass")]
    storage_class: &'static str,
}

/// M12: ListObjectVersions 応答内の Delete Marker エントリ。
#[derive(Serialize)]
struct DeleteMarkerEntry {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "VersionId")]
    version_id: String,
    #[serde(rename = "IsLatest")]
    is_latest: bool,
    #[serde(rename = "LastModified")]
    last_modified: String,
}

/// Multi-Object Delete のリクエスト body (POST /:bucket?delete=)。
/// `<Delete><Object><Key>...</Key></Object>...</Delete>` を parse する。
#[derive(Debug, Deserialize)]
struct DeleteRequest {
    #[serde(rename = "Object", default)]
    objects: Vec<DeleteRequestObject>,
    #[serde(rename = "Quiet", default)]
    #[allow(dead_code)]
    quiet: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct DeleteRequestObject {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "VersionId", default)]
    version_id: Option<String>,
}

/// Multi-Object Delete のレスポンス。
#[derive(Serialize)]
#[serde(rename = "DeleteResult")]
struct DeleteResult {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "Deleted", default, skip_serializing_if = "Vec::is_empty")]
    deleted: Vec<DeletedItem>,
    #[serde(rename = "Error", default, skip_serializing_if = "Vec::is_empty")]
    errors: Vec<DeleteError>,
}

#[derive(Serialize)]
struct DeletedItem {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "VersionId", skip_serializing_if = "Option::is_none")]
    version_id: Option<String>,
    #[serde(rename = "DeleteMarker", skip_serializing_if = "Option::is_none")]
    delete_marker: Option<bool>,
    #[serde(rename = "DeleteMarkerVersionId", skip_serializing_if = "Option::is_none")]
    delete_marker_version_id: Option<String>,
}

#[derive(Serialize)]
struct DeleteError {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "Code")]
    code: &'static str,
    #[serde(rename = "Message")]
    message: String,
}

#[derive(Serialize)]
#[serde(rename = "InitiateMultipartUploadResult")]
struct InitiateMultipartUploadResult {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "Bucket")]
    bucket: String,
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "UploadId")]
    upload_id: String,
}

#[derive(Debug, Deserialize)]
struct CompleteMultipartUpload {
    #[serde(rename = "Part", default)]
    parts: Vec<CompletePart>,
}

#[derive(Debug, Deserialize)]
struct CompletePart {
    #[serde(rename = "PartNumber")]
    part_number: u32,
    #[serde(rename = "ETag")]
    etag: String,
}

#[derive(Serialize)]
#[serde(rename = "CompleteMultipartUploadResult")]
struct CompleteMultipartUploadResult {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "Location")]
    location: String,
    #[serde(rename = "Bucket")]
    bucket: String,
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "ETag")]
    etag: String,
}

#[derive(Serialize)]
#[serde(rename = "Error")]
struct ErrorResponse {
    #[serde(rename = "Code")]
    code: &'static str,
    #[serde(rename = "Message")]
    message: String,
    #[serde(rename = "Resource")]
    resource: String,
    #[serde(rename = "RequestId")]
    request_id: String,
}

// ─────────────────────────────────────────────
// ハンドラー本体
// ─────────────────────────────────────────────

async fn list_all_my_buckets(state: AppState) -> Response {
    match state.backend.list_buckets().await {
        Ok(bs) => {
            let body = ListAllMyBucketsResult {
                xmlns: S3_NS,
                owner: Owner {
                    id: "silo".into(),
                    display_name: "silo".into(),
                },
                buckets: BucketsList {
                    buckets: bs
                        .into_iter()
                        .map(|b| BucketEntry {
                            name: b.name,
                            creation_date: rfc3339(&b.creation_date),
                        })
                        .collect(),
                },
            };
            xml_response(StatusCode::OK, &body)
        }
        Err(e) => internal_error(e),
    }
}

async fn create_bucket(state: AppState, bucket: String) -> Response {
    match state.backend.create_bucket(&bucket).await {
        Ok(_) => {
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                header::LOCATION,
                HeaderValue::from_str(&format!("/{}", bucket)).unwrap(),
            );
            resp
        }
        Err(StoreError::AlreadyExists) => s3_error(
            StatusCode::CONFLICT,
            "BucketAlreadyOwnedByYou",
            format!("bucket {} already exists", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn head_bucket(state: AppState, bucket: String) -> Response {
    match state.backend.bucket_exists(&bucket).await {
        Ok(true) => empty_response(StatusCode::OK),
        Ok(false) => empty_response(StatusCode::NOT_FOUND),
        Err(e) => internal_error(e),
    }
}

/// GetBucketLocation (GET /:bucket/?location=)。 mcli / boto3 の alias probe で使われる。
/// bucket が存在すれば LocationConstraint XML (us-east-1)、 存在しなければ 404 NoSuchBucket。
async fn get_bucket_location(state: AppState, bucket: String) -> Response {
    match state.backend.bucket_exists(&bucket).await {
        Ok(true) => {
            let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
                       <LocationConstraint xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">\
                       us-east-1</LocationConstraint>";
            let mut resp = Response::new(Body::from(xml));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/xml"),
            );
            resp
        }
        Ok(false) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e),
    }
}

async fn delete_bucket(state: AppState, bucket: String) -> Response {
    match state.backend.delete_bucket(&bucket).await {
        Ok(_) => empty_response(StatusCode::NO_CONTENT),
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(StoreError::BucketNotEmpty) => s3_error(
            StatusCode::CONFLICT,
            "BucketNotEmpty",
            format!("bucket {} is not empty", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn list_objects_v2(state: AppState, bucket: String, q: BucketQuery) -> Response {
    let prefix = q.prefix.unwrap_or_default();
    let max_keys = q.max_keys.unwrap_or(1000);
    let delimiter = q.delimiter.unwrap_or_default();
    let ct = q.continuation_token.clone();
    // ContinuationToken が無ければ StartAfter を続き位置として扱う (S3 の振る舞い)。
    let resume = ct.clone().or_else(|| q.start_after.clone());
    match state
        .backend
        .list_objects(&bucket, &prefix, &delimiter, max_keys, resume.as_deref(), false)
        .await
    {
        Ok(page) => {
            let body = ListBucketResultV2 {
                xmlns: S3_NS,
                name: bucket.clone(),
                prefix,
                key_count: page.objects.len() + page.common_prefixes.len(),
                max_keys,
                is_truncated: page.is_truncated,
                continuation_token: ct,
                next_continuation_token: page.next_continuation_token,
                contents: page
                    .objects
                    .into_iter()
                    .map(|o| ContentEntry {
                        key: o.key,
                        last_modified: rfc3339(&o.last_modified),
                        etag: format!("\"{}\"", o.etag),
                        size: o.size,
                        storage_class: "STANDARD",
                    })
                    .collect(),
                common_prefixes: page
                    .common_prefixes
                    .into_iter()
                    .map(|p| CommonPrefixEntry { prefix: p })
                    .collect(),
            };
            let _ = q.encoding_type;
            xml_response(StatusCode::OK, &body)
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

/// ListObjectVersions (?versions=) の handler。
/// M12: backend の list_object_versions を呼び、 xl.meta の全 versions (Object と Delete Marker) を展開する。
async fn list_object_versions(state: AppState, bucket: String, q: BucketQuery) -> Response {
    let prefix = q.prefix.unwrap_or_default();
    let max_keys = q.max_keys.unwrap_or(1000);
    let delimiter = q.delimiter.unwrap_or_default();
    match state
        .backend
        .list_object_versions(&bucket, &prefix, &delimiter, max_keys)
        .await
    {
        Ok(page) => {
            let mut versions: Vec<VersionEntry> = Vec::new();
            let mut delete_markers: Vec<DeleteMarkerEntry> = Vec::new();
            for v in page.versions {
                let vid = if v.version_id.is_empty() {
                    "null".to_string()
                } else {
                    v.version_id
                };
                if v.is_delete_marker {
                    delete_markers.push(DeleteMarkerEntry {
                        key: v.key,
                        version_id: vid,
                        is_latest: v.is_latest,
                        last_modified: rfc3339(&v.last_modified),
                    });
                } else {
                    versions.push(VersionEntry {
                        key: v.key,
                        version_id: vid,
                        is_latest: v.is_latest,
                        last_modified: rfc3339(&v.last_modified),
                        etag: format!("\"{}\"", v.etag),
                        size: v.size,
                        storage_class: "STANDARD",
                    });
                }
            }
            let body = ListVersionsResult {
                xmlns: S3_NS,
                name: bucket.clone(),
                prefix,
                key_marker: String::new(),
                version_id_marker: String::new(),
                max_keys,
                is_truncated: page.is_truncated,
                versions,
                delete_markers,
                common_prefixes: page
                    .common_prefixes
                    .into_iter()
                    .map(|p| CommonPrefixEntry { prefix: p })
                    .collect(),
            };
            xml_response(StatusCode::OK, &body)
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

/// Multi-Object Delete (POST /:bucket?delete=)。 body の XML を parse して各 key を削除。
/// mcli rm --recursive の実際の削除 API。
async fn multi_object_delete(
    state: AppState,
    bucket: String,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let raw = match axum::body::to_bytes(body, 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return internal_error(anyhow::anyhow!("read body: {}", e)),
    };
    // Content-MD5 header 検証 (M9): S3 標準で Multi-Object Delete は Content-MD5 必須、
    // header 未送信は許容 (mcli は送らない場合もある) だが、 送信されたら厳格に検証する。
    if let Err(resp) = verify_content_md5(&headers, raw.as_ref(), &format!("/{}", bucket)) {
        return resp;
    }
    let req: DeleteRequest = match quick_xml::de::from_reader(raw.as_ref()) {
        Ok(r) => r,
        Err(e) => {
            return s3_error(
                StatusCode::BAD_REQUEST,
                "MalformedXML",
                format!("parse Delete request: {}", e),
                format!("/{}", bucket),
            );
        }
    };
    let mut deleted = Vec::new();
    let mut errors = Vec::new();
    for obj in req.objects {
        let requested_vid = obj.version_id.clone();
        match state
            .backend
            .delete_object(&bucket, &obj.key, requested_vid.as_deref())
            .await
        {
            Ok(res) => {
                // 応答を DeleteObjectResult に応じて分岐する:
                // - requested_vid=Some + res.delete_marker=false: 通常バージョンの hard delete
                //     → <Deleted><Key/><VersionId>...</VersionId></Deleted>
                // - requested_vid=Some + res.delete_marker=true: Delete Marker の hard delete
                //     → <Deleted><Key/><VersionId>...</VersionId>
                //         <DeleteMarker>true</DeleteMarker>
                //         <DeleteMarkerVersionId>...</DeleteMarkerVersionId></Deleted>
                // - requested_vid=None: 新規 Delete Marker 追加
                //     → <Deleted><Key/><DeleteMarker>true</DeleteMarker>
                //         <DeleteMarkerVersionId>...</DeleteMarkerVersionId></Deleted>
                let (version_id_out, delete_marker_out, dm_vid_out) =
                    match (&requested_vid, res.delete_marker) {
                        (Some(vid), false) => (Some(vid.clone()), None, None),
                        (Some(vid), true) => (
                            Some(vid.clone()),
                            Some(true),
                            Some(res.version_id.clone()),
                        ),
                        (None, _) => (None, Some(true), Some(res.version_id.clone())),
                    };
                deleted.push(DeletedItem {
                    key: obj.key.clone(),
                    version_id: version_id_out,
                    delete_marker: delete_marker_out,
                    delete_marker_version_id: dm_vid_out,
                });
            }
            Err(StoreError::NotFound) => {
                // S3 は NotFound を「削除成功」扱いする (idempotent)
                deleted.push(DeletedItem {
                    key: obj.key.clone(),
                    version_id: requested_vid,
                    delete_marker: None,
                    delete_marker_version_id: None,
                });
            }
            Err(e) => errors.push(DeleteError {
                key: obj.key.clone(),
                code: "InternalError",
                message: format!("{}", e),
            }),
        }
    }
    let resp = DeleteResult {
        xmlns: S3_NS,
        deleted,
        errors,
    };
    xml_response(StatusCode::OK, &resp)
}

// ─────────────────────────────────────────────
// multipart upload handlers
// ─────────────────────────────────────────────

async fn init_multipart_upload(
    state: AppState,
    bucket: String,
    key: String,
    headers: HeaderMap,
) -> Response {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream");
    match state
        .backend
        .init_multipart_upload(&bucket, &key, content_type)
        .await
    {
        Ok(upload_id) => {
            let body = InitiateMultipartUploadResult {
                xmlns: S3_NS,
                bucket: bucket.clone(),
                key: key.clone(),
                upload_id,
            };
            xml_response(StatusCode::OK, &body)
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}/{}", bucket, key),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn upload_part(
    state: AppState,
    upload_id: String,
    part_number: u32,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let raw = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(b) => b,
        Err(e) => return internal_error(anyhow::anyhow!("read body: {}", e)),
    };
    // aws-chunked strip (put_object と同じロジック)
    let content_sha = headers
        .get("x-amz-content-sha256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let bytes: Vec<u8> = if content_sha.starts_with("STREAMING-") {
        match strip_aws_chunked(&raw) {
            Ok(v) => v,
            Err(e) => {
                return s3_error(
                    StatusCode::BAD_REQUEST,
                    "InvalidRequest",
                    format!("aws-chunked parse: {}", e),
                    String::new(),
                );
            }
        }
    } else {
        raw.to_vec()
    };
    // Content-MD5 header 検証 (M9)。 aws-chunked は strip 後の payload で md5 を計算する。
    if let Err(resp) = verify_content_md5(&headers, &bytes, "") {
        return resp;
    }
    match state
        .backend
        .upload_part(&upload_id, part_number, &bytes)
        .await
    {
        Ok(etag) => {
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                header::ETAG,
                HeaderValue::from_str(&format!("\"{}\"", etag)).unwrap(),
            );
            resp
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchUpload",
            format!("upload {} not found", upload_id),
            String::new(),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn complete_multipart_upload(
    state: AppState,
    bucket: String,
    key: String,
    upload_id: String,
    body: Body,
) -> Response {
    let raw = match axum::body::to_bytes(body, 16 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return internal_error(anyhow::anyhow!("read body: {}", e)),
    };
    let req: CompleteMultipartUpload = match quick_xml::de::from_reader(raw.as_ref()) {
        Ok(r) => r,
        Err(e) => {
            return s3_error(
                StatusCode::BAD_REQUEST,
                "MalformedXML",
                format!("parse CompleteMultipartUpload: {}", e),
                format!("/{}/{}", bucket, key),
            );
        }
    };
    let parts: Vec<(u32, String)> = req
        .parts
        .into_iter()
        .map(|p| (p.part_number, p.etag))
        .collect();
    match state
        .backend
        .complete_multipart_upload(&upload_id, &parts)
        .await
    {
        Ok(etag) => {
            let resp_body = CompleteMultipartUploadResult {
                xmlns: S3_NS,
                location: format!("/{}/{}", bucket, key),
                bucket: bucket.clone(),
                key: key.clone(),
                etag: format!("\"{}\"", etag),
            };
            xml_response(StatusCode::OK, &resp_body)
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchUpload",
            format!("upload {} not found", upload_id),
            format!("/{}/{}", bucket, key),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn abort_multipart_upload(state: AppState, upload_id: String) -> Response {
    match state.backend.abort_multipart_upload(&upload_id).await {
        Ok(_) => empty_response(StatusCode::NO_CONTENT),
        // idempotent: 既に abort 済 or 存在しない場合も 204
        Err(StoreError::NotFound) => empty_response(StatusCode::NO_CONTENT),
        Err(e) => internal_error(e.into()),
    }
}

async fn put_object(
    state: AppState,
    bucket: String,
    key: String,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let raw = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(b) => b,
        Err(e) => return internal_error(anyhow::anyhow!("read body: {}", e)),
    };
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    // aws-chunked encoding (mcli / minio-go / aws-sdk が使う既定形式) を strip する。
    // x-amz-content-sha256 が STREAMING-... で始まる場合、 body は
    //   <hex-size>;chunk-signature=...\r\n<data>\r\n<hex-size>;chunk-signature=...\r\n<data>\r\n0;chunk-signature=...\r\n\r\n
    // の形式で送られてくる。 各チャンクの chunk-signature 検証は M7 以降で対応、
    // 現状は data 部だけ抽出する。
    let content_sha = headers
        .get("x-amz-content-sha256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let bytes: Vec<u8> = if content_sha.starts_with("STREAMING-") {
        match strip_aws_chunked(&raw) {
            Ok(v) => v,
            Err(e) => {
                return s3_error(
                    StatusCode::BAD_REQUEST,
                    "InvalidRequest",
                    format!("aws-chunked parse: {}", e),
                    format!("/{}/{}", bucket, key),
                );
            }
        }
    } else {
        raw.to_vec()
    };
    // Content-MD5 header 検証 (M9)。 aws-chunked は strip 後の payload で md5 を計算する
    // (Content-MD5 は元 body ではなく実 data に対するハッシュなので)。
    if let Err(resp) = verify_content_md5(&headers, &bytes, &format!("/{}/{}", bucket, key)) {
        return resp;
    }
    // If-Match / If-None-Match による条件付き PUT (RFC 7232)
    // - `If-None-Match: *`  → 排他作成 (既存があれば 412)
    // - `If-Match: *`       → 更新のみ (既存が無ければ 412)
    // - `If-Match: <etag>`  → 期待版と一致しないと 412
    if headers.contains_key("if-match") || headers.contains_key("if-none-match") {
        let existing_etag = match state.backend.get_object(&bucket, &key).await {
            Ok(o) => Some(o.etag),
            Err(StoreError::NotFound) => None,
            Err(e) => return internal_error(e.into()),
        };
        if matches!(
            evaluate_put_preconditions(&headers, existing_etag.as_deref()),
            PreconditionOutcome::PreconditionFailed
        ) {
            return precondition_failed_response(&bucket, &key);
        }
    }
    match state
        .backend
        .put_object(&bucket, &key, &bytes, &content_type)
        .await
    {
        Ok(res) => {
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                header::ETAG,
                HeaderValue::from_str(&format!("\"{}\"", res.etag)).unwrap(),
            );
            if !res.version_id.is_empty() {
                if let Ok(v) = HeaderValue::from_str(&res.version_id) {
                    resp.headers_mut().insert("x-amz-version-id", v);
                }
            }
            resp
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}/{}", bucket, key),
        ),
        Err(e) => internal_error(e.into()),
    }
}

/// aws-chunked (`STREAMING-AWS4-HMAC-SHA256-PAYLOAD`) の body から実 payload を抽出する。
/// 各 chunk は `<hex-size>;chunk-signature=...\r\n<data>\r\n` の繰り返し、 終端は size=0。
/// chunk-signature の検証は現状 skip (M7 で対応予定)。
fn strip_aws_chunked(body: &[u8]) -> Result<Vec<u8>, anyhow::Error> {
    let mut out = Vec::with_capacity(body.len());
    let mut pos = 0usize;
    while pos < body.len() {
        // chunk header (SIZE;chunk-signature=...) の終わりを示す CRLF を探す
        let rest = &body[pos..];
        let crlf = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| anyhow::anyhow!("chunk header missing CRLF"))?;
        let header = std::str::from_utf8(&rest[..crlf])
            .map_err(|_| anyhow::anyhow!("non-utf8 chunk header"))?;
        let size_str = header.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(size_str, 16)
            .map_err(|e| anyhow::anyhow!("bad chunk size {:?}: {}", size_str, e))?;
        pos += crlf + 2;
        if chunk_size == 0 {
            break; // 終端 chunk (trailer は無視)
        }
        if pos + chunk_size > body.len() {
            return Err(anyhow::anyhow!(
                "chunk data truncated: need {} bytes at offset {}, have {}",
                chunk_size,
                pos,
                body.len() - pos
            ));
        }
        out.extend_from_slice(&body[pos..pos + chunk_size]);
        pos += chunk_size;
        // chunk data 末尾の \r\n
        if body.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    Ok(out)
}

async fn get_object(
    state: AppState,
    bucket: String,
    key: String,
    headers: HeaderMap,
    head_only: bool,
    version_id: Option<String>,
) -> Response {
    let range = parse_range_header(&headers);
    // Range も HEAD もなければ streaming path (200 MB+ の大 file GET で OOM 回避)
    if range.is_none() && !head_only {
        match state.backend.get_object_stream(&bucket, &key, version_id.as_deref()).await {
            Ok((head, stream)) => {
                match evaluate_get_preconditions(&headers, &head.etag, &head.last_modified) {
                    PreconditionOutcome::NotModified => {
                        return not_modified_response(&head.etag, &head.last_modified);
                    }
                    PreconditionOutcome::PreconditionFailed => {
                        return precondition_failed_response(&bucket, &key);
                    }
                    PreconditionOutcome::Pass => {}
                }
                let mut resp = Response::new(Body::from_stream(stream));
                *resp.status_mut() = StatusCode::OK;
                let h = resp.headers_mut();
                h.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_str(&head.content_type).unwrap(),
                );
                h.insert(header::CONTENT_LENGTH, HeaderValue::from(head.size));
                h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                h.insert(
                    header::ETAG,
                    HeaderValue::from_str(&format!("\"{}\"", head.etag)).unwrap(),
                );
                h.insert(
                    header::LAST_MODIFIED,
                    HeaderValue::from_str(
                        &head.last_modified
                            .format("%a, %d %b %Y %H:%M:%S GMT")
                            .to_string(),
                    )
                    .unwrap(),
                );
                if !head.version_id.is_empty() {
                    if let Ok(v) = HeaderValue::from_str(&head.version_id) {
                        h.insert("x-amz-version-id", v);
                    }
                }
                return resp;
            }
            Err(StoreError::NotFound) => {
                return s3_error(
                    StatusCode::NOT_FOUND,
                    "NoSuchKey",
                    format!("object {}/{} not found", bucket, key),
                    format!("/{}/{}", bucket, key),
                );
            }
            Err(StoreError::DeleteMarker { version_id: vid }) => {
                let mut resp = s3_error(
                    StatusCode::NOT_FOUND,
                    "NoSuchKey",
                    format!("object {}/{} was deleted", bucket, key),
                    format!("/{}/{}", bucket, key),
                );
                if !vid.is_empty() {
                    if let Ok(v) = HeaderValue::from_str(&vid) {
                        resp.headers_mut().insert("x-amz-version-id", v);
                    }
                }
                resp.headers_mut().insert(
                    "x-amz-delete-marker",
                    HeaderValue::from_static("true"),
                );
                return resp;
            }
            Err(e) => return internal_error(e.into()),
        }
    }
    // Range 指定 or HEAD なら既存の全読み path (小サイズ想定、 Range 切り出しで Vec を使う)
    match state.backend.get_object_range(&bucket, &key, range, version_id.as_deref()).await {
        Ok(obj) => {
            match evaluate_get_preconditions(&headers, &obj.etag, &obj.last_modified) {
                PreconditionOutcome::NotModified => {
                    return not_modified_response(&obj.etag, &obj.last_modified);
                }
                PreconditionOutcome::PreconditionFailed => {
                    return precondition_failed_response(&bucket, &key);
                }
                PreconditionOutcome::Pass => {}
            }
            let body_len = obj.body.len() as u64;
            let is_range = range.is_some();
            let obj_version_id = obj.version_id.clone();
            let mut resp = if head_only {
                Response::new(Body::empty())
            } else {
                Response::new(Body::from(obj.body))
            };
            *resp.status_mut() = if is_range {
                StatusCode::PARTIAL_CONTENT
            } else {
                StatusCode::OK
            };
            let h = resp.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_str(&obj.content_type).unwrap(),
            );
            h.insert(header::CONTENT_LENGTH, HeaderValue::from(body_len));
            h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            h.insert(
                header::ETAG,
                HeaderValue::from_str(&format!("\"{}\"", obj.etag)).unwrap(),
            );
            h.insert(
                header::LAST_MODIFIED,
                HeaderValue::from_str(
                    &obj.last_modified
                        .format("%a, %d %b %Y %H:%M:%S GMT")
                        .to_string(),
                )
                .unwrap(),
            );
            if let Some((start, end)) = range {
                let effective_end = end.min(obj.size.saturating_sub(1));
                let cr = format!("bytes {}-{}/{}", start, effective_end, obj.size);
                h.insert(header::CONTENT_RANGE, HeaderValue::from_str(&cr).unwrap());
            }
            if !obj_version_id.is_empty() {
                if let Ok(v) = HeaderValue::from_str(&obj_version_id) {
                    h.insert("x-amz-version-id", v);
                }
            }
            resp
        }
        Err(StoreError::DeleteMarker { version_id: vid }) => {
            let mut resp = s3_error(
                StatusCode::NOT_FOUND,
                "NoSuchKey",
                format!("object {}/{} was deleted", bucket, key),
                format!("/{}/{}", bucket, key),
            );
            if !vid.is_empty() {
                if let Ok(v) = HeaderValue::from_str(&vid) {
                    resp.headers_mut().insert("x-amz-version-id", v);
                }
            }
            resp.headers_mut().insert(
                "x-amz-delete-marker",
                HeaderValue::from_static("true"),
            );
            resp
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchKey",
            format!("object {}/{} not found", bucket, key),
            format!("/{}/{}", bucket, key),
        ),
        Err(e) => internal_error(e.into()),
    }
}

/// HTTP `Range: bytes=start-end` をパースする。 `bytes=start-` (end 省略) は
/// 「end of object」 の意味で u64::MAX を代入し、 backend 側で clamp される。
/// `bytes=-N` (末尾 N バイト) は現状未対応 (None を返し 200 OK になる)。
fn parse_range_header(headers: &HeaderMap) -> Option<(u64, u64)> {
    let raw = headers.get(header::RANGE)?.to_str().ok()?;
    let raw = raw.strip_prefix("bytes=")?;
    let (start, end) = raw.split_once('-')?;
    let start_s = start.trim();
    let end_s = end.trim();
    if start_s.is_empty() {
        return None;
    }
    let start: u64 = start_s.parse().ok()?;
    let end: u64 = if end_s.is_empty() {
        u64::MAX
    } else {
        end_s.parse().ok()?
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

async fn delete_object(state: AppState, bucket: String, key: String, version_id: Option<String>) -> Response {
    match state.backend.delete_object(&bucket, &key, version_id.as_deref()).await {
        Ok(res) => {
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::NO_CONTENT;
            if !res.version_id.is_empty() {
                if let Ok(v) = HeaderValue::from_str(&res.version_id) {
                    resp.headers_mut().insert("x-amz-version-id", v);
                }
            }
            if res.delete_marker {
                resp.headers_mut().insert(
                    "x-amz-delete-marker",
                    HeaderValue::from_static("true"),
                );
            }
            resp
        }
        // S3 は「存在しないキーの DELETE」 も 204 で返す。
        Err(StoreError::NotFound) => empty_response(StatusCode::NO_CONTENT),
        Err(e) => internal_error(e.into()),
    }
}

// ─────────────────────────────────────────────
// レスポンス補助
// ─────────────────────────────────────────────

fn xml_response<T: Serialize>(status: StatusCode, body: &T) -> Response {
    match quick_xml::se::to_string(body) {
        Ok(xml) => {
            let full = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n{}", xml);
            let mut resp = Response::new(Body::from(full));
            *resp.status_mut() = status;
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/xml"),
            );
            resp
        }
        Err(e) => internal_error(anyhow::anyhow!("serialize xml: {}", e)),
    }
}

fn empty_response(status: StatusCode) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = status;
    resp
}

fn s3_error(
    status: StatusCode,
    code: &'static str,
    message: String,
    resource: String,
) -> Response {
    let body = ErrorResponse {
        code,
        message,
        resource,
        request_id: uuid_like(),
    };
    xml_response(status, &body)
}

fn internal_error(e: anyhow::Error) -> Response {
    tracing::error!("internal error: {:#}", e);
    s3_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "InternalError",
        format!("{}", e),
        String::new(),
    )
}

fn not_implemented() -> Response {
    s3_error(
        StatusCode::NOT_IMPLEMENTED,
        "NotImplemented",
        "this endpoint is not implemented yet".to_string(),
        String::new(),
    )
}

/// S3 CopyObject: dst bucket/key に src bucket/key の内容をコピーする。 body は空で header
/// `x-amz-copy-source: /srcbucket/srckey` (or `srcbucket/srckey`) で src を指定。 応答は
/// CopyObjectResult XML。 現状は src を全 memory に読んで dst に write する単純実装 (小 file 想定)。
/// 大 file の copy は multi-part copy (UploadPartCopy) を使うのが S3 標準だが、 M9 では単純実装のみ。
async fn copy_object(
    state: AppState,
    bucket: String,
    key: String,
    copy_src: String,
    headers: HeaderMap,
) -> Response {
    // x-amz-copy-source は URL-encoded で先頭に slash がつく場合とつかない場合がある
    let src = copy_src.trim_start_matches('/');
    // URL decode (キーに UTF-8 encoded 文字が入る可能性を考慮)
    let src_decoded = match percent_encoding::percent_decode_str(src).decode_utf8() {
        Ok(s) => s.to_string(),
        Err(_) => src.to_string(),
    };
    let (src_bucket, src_key) = match src_decoded.split_once('/') {
        Some((b, k)) => (b.to_string(), k.to_string()),
        None => {
            return s3_error(
                StatusCode::BAD_REQUEST,
                "InvalidArgument",
                format!("invalid x-amz-copy-source: {}", copy_src),
                format!("/{}/{}", bucket, key),
            );
        }
    };
    // src object を全 memory に読む (大 file の copy は multi-part copy で別途)
    let src_obj = match state.backend.get_object(&src_bucket, &src_key).await {
        Ok(o) => o,
        Err(StoreError::NotFound) => {
            return s3_error(
                StatusCode::NOT_FOUND,
                "NoSuchKey",
                format!("source {}/{} not found", src_bucket, src_key),
                format!("/{}/{}", bucket, key),
            );
        }
        Err(e) => return internal_error(e.into()),
    };

    // x-amz-copy-source-if-* header で src object の状態を評価する。
    match evaluate_copy_source_preconditions(&headers, &src_obj.etag, &src_obj.last_modified) {
        PreconditionOutcome::PreconditionFailed => {
            return precondition_failed_response(&bucket, &key);
        }
        PreconditionOutcome::NotModified => {
            // CopyObject の precondition では 304 は返らない仕様。 Pass 扱い。
        }
        PreconditionOutcome::Pass => {}
    }

    // dst に write (put_object の backend 実装を利用)
    match state
        .backend
        .put_object(&bucket, &key, &src_obj.body, &src_obj.content_type)
        .await
    {
        Ok(res) => {
            let now = Utc::now();
            let body = CopyObjectResult {
                xmlns: S3_NS,
                last_modified: rfc3339(&now),
                etag: format!("\"{}\"", res.etag),
            };
            let mut resp = xml_response(StatusCode::OK, &body);
            if !res.version_id.is_empty() {
                if let Ok(v) = HeaderValue::from_str(&res.version_id) {
                    resp.headers_mut().insert("x-amz-version-id", v);
                }
            }
            resp
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("dst bucket {} not found", bucket),
            format!("/{}/{}", bucket, key),
        ),
        Err(e) => internal_error(e.into()),
    }
}

#[derive(Serialize)]
#[serde(rename = "CopyObjectResult")]
struct CopyObjectResult {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "LastModified")]
    last_modified: String,
    #[serde(rename = "ETag")]
    etag: String,
}

/// S3 標準の Content-MD5 header 検証。 client が Content-MD5 header を送っていれば、
/// body の md5 を計算して base64 encode したものと比較する。 不一致なら BadDigest エラー、
/// 未送信ならスキップ (S3 では optional)。 Go 版 minio と同等の厳格モード (M9)。
///
/// Multi-Object Delete と、 mcli/aws-sdk が md5 を付けて PutObject する場合の integrity 保証。
fn verify_content_md5(
    headers: &HeaderMap,
    body: &[u8],
    resource: &str,
) -> std::result::Result<(), Response> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    let hdr = match headers.get("content-md5") {
        Some(h) => h,
        None => return Ok(()), // header 未送信は許容
    };
    let hdr_str = match hdr.to_str() {
        Ok(s) => s.trim().to_string(),
        Err(_) => {
            return Err(s3_error(
                StatusCode::BAD_REQUEST,
                "InvalidDigest",
                "Content-MD5 header is not valid UTF-8".to_string(),
                resource.to_string(),
            ));
        }
    };
    let computed_md5 = Md5::digest(body);
    let computed_b64 = B64.encode(computed_md5);
    if computed_b64 != hdr_str {
        return Err(s3_error(
            StatusCode::BAD_REQUEST,
            "BadDigest",
            format!(
                "Content-MD5 mismatch: header={} computed={}",
                hdr_str, computed_b64
            ),
            resource.to_string(),
        ));
    }
    Ok(())
}

fn rfc3339(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn uuid_like() -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(Utc::now().to_rfc3339().as_bytes());
    hex::encode(&h.finalize()[..8])
}

// ─────────────────────────────────────────────
// ListObjectsV1 / ListMultipartUploads / ListParts / UploadPartCopy / GetObjectAttributes
// (M10 群、 Go 版 minio との互換強化) — XML 型
// ─────────────────────────────────────────────

/// ListObjectsV1 (`GET /:bucket`、 `list-type` なし) 応答。
/// v2 の ContinuationToken の代わりに Marker を使う。 rclone / boto3 一部が要求する。
#[derive(Serialize)]
#[serde(rename = "ListBucketResult")]
struct ListBucketResultV1 {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Prefix")]
    prefix: String,
    #[serde(rename = "Marker")]
    marker: String,
    #[serde(rename = "NextMarker", skip_serializing_if = "Option::is_none")]
    next_marker: Option<String>,
    #[serde(rename = "MaxKeys")]
    max_keys: usize,
    #[serde(rename = "IsTruncated")]
    is_truncated: bool,
    #[serde(rename = "Contents", default, skip_serializing_if = "Vec::is_empty")]
    contents: Vec<ContentEntry>,
    #[serde(
        rename = "CommonPrefixes",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    common_prefixes: Vec<CommonPrefixEntry>,
}

/// ListMultipartUploads (`GET /:bucket?uploads`) 応答。
#[derive(Serialize)]
#[serde(rename = "ListMultipartUploadsResult")]
struct ListMultipartUploadsResult {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "Bucket")]
    bucket: String,
    #[serde(rename = "KeyMarker")]
    key_marker: String,
    #[serde(rename = "UploadIdMarker")]
    upload_id_marker: String,
    #[serde(rename = "NextKeyMarker")]
    next_key_marker: String,
    #[serde(rename = "NextUploadIdMarker")]
    next_upload_id_marker: String,
    #[serde(rename = "MaxUploads")]
    max_uploads: usize,
    #[serde(rename = "IsTruncated")]
    is_truncated: bool,
    #[serde(rename = "Prefix", default, skip_serializing_if = "String::is_empty")]
    prefix: String,
    #[serde(rename = "Upload", default, skip_serializing_if = "Vec::is_empty")]
    uploads: Vec<UploadEntry>,
}

#[derive(Serialize)]
struct UploadEntry {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "UploadId")]
    upload_id: String,
    #[serde(rename = "Initiator")]
    initiator: Owner,
    #[serde(rename = "Owner")]
    owner: Owner,
    #[serde(rename = "StorageClass")]
    storage_class: &'static str,
    #[serde(rename = "Initiated")]
    initiated: String,
}

/// ListParts (`GET /:bucket/:key?uploadId=X`) 応答。
#[derive(Serialize)]
#[serde(rename = "ListPartsResult")]
struct ListPartsResult {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "Bucket")]
    bucket: String,
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "UploadId")]
    upload_id: String,
    #[serde(rename = "PartNumberMarker")]
    part_number_marker: u32,
    #[serde(rename = "NextPartNumberMarker")]
    next_part_number_marker: u32,
    #[serde(rename = "MaxParts")]
    max_parts: u32,
    #[serde(rename = "IsTruncated")]
    is_truncated: bool,
    #[serde(rename = "StorageClass")]
    storage_class: &'static str,
    #[serde(rename = "Initiator")]
    initiator: Owner,
    #[serde(rename = "Owner")]
    owner: Owner,
    #[serde(rename = "Part", default, skip_serializing_if = "Vec::is_empty")]
    parts: Vec<PartEntry>,
}

#[derive(Serialize)]
struct PartEntry {
    #[serde(rename = "PartNumber")]
    part_number: u32,
    #[serde(rename = "LastModified")]
    last_modified: String,
    #[serde(rename = "ETag")]
    etag: String,
    #[serde(rename = "Size")]
    size: u64,
}

/// UploadPartCopy 応答 (S3 では CopyObject と区別するために CopyPartResult)。
#[derive(Serialize)]
#[serde(rename = "CopyPartResult")]
struct CopyPartResult {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "LastModified")]
    last_modified: String,
    #[serde(rename = "ETag")]
    etag: String,
}

/// GetObjectAttributes 応答。 header `x-amz-object-attributes` で指定された属性のみ返す。
#[derive(Serialize)]
#[serde(rename = "GetObjectAttributesOutput")]
struct GetObjectAttributesOutput {
    #[serde(rename = "@xmlns")]
    xmlns: &'static str,
    #[serde(rename = "ETag", skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(rename = "ObjectSize", skip_serializing_if = "Option::is_none")]
    object_size: Option<u64>,
    #[serde(rename = "StorageClass", skip_serializing_if = "Option::is_none")]
    storage_class: Option<&'static str>,
}

// ─────────────────────────────────────────────
// M10 群 handler 実装
// ─────────────────────────────────────────────

async fn list_objects_v1(state: AppState, bucket: String, q: BucketQuery) -> Response {
    let prefix = q.prefix.unwrap_or_default();
    let max_keys = q.max_keys.unwrap_or(1000);
    let delimiter = q.delimiter.unwrap_or_default();
    let marker = q.marker.clone();
    match state
        .backend
        .list_objects(&bucket, &prefix, &delimiter, max_keys, marker.as_deref(), false)
        .await
    {
        Ok(page) => {
            let next_marker = if page.is_truncated {
                page.next_continuation_token.clone()
            } else {
                None
            };
            let body = ListBucketResultV1 {
                xmlns: S3_NS,
                name: bucket.clone(),
                prefix,
                marker: marker.unwrap_or_default(),
                next_marker,
                max_keys,
                is_truncated: page.is_truncated,
                contents: page
                    .objects
                    .into_iter()
                    .map(|o| ContentEntry {
                        key: o.key,
                        last_modified: rfc3339(&o.last_modified),
                        etag: format!("\"{}\"", o.etag),
                        size: o.size,
                        storage_class: "STANDARD",
                    })
                    .collect(),
                common_prefixes: page
                    .common_prefixes
                    .into_iter()
                    .map(|p| CommonPrefixEntry { prefix: p })
                    .collect(),
            };
            let _ = q.encoding_type;
            let _ = q.start_after;
            xml_response(StatusCode::OK, &body)
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn list_multipart_uploads_handler(
    state: AppState,
    bucket: String,
    q: BucketQuery,
) -> Response {
    let prefix = q.prefix.unwrap_or_default();
    let max_uploads = q.max_uploads.unwrap_or(1000);
    match state.backend.list_multipart_uploads(&bucket, &prefix).await {
        Ok(mut uploads) => {
            let total_before = uploads.len();
            let is_truncated = total_before > max_uploads;
            uploads.truncate(max_uploads);
            let owner_of = || Owner {
                id: "silo".to_string(),
                display_name: "silo".to_string(),
            };
            let entries: Vec<UploadEntry> = uploads
                .into_iter()
                .map(|u| UploadEntry {
                    key: u.key,
                    upload_id: u.upload_id,
                    initiator: owner_of(),
                    owner: owner_of(),
                    storage_class: "STANDARD",
                    initiated: rfc3339(&u.initiated),
                })
                .collect();
            let next_key_marker = if is_truncated {
                entries.last().map(|e| e.key.clone()).unwrap_or_default()
            } else {
                String::new()
            };
            let next_upload_id_marker = if is_truncated {
                entries
                    .last()
                    .map(|e| e.upload_id.clone())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let body = ListMultipartUploadsResult {
                xmlns: S3_NS,
                bucket: bucket.clone(),
                key_marker: q.key_marker.unwrap_or_default(),
                upload_id_marker: q.upload_id_marker.unwrap_or_default(),
                next_key_marker,
                next_upload_id_marker,
                max_uploads,
                is_truncated,
                prefix,
                uploads: entries,
            };
            xml_response(StatusCode::OK, &body)
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn list_parts_handler(
    state: AppState,
    _bucket: String,
    _key: String,
    upload_id: String,
    q: ObjectQuery,
) -> Response {
    let max_parts = q.max_parts.unwrap_or(1000);
    let part_number_marker = q.part_number_marker.unwrap_or(0);
    match state.backend.list_multipart_parts(&upload_id).await {
        Ok((bucket, key, parts)) => {
            let filtered: Vec<PartInfo> = parts
                .into_iter()
                .filter(|p| p.part_number > part_number_marker)
                .collect();
            let total_before = filtered.len();
            let is_truncated = total_before > max_parts as usize;
            let truncated: Vec<PartInfo> =
                filtered.into_iter().take(max_parts as usize).collect();
            let next_marker = if is_truncated {
                truncated.last().map(|p| p.part_number).unwrap_or(0)
            } else {
                0
            };
            let owner_of = || Owner {
                id: "silo".to_string(),
                display_name: "silo".to_string(),
            };
            let body = ListPartsResult {
                xmlns: S3_NS,
                bucket,
                key,
                upload_id,
                part_number_marker,
                next_part_number_marker: next_marker,
                max_parts,
                is_truncated,
                storage_class: "STANDARD",
                initiator: owner_of(),
                owner: owner_of(),
                parts: truncated
                    .into_iter()
                    .map(|p| PartEntry {
                        part_number: p.part_number,
                        last_modified: rfc3339(&p.last_modified),
                        etag: format!("\"{}\"", p.etag),
                        size: p.size,
                    })
                    .collect(),
            };
            xml_response(StatusCode::OK, &body)
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchUpload",
            format!("upload {} not found", upload_id),
            String::new(),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn upload_part_copy_handler(
    state: AppState,
    upload_id: String,
    part_number: u32,
    copy_src: String,
    copy_range: Option<String>,
) -> Response {
    let src = copy_src.trim_start_matches('/');
    let src_decoded = match percent_encoding::percent_decode_str(src).decode_utf8() {
        Ok(s) => s.to_string(),
        Err(_) => src.to_string(),
    };
    let (src_bucket, src_key) = match src_decoded.split_once('/') {
        Some((b, k)) => (b.to_string(), k.to_string()),
        None => {
            return s3_error(
                StatusCode::BAD_REQUEST,
                "InvalidArgument",
                format!("invalid x-amz-copy-source: {}", copy_src),
                String::new(),
            );
        }
    };
    // x-amz-copy-source-range: bytes=<start>-<end>
    let range = copy_range
        .as_deref()
        .and_then(|s| s.strip_prefix("bytes="))
        .and_then(|s| {
            let (a, b) = s.split_once('-')?;
            let start: u64 = a.parse().ok()?;
            let end: u64 = b.parse().ok()?;
            Some((start, end))
        });
    match state
        .backend
        .upload_part_copy(&upload_id, part_number, &src_bucket, &src_key, range)
        .await
    {
        Ok((etag, _size, mtime)) => {
            let body = CopyPartResult {
                xmlns: S3_NS,
                last_modified: rfc3339(&mtime),
                etag: format!("\"{}\"", etag),
            };
            xml_response(StatusCode::OK, &body)
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchKey",
            format!(
                "source {}/{} not found or upload {} not found",
                src_bucket, src_key, upload_id
            ),
            String::new(),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn get_object_attributes(
    state: AppState,
    bucket: String,
    key: String,
    headers: HeaderMap,
) -> Response {
    let want_raw = headers
        .get("x-amz-object-attributes")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("ETag,ObjectSize,StorageClass");
    let want: std::collections::HashSet<&str> =
        want_raw.split(',').map(|s| s.trim()).collect();
    match state.backend.get_object_range(&bucket, &key, None, None).await {
        Ok(obj) => {
            let etag = if want.contains("ETag") {
                Some(obj.etag.clone())
            } else {
                None
            };
            let object_size = if want.contains("ObjectSize") {
                Some(obj.size)
            } else {
                None
            };
            let storage_class = if want.contains("StorageClass") {
                Some("STANDARD")
            } else {
                None
            };
            let mut resp = xml_response(
                StatusCode::OK,
                &GetObjectAttributesOutput {
                    xmlns: S3_NS,
                    etag,
                    object_size,
                    storage_class,
                },
            );
            resp.headers_mut().insert(
                header::LAST_MODIFIED,
                HeaderValue::from_str(
                    &obj.last_modified
                        .format("%a, %d %b %Y %H:%M:%S GMT")
                        .to_string(),
                )
                .unwrap(),
            );
            resp
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchKey",
            format!("object {}/{} not found", bucket, key),
            format!("/{}/{}", bucket, key),
        ),
        Err(e) => internal_error(e.into()),
    }
}

// ─────────────────────────────────────────────
// Tagging XML 型
// ─────────────────────────────────────────────

/// S3 Tagging XML schema:
/// ```xml
/// <Tagging xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
///   <TagSet>
///     <Tag><Key>k1</Key><Value>v1</Value></Tag>
///     <Tag><Key>k2</Key><Value>v2</Value></Tag>
///   </TagSet>
/// </Tagging>
/// ```
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename = "Tagging")]
struct TaggingDoc {
    #[serde(rename = "@xmlns", default, skip_serializing_if = "String::is_empty")]
    xmlns: String,
    #[serde(rename = "TagSet")]
    tag_set: TagSet,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct TagSet {
    #[serde(rename = "Tag", default, skip_serializing_if = "Vec::is_empty")]
    tags: Vec<TagEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct TagEntry {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "Value")]
    value: String,
}

// ─────────────────────────────────────────────
// 条件付きリクエスト評価 (RFC 7232 + S3 semantics)
// ─────────────────────────────────────────────

#[derive(Debug)]
enum PreconditionOutcome {
    /// 通常処理を継続する。
    Pass,
    /// 304 Not Modified を返す (GET/HEAD で条件が「no change」を示したとき)。
    NotModified,
    /// 412 Precondition Failed を返す (etag が If-Match と一致しない等)。
    PreconditionFailed,
}

/// GET / HEAD 用の条件付きリクエスト評価。
/// 優先順位 (S3 が採用している RFC 7232 準拠):
///   1. If-Match       → etag 不一致で 412
///   2. If-Unmodified-Since (If-Match が無いときのみ) → last_modified が since より後で 412
///   3. If-None-Match  → etag 一致で 304
///   4. If-Modified-Since (If-None-Match が無いときのみ) → last_modified が since 以下で 304
fn evaluate_get_preconditions(
    headers: &HeaderMap,
    etag: &str,
    last_modified: &DateTime<Utc>,
) -> PreconditionOutcome {
    let if_match = headers.get("if-match").and_then(|v| v.to_str().ok());
    let if_none_match = headers.get("if-none-match").and_then(|v| v.to_str().ok());
    let if_modified_since = headers
        .get("if-modified-since")
        .and_then(|v| v.to_str().ok());
    let if_unmodified_since = headers
        .get("if-unmodified-since")
        .and_then(|v| v.to_str().ok());

    if let Some(m) = if_match {
        if !etag_list_matches(m, etag) {
            return PreconditionOutcome::PreconditionFailed;
        }
    } else if let Some(ius) = if_unmodified_since {
        if let Some(t) = parse_http_date(ius) {
            if last_modified.timestamp() > t.timestamp() {
                return PreconditionOutcome::PreconditionFailed;
            }
        }
    }

    if let Some(m) = if_none_match {
        if etag_list_matches(m, etag) {
            return PreconditionOutcome::NotModified;
        }
    } else if let Some(ims) = if_modified_since {
        if let Some(t) = parse_http_date(ims) {
            if last_modified.timestamp() <= t.timestamp() {
                return PreconditionOutcome::NotModified;
            }
        }
    }

    PreconditionOutcome::Pass
}

/// PUT 用の条件付きリクエスト評価。 主に 2 パターン:
///  - `If-None-Match: *` → 既に object があれば 412 (排他作成)。
///  - `If-Match: <etag>` / `If-Match: *` → 想定と違う版に上書きを防ぐ。
/// existing_etag が None なら「現在 object 無し」、 Some なら etag。
fn evaluate_put_preconditions(
    headers: &HeaderMap,
    existing_etag: Option<&str>,
) -> PreconditionOutcome {
    let if_match = headers.get("if-match").and_then(|v| v.to_str().ok());
    let if_none_match = headers.get("if-none-match").and_then(|v| v.to_str().ok());

    if let Some(m) = if_match {
        // "*" は「object が存在する」ことを要求。
        if m.trim() == "*" {
            if existing_etag.is_none() {
                return PreconditionOutcome::PreconditionFailed;
            }
        } else {
            match existing_etag {
                None => return PreconditionOutcome::PreconditionFailed,
                Some(e) if !etag_list_matches(m, e) => {
                    return PreconditionOutcome::PreconditionFailed;
                }
                Some(_) => {}
            }
        }
    }

    if let Some(m) = if_none_match {
        if m.trim() == "*" {
            if existing_etag.is_some() {
                return PreconditionOutcome::PreconditionFailed;
            }
        } else if let Some(e) = existing_etag {
            if etag_list_matches(m, e) {
                return PreconditionOutcome::PreconditionFailed;
            }
        }
    }

    PreconditionOutcome::Pass
}

/// CopyObject 用: `x-amz-copy-source-if-*` header で src を評価する。
/// - if-match / if-unmodified-since が失敗 → 412
/// - if-none-match / if-modified-since が失敗 → 412 (S3 は 304 でなく 412 を返す)
fn evaluate_copy_source_preconditions(
    headers: &HeaderMap,
    src_etag: &str,
    src_last_modified: &DateTime<Utc>,
) -> PreconditionOutcome {
    let if_match = headers
        .get("x-amz-copy-source-if-match")
        .and_then(|v| v.to_str().ok());
    let if_none_match = headers
        .get("x-amz-copy-source-if-none-match")
        .and_then(|v| v.to_str().ok());
    let if_modified_since = headers
        .get("x-amz-copy-source-if-modified-since")
        .and_then(|v| v.to_str().ok());
    let if_unmodified_since = headers
        .get("x-amz-copy-source-if-unmodified-since")
        .and_then(|v| v.to_str().ok());

    if let Some(m) = if_match {
        if !etag_list_matches(m, src_etag) {
            return PreconditionOutcome::PreconditionFailed;
        }
    }
    if let Some(m) = if_none_match {
        if etag_list_matches(m, src_etag) {
            return PreconditionOutcome::PreconditionFailed;
        }
    }
    if let Some(ims) = if_modified_since {
        if let Some(t) = parse_http_date(ims) {
            if src_last_modified.timestamp() <= t.timestamp() {
                return PreconditionOutcome::PreconditionFailed;
            }
        }
    }
    if let Some(ius) = if_unmodified_since {
        if let Some(t) = parse_http_date(ius) {
            if src_last_modified.timestamp() > t.timestamp() {
                return PreconditionOutcome::PreconditionFailed;
            }
        }
    }
    PreconditionOutcome::Pass
}

/// If-Match / If-None-Match の値 (`"etag1","etag2"` or `*`) と対象 etag を比較する。
fn etag_list_matches(header_value: &str, etag: &str) -> bool {
    let v = header_value.trim();
    if v == "*" {
        return true;
    }
    v.split(',')
        .map(|s| s.trim().trim_matches('"'))
        .any(|s| s == etag)
}

/// RFC 7231 の HTTP-date (IMF-fixdate 優先、 RFC 850 と asctime も許容) をパース。
fn parse_http_date(s: &str) -> Option<DateTime<Utc>> {
    let s = s.trim();
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        return Some(dt.with_timezone(&Utc));
    }
    // MinIO/AWS SDK は稀に RFC 3339 で渡すため fallback。
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    None
}

fn not_modified_response(etag: &str, last_modified: &DateTime<Utc>) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::NOT_MODIFIED;
    let h = resp.headers_mut();
    h.insert(
        header::ETAG,
        HeaderValue::from_str(&format!("\"{}\"", etag)).unwrap(),
    );
    h.insert(
        header::LAST_MODIFIED,
        HeaderValue::from_str(
            &last_modified
                .format("%a, %d %b %Y %H:%M:%S GMT")
                .to_string(),
        )
        .unwrap(),
    );
    resp
}

fn precondition_failed_response(bucket: &str, key: &str) -> Response {
    s3_error(
        StatusCode::PRECONDITION_FAILED,
        "PreconditionFailed",
        "At least one of the pre-conditions you specified did not hold".to_string(),
        format!("/{}/{}", bucket, key),
    )
}

// ─────────────────────────────────────────────
// Object / Bucket Tagging ハンドラー
// ─────────────────────────────────────────────

async fn get_object_tagging_handler(state: AppState, bucket: String, key: String) -> Response {
    match state.backend.get_object_tagging(&bucket, &key).await {
        Ok(Some(xml)) => xml_response_raw(StatusCode::OK, xml),
        Ok(None) => {
            // タグ未設定は空 TagSet を返す (S3 互換)
            let doc = TaggingDoc {
                xmlns: S3_NS.to_string(),
                tag_set: TagSet::default(),
            };
            xml_response(StatusCode::OK, &doc)
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchKey",
            format!("object {}/{} not found", bucket, key),
            format!("/{}/{}", bucket, key),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn put_object_tagging_handler(
    state: AppState,
    bucket: String,
    key: String,
    body: Body,
) -> Response {
    let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return s3_error(
                StatusCode::BAD_REQUEST,
                "MalformedXML",
                format!("failed to read body: {}", e),
                format!("/{}/{}", bucket, key),
            );
        }
    };
    // XML の妥当性を軽く確認 (deserialize して parse エラーを弾く)。
    let parsed: std::result::Result<TaggingDoc, _> = quick_xml::de::from_reader(&bytes[..]);
    if let Err(e) = parsed {
        return s3_error(
            StatusCode::BAD_REQUEST,
            "MalformedXML",
            format!("invalid Tagging XML: {}", e),
            format!("/{}/{}", bucket, key),
        );
    }
    match state
        .backend
        .put_object_tagging(&bucket, &key, &bytes)
        .await
    {
        Ok(()) => empty_response(StatusCode::OK),
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchKey",
            format!("object {}/{} not found", bucket, key),
            format!("/{}/{}", bucket, key),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn delete_object_tagging_handler(state: AppState, bucket: String, key: String) -> Response {
    match state.backend.delete_object_tagging(&bucket, &key).await {
        Ok(_) => empty_response(StatusCode::NO_CONTENT),
        Err(e) => internal_error(e.into()),
    }
}

async fn get_bucket_tagging_handler(state: AppState, bucket: String) -> Response {
    match state.backend.get_bucket_tagging(&bucket).await {
        Ok(Some(xml)) => xml_response_raw(StatusCode::OK, xml),
        // S3 は「タグ未設定の bucket」 に NoSuchTagSet エラーを返す (仕様、 空 XML ではない)。
        Ok(None) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchTagSet",
            "The TagSet does not exist".to_string(),
            format!("/{}", bucket),
        ),
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn put_bucket_tagging_handler(state: AppState, bucket: String, body: Body) -> Response {
    let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return s3_error(
                StatusCode::BAD_REQUEST,
                "MalformedXML",
                format!("failed to read body: {}", e),
                format!("/{}", bucket),
            );
        }
    };
    let parsed: std::result::Result<TaggingDoc, _> = quick_xml::de::from_reader(&bytes[..]);
    if let Err(e) = parsed {
        return s3_error(
            StatusCode::BAD_REQUEST,
            "MalformedXML",
            format!("invalid Tagging XML: {}", e),
            format!("/{}", bucket),
        );
    }
    match state.backend.put_bucket_tagging(&bucket, &bytes).await {
        Ok(()) => empty_response(StatusCode::NO_CONTENT),
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn delete_bucket_tagging_handler(state: AppState, bucket: String) -> Response {
    match state.backend.delete_bucket_tagging(&bucket).await {
        Ok(_) => empty_response(StatusCode::NO_CONTENT),
        Err(e) => internal_error(e.into()),
    }
}

/// XML の生バイト列をそのまま body として返す (backend が保存した Tagging XML など)。
fn xml_response_raw(status: StatusCode, xml: Vec<u8>) -> Response {
    let mut resp = Response::new(Body::from(xml));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml"),
    );
    resp
}

// ─────────────────────────────────────────────
// Bucket Policy JSON 評価エンジン (MVP)
// ─────────────────────────────────────────────

/// S3 の Bucket Policy JSON:
/// ```json
/// {
///   "Version": "2012-10-17",
///   "Statement": [
///     { "Effect":"Allow", "Principal":"*",
///       "Action":["s3:GetObject"],
///       "Resource":["arn:aws:s3:::mybucket/*"] }
///   ]
/// }
/// ```
/// Deny > Allow の順で評価する (Deny 優先、 default deny)。 Principal は "*" と {"AWS":"*"}
/// のみ許容、 特定 user 指定と Condition は M12 以降。
#[derive(Debug, serde::Deserialize)]
struct BucketPolicy {
    #[serde(rename = "Version", default)]
    _version: Option<String>,
    #[serde(rename = "Statement", default)]
    statement: Vec<PolicyStatement>,
}

#[derive(Debug, serde::Deserialize)]
struct PolicyStatement {
    #[serde(rename = "Effect")]
    effect: String,
    #[serde(rename = "Principal", default)]
    principal: Option<serde_json::Value>,
    #[serde(rename = "Action", default)]
    action: serde_json::Value,
    #[serde(rename = "Resource", default)]
    resource: serde_json::Value,
}

impl PolicyStatement {
    fn actions(&self) -> Vec<String> {
        json_to_string_list(&self.action)
    }
    fn resources(&self) -> Vec<String> {
        json_to_string_list(&self.resource)
    }
    /// Principal が "*" または {"AWS":"*"} または {"AWS":["*"]} なら anonymous 許容。
    fn principal_allows_anonymous(&self) -> bool {
        match &self.principal {
            None => true,
            Some(serde_json::Value::String(s)) => s == "*",
            Some(serde_json::Value::Object(m)) => {
                if let Some(aws) = m.get("AWS") {
                    json_to_string_list(aws).iter().any(|s| s == "*")
                } else {
                    false
                }
            }
            _ => false,
        }
    }
}

fn json_to_string_list(v: &serde_json::Value) -> Vec<String> {
    match v {
        serde_json::Value::String(s) => vec![s.clone()],
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_str().map(|s| s.to_string()))
            .collect(),
        _ => Vec::new(),
    }
}

/// S3 で使う簡易 glob (末尾の `*` と単一 `?` のみ) で pattern が name にマッチするか。
fn s3_glob_match(pattern: &str, name: &str) -> bool {
    let p = pattern.as_bytes();
    let s = name.as_bytes();
    let mut pi = 0usize;
    let mut si = 0usize;
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if pi < p.len() {
            match p[pi] {
                b'*' => {
                    star = Some((pi, si));
                    pi += 1;
                    continue;
                }
                b'?' => {
                    pi += 1;
                    si += 1;
                    continue;
                }
                c if c == s[si] => {
                    pi += 1;
                    si += 1;
                    continue;
                }
                _ => {}
            }
        }
        if let Some((sp, ss)) = star {
            pi = sp + 1;
            si = ss + 1;
            star = Some((sp, si));
            continue;
        }
        return false;
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// バケットポリシーを評価し、 匿名リクエストで action を実行してよいかを返す。
/// - Deny 優先 (該当した瞬間 false 確定)。
/// - Deny なしで Allow に該当すれば true。
/// - どこにも該当しなければ default deny (false)。
fn is_anonymous_action_allowed(
    policy_json: &[u8],
    action: &str,
    bucket: &str,
    key: Option<&str>,
) -> bool {
    let policy: BucketPolicy = match serde_json::from_slice(policy_json) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let object_arn = match key {
        Some(k) => format!("arn:aws:s3:::{}/{}", bucket, k),
        None => format!("arn:aws:s3:::{}", bucket),
    };
    let bucket_arn = format!("arn:aws:s3:::{}", bucket);

    // Deny を先にスキャン
    for stmt in &policy.statement {
        if stmt.effect != "Deny" {
            continue;
        }
        if !stmt.principal_allows_anonymous() {
            continue;
        }
        if statement_matches(stmt, action, &object_arn, &bucket_arn) {
            return false;
        }
    }
    // Allow をスキャン
    for stmt in &policy.statement {
        if stmt.effect != "Allow" {
            continue;
        }
        if !stmt.principal_allows_anonymous() {
            continue;
        }
        if statement_matches(stmt, action, &object_arn, &bucket_arn) {
            return true;
        }
    }
    false
}

fn statement_matches(
    stmt: &PolicyStatement,
    action: &str,
    object_arn: &str,
    bucket_arn: &str,
) -> bool {
    let actions = stmt.actions();
    let resources = stmt.resources();
    let action_ok = actions.iter().any(|p| s3_glob_match(p, action));
    if !action_ok {
        return false;
    }
    let resource_ok = resources.iter().any(|p| {
        s3_glob_match(p, object_arn) || s3_glob_match(p, bucket_arn)
    });
    resource_ok
}

/// HTTP method + path + query から S3 action 名を推定する (匿名アクセス評価用)。
fn infer_s3_action(method: &Method, has_key: bool, path: &str, query: &str) -> Option<&'static str> {
    let q_has = |k: &str| query.split('&').any(|kv| kv == k || kv.starts_with(&format!("{}=", k)));
    match (method, has_key) {
        (&Method::GET, true) | (&Method::HEAD, true) => Some("s3:GetObject"),
        (&Method::PUT, true) => Some("s3:PutObject"),
        (&Method::DELETE, true) => Some("s3:DeleteObject"),
        (&Method::POST, true) => {
            // ?uploads は multipart 開始 (put)、 ?uploadId は complete (put)。
            Some("s3:PutObject")
        }
        (&Method::GET, false) | (&Method::HEAD, false) => {
            // ?location は GetBucketLocation。 policy 側は s3:GetBucketLocation で許容する運用。
            if q_has("location") {
                Some("s3:GetBucketLocation")
            } else {
                Some("s3:ListBucket")
            }
        }
        (&Method::PUT, false) => Some("s3:CreateBucket"),
        (&Method::DELETE, false) => Some("s3:DeleteBucket"),
        (&Method::POST, false) => Some("s3:PutObject"), // multi-object delete も含む
        _ => None,
    }
    .map(|s| {
        let _ = path;
        s
    })
}

/// URL path を bucket と key に分割する。 `/` は (None, None)、 `/b` は (Some("b"), None)、
/// `/b/k/foo` は (Some("b"), Some("k/foo"))。
fn split_bucket_key(path: &str) -> (Option<String>, Option<String>) {
    let trimmed = path.trim_start_matches('/');
    if trimmed.is_empty() {
        return (None, None);
    }
    match trimmed.split_once('/') {
        Some((b, k)) if k.is_empty() => (Some(b.to_string()), None),
        Some((b, k)) => (Some(b.to_string()), Some(k.to_string())),
        None => (Some(trimmed.to_string()), None),
    }
}

// ─────────────────────────────────────────────
// Bucket Policy ハンドラー
// ─────────────────────────────────────────────

async fn get_bucket_policy_handler(state: AppState, bucket: String) -> Response {
    match state.backend.get_bucket_policy(&bucket).await {
        Ok(Some(json)) => {
            let mut resp = Response::new(Body::from(json));
            *resp.status_mut() = StatusCode::OK;
            resp.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            resp
        }
        Ok(None) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucketPolicy",
            "The bucket policy does not exist".to_string(),
            format!("/{}", bucket),
        ),
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn put_bucket_policy_handler(state: AppState, bucket: String, body: Body) -> Response {
    let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return s3_error(
                StatusCode::BAD_REQUEST,
                "MalformedPolicy",
                format!("failed to read body: {}", e),
                format!("/{}", bucket),
            );
        }
    };
    // JSON として parse 可能かだけ確認 (詳細な validate は評価時に行う)。
    if serde_json::from_slice::<BucketPolicy>(&bytes).is_err() {
        return s3_error(
            StatusCode::BAD_REQUEST,
            "MalformedPolicy",
            "invalid bucket policy JSON".to_string(),
            format!("/{}", bucket),
        );
    }
    match state.backend.put_bucket_policy(&bucket, &bytes).await {
        Ok(()) => empty_response(StatusCode::NO_CONTENT),
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn delete_bucket_policy_handler(state: AppState, bucket: String) -> Response {
    match state.backend.delete_bucket_policy(&bucket).await {
        Ok(_) => empty_response(StatusCode::NO_CONTENT),
        Err(e) => internal_error(e.into()),
    }
}

// ────────────────────────────────────────────
// M12-1: BucketVersioning (?versioning)
// ────────────────────────────────────────────

/// PutBucketVersioning / GetBucketVersioning の body XML。
/// S3 標準は以下 (MfaDelete は非対応、 受信時は無視し、 送信時は含めない):
/// ```xml
/// <VersioningConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/">
///   <Status>Enabled | Suspended</Status>
/// </VersioningConfiguration>
/// ```
#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(rename = "VersioningConfiguration")]
struct VersioningConfiguration {
    #[serde(rename = "@xmlns", default, skip_serializing_if = "String::is_empty")]
    xmlns: String,
    #[serde(rename = "Status", default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(rename = "MfaDelete", default, skip_serializing_if = "Option::is_none")]
    mfa_delete: Option<String>,
}

async fn get_bucket_versioning_handler(state: AppState, bucket: String) -> Response {
    match state.backend.get_bucket_versioning(&bucket).await {
        Ok(status) => {
            // AWS S3: 未設定バケットは空の VersioningConfiguration (Status 要素なし)
            let status_field = match status {
                VersioningStatus::Disabled => None,
                VersioningStatus::Enabled => Some("Enabled".to_string()),
                VersioningStatus::Suspended => Some("Suspended".to_string()),
            };
            let doc = VersioningConfiguration {
                xmlns: S3_NS.to_string(),
                status: status_field,
                mfa_delete: None,
            };
            xml_response(StatusCode::OK, &doc)
        }
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}

async fn put_bucket_versioning_handler(state: AppState, bucket: String, body: Body) -> Response {
    let bytes = match axum::body::to_bytes(body, 64 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return s3_error(
                StatusCode::BAD_REQUEST,
                "MalformedXML",
                format!("failed to read body: {}", e),
                format!("/{}", bucket),
            );
        }
    };
    let doc: VersioningConfiguration = match quick_xml::de::from_reader(bytes.as_ref()) {
        Ok(d) => d,
        Err(e) => {
            return s3_error(
                StatusCode::BAD_REQUEST,
                "MalformedXML",
                format!("invalid VersioningConfiguration XML: {}", e),
                format!("/{}", bucket),
            );
        }
    };
    let status = match doc.status.as_deref() {
        Some("Enabled") => VersioningStatus::Enabled,
        Some("Suspended") => VersioningStatus::Suspended,
        _ => {
            return s3_error(
                StatusCode::BAD_REQUEST,
                "MalformedXML",
                "Status must be Enabled or Suspended".to_string(),
                format!("/{}", bucket),
            );
        }
    };
    match state.backend.put_bucket_versioning(&bucket, status).await {
        Ok(()) => empty_response(StatusCode::OK),
        Err(StoreError::NotFound) => s3_error(
            StatusCode::NOT_FOUND,
            "NoSuchBucket",
            format!("bucket {} not found", bucket),
            format!("/{}", bucket),
        ),
        Err(e) => internal_error(e.into()),
    }
}
