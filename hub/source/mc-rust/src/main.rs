//! mc — S3-compatible object storage CLI client (Rust reimplementation, MVP).
//!
//! silo-rust および他の S3 互換サーバーに対して以下のサブコマンドを実装:
//! - `mc ls    <alias>[/<bucket>[/<prefix>]]`   バケット / オブジェクト一覧
//! - `mc mb    <alias>/<bucket>`                 バケット作成
//! - `mc cp    <src> <dst>`                       単一オブジェクトの put / get
//! - `mc cat   <alias>/<bucket>/<key>`            オブジェクトを標準出力へ
//! - `mc rm    <alias>/<bucket>/<key>`            オブジェクト削除
//! - `mc mirror <src> <dst>`                       ディレクトリ / バケットの再帰同期
//!
//! エンドポイントは環境変数 `MC_HOST_<alias>=http://[access:secret@]host:port`
//! で指定する。 authorization ヘッダーは現時点で送らない (silo-rust 側が
//! 署名検証を実装するまでの過渡実装)。 パス指定は `<alias>/<bucket>/<key>` の
//! 形で、 mc CLI との互換を保つ。

use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

// ─────────────────────────────────────────────
// CLI
// ─────────────────────────────────────────────

#[derive(Parser)]
#[command(name = "mc", version, about = "S3-compatible object storage CLI")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// バケット / オブジェクトの一覧
    Ls {
        target: String,
        #[arg(long)]
        recursive: bool,
        /// 各行を JSON で出力 (mcli 互換、 minio-mirror などのスクリプトで使う)
        #[arg(long)]
        json: bool,
    },
    /// バケットを作成
    Mb {
        target: String,
        /// mcli 互換フラグ。 既存 bucket でもエラーにしない (mc-rust の mb は標準ですでにこの振る舞い)
        #[arg(long = "ignore-existing")]
        ignore_existing: bool,
    },
    /// バケットを削除 (--force で中の object も全削除)
    Rb {
        target: String,
        #[arg(long)]
        force: bool,
    },
    /// オブジェクトの put / get (方向は引数で判定)
    Cp { src: String, dst: String },
    /// オブジェクトを標準出力へ
    Cat { target: String },
    /// オブジェクトのメタ情報 (Size / ETag / Content-Type / LastModified) を表示
    Stat { target: String },
    /// オブジェクトを削除 (--recursive で prefix 以下全削除)
    Rm {
        target: String,
        #[arg(long)]
        recursive: bool,
        #[arg(long)]
        force: bool,
        /// 指定期間より古い object のみ削除 (mcli 互換、 "30d" / "1h" / "7d" 等)
        #[arg(long = "older-than")]
        older_than: Option<String>,
        /// 特定バージョンだけを hard delete (S3 バージョニング bucket 用)。
        /// mcli とは違い Stat 事前確認をせず、 直接 DELETE ?versionId=<VID> を送るので
        /// 通常オブジェクトバージョンでも DeleteMarker でも削除可能。
        #[arg(long = "version-id")]
        version_id: Option<String>,
    },
    /// ディレクトリまたはバケットを再帰的に同期
    Mirror {
        src: String,
        dst: String,
        /// 差分削除 (dst にあって src に無いオブジェクトを削除)。 未実装。
        #[arg(long)]
        remove: bool,
        /// 同じキーが存在しても上書きする
        #[arg(long)]
        overwrite: bool,
    },
    /// オブジェクトの移動 (cp + rm、 mcli 互換)
    Mv { src: String, dst: String },
    /// 標準入力から object を put (`cat foo | mc pipe alias/bucket/key`)
    Pipe {
        target: String,
        /// Content-Type を指定 (default: application/octet-stream)
        #[arg(long = "content-type")]
        content_type: Option<String>,
    },
    /// Presigned URL (GET) を発行する (mcli 互換)
    Share {
        target: String,
        /// 有効期限 ("15m", "1h", "7d")。 default: 168h (7 日、 SigV4 の上限)。
        #[arg(long, default_value = "168h")]
        expire: String,
    },
    /// object の先頭 N 行 or N バイトを表示 (`head` 相当)
    Head {
        target: String,
        #[arg(short = 'n', long, default_value = "10")]
        lines: usize,
        #[arg(short = 'c', long)]
        bytes: Option<u64>,
    },
    /// alias 管理 (~/.mc/config.json)
    Alias {
        #[command(subcommand)]
        cmd: AliasCmd,
    },
    /// object / bucket のタグ管理 (S3 Object/Bucket Tagging)
    Tag {
        #[command(subcommand)]
        cmd: TagCmd,
    },
    /// bucket / prefix のサイズと object 数を集計する (mcli 互換)
    Du {
        target: String,
        /// prefix 直下だけを集計する (default: 再帰)
        #[arg(long)]
        depth: Option<usize>,
    },
    /// bucket / prefix 内の object を再帰検索する
    Find {
        target: String,
        /// object 名 (末尾セグメント) の glob パターン (例: "*.log")。 未指定なら全件
        #[arg(long)]
        name: Option<String>,
        /// object サイズがこの値以上のみ返す。 例: 10MB / 1GiB / 500
        #[arg(long)]
        larger: Option<String>,
        /// object サイズがこの値以下のみ返す
        #[arg(long)]
        smaller: Option<String>,
    },
    /// bucket / prefix 内の object をツリー表示する
    Tree {
        target: String,
        /// 表示する最大階層 (default: 全階層)
        #[arg(long, short = 'd')]
        depth: Option<usize>,
    },
    /// 2 つのパスの中身を比較する (key と size を突き合わせる)
    Diff { first: String, second: String },
    /// bucket に対する匿名アクセス設定 (mcli 互換、 内部は S3 Bucket Policy JSON)
    Anonymous {
        #[command(subcommand)]
        cmd: AnonymousCmd,
    },
    /// 最新の Delete Marker を hard delete して 1 つ前のバージョンを復元する (mcli の `mc undo` 互換)。
    /// silo-rust バージョニング bucket 用。
    Undo { target: String },
}

#[derive(Subcommand)]
enum AnonymousCmd {
    /// 匿名アクセス設定を切り替える (none / download / upload / public)。
    /// - none: policy を削除
    /// - download: s3:GetObject を allow (anonymous read-only)
    /// - upload: s3:PutObject / s3:DeleteObject を allow (anonymous write)
    /// - public: download + upload の全アクセス
    Set {
        target: String,
        policy: String,
    },
    /// 現在の匿名アクセス設定を表示する (`download` / `upload` / `public` / `none` / `custom`)。
    Get { target: String },
    /// policy を JSON 生で表示する (mcli の `mc anonymous links` 相当ではなく json dump)。
    List { target: String },
}

#[derive(Subcommand)]
enum TagCmd {
    /// タグを設定する (`--tags "k1=v1;k2=v2"` で複数指定)。
    Set {
        target: String,
        /// セミコロン区切りの `key=value` 列。 例: `env=prod;team=platform`
        #[arg(long, value_name = "K=V;...")]
        tags: String,
    },
    /// 現在設定されているタグを表示する。
    List { target: String },
    /// タグをすべて削除する。
    Remove { target: String },
}

#[derive(Subcommand)]
enum AliasCmd {
    /// alias を登録 (`mc alias set <alias> <url> <access> <secret> [--api S3v4]`)
    Set {
        alias: String,
        url: String,
        access_key: String,
        secret_key: String,
        /// API 署名バージョン (default: S3v4)
        #[arg(long, default_value = "S3v4")]
        api: String,
    },
    /// 登録済み alias 一覧
    List,
    /// alias を削除
    Remove { alias: String },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .init();

    let cli = Cli::parse();
    match cli.command {
        Command::Ls {
            target,
            recursive,
            json,
        } => cmd_ls(&target, recursive, json).await,
        Command::Mb {
            target,
            ignore_existing,
        } => cmd_mb(&target, ignore_existing).await,
        Command::Rb { target, force } => cmd_rb(&target, force).await,
        Command::Cp { src, dst } => cmd_cp(&src, &dst).await,
        Command::Cat { target } => cmd_cat(&target).await,
        Command::Stat { target } => cmd_stat(&target).await,
        Command::Rm {
            target,
            recursive,
            force,
            older_than,
            version_id,
        } => cmd_rm(&target, recursive, force, older_than.as_deref(), version_id.as_deref()).await,
        Command::Mirror {
            src,
            dst,
            remove,
            overwrite,
        } => cmd_mirror(&src, &dst, remove, overwrite).await,
        Command::Mv { src, dst } => cmd_mv(&src, &dst).await,
        Command::Pipe {
            target,
            content_type,
        } => cmd_pipe(&target, content_type.as_deref()).await,
        Command::Share { target, expire } => cmd_share(&target, &expire).await,
        Command::Head {
            target,
            lines,
            bytes,
        } => cmd_head(&target, lines, bytes).await,
        Command::Alias { cmd } => cmd_alias(cmd).await,
        Command::Tag { cmd } => cmd_tag(cmd).await,
        Command::Du { target, depth } => cmd_du(&target, depth).await,
        Command::Find {
            target,
            name,
            larger,
            smaller,
        } => cmd_find(&target, name.as_deref(), larger.as_deref(), smaller.as_deref()).await,
        Command::Tree { target, depth } => cmd_tree(&target, depth).await,
        Command::Diff { first, second } => cmd_diff(&first, &second).await,
        Command::Anonymous { cmd } => cmd_anonymous(cmd).await,
        Command::Undo { target } => cmd_undo(&target).await,
    }
}

// ─────────────────────────────────────────────
// 引数パース
// ─────────────────────────────────────────────

/// `<alias>/[<bucket>[/<key>]]` を解析する。
struct RemoteRef {
    alias: String,
    bucket: Option<String>,
    key: Option<String>,
}

impl RemoteRef {
    fn parse(s: &str) -> Option<Self> {
        // ローカルパス判定: 絶対パス、 相対パス (`./`, `../`)、 `/` で始まるものはローカル。
        if s.starts_with('/') || s.starts_with("./") || s.starts_with("../") || s == "." || s == ".." {
            return None;
        }
        let mut parts = s.splitn(3, '/');
        let alias = parts.next()?.to_string();
        // alias 単体でも remote 扱いとする
        if alias.is_empty() {
            return None;
        }
        // 「alias に対応する MC_HOST_<alias> 環境変数」 か
        // 「~/.mc/config.json の aliases.<alias> エントリ」 のどちらかがあれば remote。
        // 両方無ければローカルとして返す (None)。 この二段 fallback は alias_config
        // と同じ順序 (env 優先) で、 対話利用 (mc alias set → mc ls) と CronJob の
        // MC_HOST 環境変数併用の両方を同時に satisfy する。
        if env::var(format!("MC_HOST_{}", alias)).is_err()
            && !alias_defined_in_config_file(&alias)
        {
            return None;
        }
        let bucket = parts.next().map(|s| s.to_string()).filter(|s| !s.is_empty());
        let key = parts.next().map(|s| s.to_string()).filter(|s| !s.is_empty());
        Some(RemoteRef { alias, bucket, key })
    }
}

/// alias ごとの endpoint + credential + region + service。
/// `MC_HOST_<alias>=http://[access:secret@]host:port` からパースする。
/// access/secret が空なら匿名 request (Authorization ヘッダ付与しない)。
struct AliasConfig {
    endpoint: String,
    access_key: String,
    secret_key: String,
    region: String,
    service: String,
}

fn alias_config(alias: &str) -> Result<AliasConfig> {
    // 1. 環境変数 MC_HOST_<alias> を優先 (K8s CronJob 等の既定経路)
    if let Ok(raw) = env::var(format!("MC_HOST_{}", alias)) {
        return alias_config_from_env(alias, &raw);
    }
    // 2. fallback: ~/.mc/config.json の aliases.<alias>
    let cfg = read_mc_config_file().with_context(|| {
        format!(
            "MC_HOST_{} is not set and ~/.mc/config.json is not readable",
            alias
        )
    })?;
    let entry = cfg.aliases.get(alias).ok_or_else(|| {
        anyhow!(
            "alias '{}' is not defined (neither MC_HOST_{} nor ~/.mc/config.json aliases.{})",
            alias,
            alias,
            alias
        )
    })?;
    let region = env::var(format!("MC_REGION_{}", alias)).unwrap_or_else(|_| "us-east-1".into());
    Ok(AliasConfig {
        endpoint: entry.url.clone(),
        access_key: entry.access_key.clone(),
        secret_key: entry.secret_key.clone(),
        region,
        service: "s3".to_string(),
    })
}

fn alias_config_from_env(alias: &str, raw: &str) -> Result<AliasConfig> {
    let parsed = url::Url::parse(raw)
        .with_context(|| format!("MC_HOST_{} is not a valid URL", alias))?;
    let scheme = parsed.scheme();
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("MC_HOST_{} has no host", alias))?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| anyhow!("MC_HOST_{} has no port", alias))?;
    let endpoint = format!("{}://{}:{}", scheme, host, port);
    // url の username / password はすでに percent-decode されて返るのでそのまま使う。
    let access_key = urlencoding_decode(parsed.username());
    let secret_key = parsed
        .password()
        .map(urlencoding_decode)
        .unwrap_or_default();
    let region = env::var(format!("MC_REGION_{}", alias)).unwrap_or_else(|_| "us-east-1".into());
    let service = "s3".to_string();
    Ok(AliasConfig {
        endpoint,
        access_key,
        secret_key,
        region,
        service,
    })
}

// ─── ~/.mc/config.json ─────────────────────────

/// mcli 互換の config.json (aliases 部分のみ扱う)。 それ以外の key は保持しない。
#[derive(Debug, serde::Deserialize, serde::Serialize)]
struct McConfigFile {
    #[serde(default = "default_mc_config_version")]
    version: String,
    #[serde(default)]
    aliases: std::collections::BTreeMap<String, McAliasEntry>,
}

impl Default for McConfigFile {
    fn default() -> Self {
        Self {
            version: default_mc_config_version(),
            aliases: Default::default(),
        }
    }
}

fn default_mc_config_version() -> String {
    "10".to_string()
}

#[derive(Debug, serde::Deserialize, serde::Serialize, Clone)]
struct McAliasEntry {
    url: String,
    #[serde(rename = "accessKey")]
    access_key: String,
    #[serde(rename = "secretKey")]
    secret_key: String,
    #[serde(default = "default_mc_alias_api")]
    api: String,
    #[serde(default = "default_mc_alias_path")]
    path: String,
}

fn default_mc_alias_api() -> String {
    "S3v4".to_string()
}

fn default_mc_alias_path() -> String {
    "auto".to_string()
}

fn mc_config_path() -> Result<PathBuf> {
    let home = env::var("HOME").context("HOME env is not set")?;
    Ok(PathBuf::from(home).join(".mc").join("config.json"))
}

fn read_mc_config_file() -> Result<McConfigFile> {
    let p = mc_config_path()?;
    if !p.exists() {
        return Ok(McConfigFile::default());
    }
    let bytes = std::fs::read(&p).with_context(|| format!("read {}", p.display()))?;
    let cfg: McConfigFile =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", p.display()))?;
    Ok(cfg)
}

/// `~/.mc/config.json` の aliases に指定 alias が定義されているかを返す。
/// ファイル不存在 / パースエラー時は false (= alias 未定義扱い) にフォールバック。
fn alias_defined_in_config_file(alias: &str) -> bool {
    read_mc_config_file()
        .map(|cfg| cfg.aliases.contains_key(alias))
        .unwrap_or(false)
}

fn write_mc_config_file(cfg: &McConfigFile) -> Result<()> {
    let p = mc_config_path()?;
    if let Some(parent) = p.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let json = serde_json::to_vec_pretty(cfg)?;
    std::fs::write(&p, json).with_context(|| format!("write {}", p.display()))?;
    Ok(())
}

fn urlencoding_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

/// alias の endpoint URL だけ取り出す既存 API の互換 shim。
fn endpoint(alias: &str) -> Result<String> {
    Ok(alias_config(alias)?.endpoint)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build reqwest client")
}

// ─────────────────────────────────────────────
// XML 型 (レスポンス受信用)
// ─────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename = "ListAllMyBucketsResult")]
struct ListAllMyBucketsResult {
    #[serde(rename = "Buckets", default)]
    buckets: BucketsWrap,
}

#[derive(Debug, Deserialize, Default)]
struct BucketsWrap {
    #[serde(rename = "Bucket", default)]
    entries: Vec<BucketXml>,
}

#[derive(Debug, Deserialize)]
struct BucketXml {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "CreationDate")]
    creation_date: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename = "ListBucketResult")]
struct ListBucketResult {
    #[serde(rename = "IsTruncated", default)]
    is_truncated: bool,
    #[serde(rename = "Contents", default)]
    contents: Vec<ObjectXml>,
    #[serde(rename = "CommonPrefixes", default)]
    common_prefixes: Vec<CommonPrefixXml>,
    #[serde(rename = "NextContinuationToken", default)]
    next_continuation_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ObjectXml {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "LastModified")]
    last_modified: String,
    #[serde(rename = "Size")]
    size: u64,
    #[serde(rename = "ETag", default)]
    etag: String,
}

#[derive(Debug, Deserialize)]
struct CommonPrefixXml {
    #[serde(rename = "Prefix")]
    prefix: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename = "DeleteResult")]
struct DeleteResultXml {
    #[serde(rename = "Deleted", default)]
    deleted: Vec<DeletedXml>,
}

#[derive(Debug, Deserialize)]
struct DeletedXml {
    #[serde(rename = "Key")]
    key: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename = "InitiateMultipartUploadResult")]
struct InitiateMultipartUploadResultXml {
    #[serde(rename = "UploadId")]
    upload_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename = "ListVersionsResult")]
struct ListVersionsResultXml {
    #[serde(rename = "Version", default)]
    versions: Vec<VersionEntryXml>,
    #[serde(rename = "DeleteMarker", default)]
    delete_markers: Vec<DeleteMarkerEntryXml>,
}

#[derive(Debug, Deserialize)]
struct VersionEntryXml {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "VersionId")]
    version_id: String,
    #[serde(rename = "IsLatest", default)]
    is_latest: bool,
}

#[derive(Debug, Deserialize)]
struct DeleteMarkerEntryXml {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "VersionId")]
    version_id: String,
    #[serde(rename = "IsLatest", default)]
    is_latest: bool,
}

// ─────────────────────────────────────────────
// ls
// ─────────────────────────────────────────────

async fn cmd_ls(target: &str, recursive: bool, json: bool) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("expected remote target"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    match (&r.bucket, &r.key) {
        (None, _) => {
            let resp = signed_request(&c, &cfg, reqwest::Method::GET, "/", &[], None, &[]).await?;
            check_status(&resp)?;
            let text = resp.text().await?;
            let list: ListAllMyBucketsResult = parse_xml(&text)?;
            for b in list.buckets.entries {
                if json {
                    // mcli 互換の JSON 行。 shell script は "key":"NAME/" パターンを見るので
                    // 必須フィールド (status/type/lastModified/size/key/etag) を包含する。
                    println!(
                        r#"{{"status":"success","type":"folder","lastModified":"{}","size":0,"key":"{}/","etag":""}}"#,
                        b.creation_date, b.name
                    );
                } else {
                    println!("[{}] {}", b.creation_date, b.name);
                }
            }
            Ok(())
        }
        (Some(bucket), key) => {
            let prefix = key.clone().unwrap_or_default();
            let delimiter = if recursive { "" } else { "/" };
            list_bucket_stream(&c, &cfg, bucket, &prefix, delimiter, &mut |o| {
                if json {
                    println!(
                        r#"{{"status":"success","type":"file","lastModified":"{}","size":{},"key":"{}","etag":"{}"}}"#,
                        o.last_modified, o.size, o.key, o.etag
                    );
                } else {
                    println!(
                        "[{}] {:>10} {}",
                        o.last_modified, o.size, o.key
                    );
                }
            })
            .await
        }
    }
}

async fn list_bucket_stream<F: FnMut(&ObjectXml)>(
    c: &reqwest::Client,
    cfg: &AliasConfig,
    bucket: &str,
    prefix: &str,
    delimiter: &str,
    on_object: &mut F,
) -> Result<()> {
    let path = format!("/{}", bucket);
    let mut continuation_token: Option<String> = None;
    loop {
        let mut query: Vec<(&str, &str)> = vec![
            ("list-type", "2"),
            ("prefix", prefix),
            ("delimiter", delimiter),
            ("max-keys", "1000"),
        ];
        if let Some(ref t) = continuation_token {
            query.push(("continuation-token", t.as_str()));
        }
        let resp = signed_request(
            c,
            cfg,
            reqwest::Method::GET,
            &path,
            &query,
            None,
            &[],
        )
        .await?;
        check_status(&resp)?;
        let text = resp.text().await?;
        let list: ListBucketResult = parse_xml(&text)?;
        for cp in &list.common_prefixes {
            println!("[DIR]                     {}", cp.prefix);
        }
        for obj in &list.contents {
            on_object(obj);
        }
        if list.is_truncated {
            if let Some(t) = list.next_continuation_token {
                continuation_token = Some(t);
                continue;
            }
            eprintln!("(list truncated but server returned no NextContinuationToken; stopping)");
        }
        break;
    }
    Ok(())
}

// ─────────────────────────────────────────────
// mb
// ─────────────────────────────────────────────

async fn cmd_mb(target: &str, _ignore_existing: bool) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("expected remote target"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("mb requires <alias>/<bucket>"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    let path = format!("/{}", bucket);
    let resp = signed_request(&c, &cfg, reqwest::Method::PUT, &path, &[], None, &[]).await?;
    // 既存 bucket は 409 CONFLICT、 mcli 互換で常に success 扱い。 --ignore-existing フラグは
    // 既にこの振る舞いなので no-op、 受け取るだけで帯同です。
    if resp.status().is_success() || resp.status() == reqwest::StatusCode::CONFLICT {
        println!("Bucket {} ready.", bucket);
        Ok(())
    } else {
        Err(anyhow!("mb failed: {}", resp.status()))
    }
}

// ─────────────────────────────────────────────
// cp
// ─────────────────────────────────────────────

async fn cmd_cp(src: &str, dst: &str) -> Result<()> {
    let s = RemoteRef::parse(src);
    let d = RemoteRef::parse(dst);
    let c = client();
    match (s, d) {
        (Some(sr), None) => {
            let bucket = sr
                .bucket
                .clone()
                .ok_or_else(|| anyhow!("cp source needs <alias>/<bucket>/<key>"))?;
            let key = sr
                .key
                .clone()
                .ok_or_else(|| anyhow!("cp source needs <alias>/<bucket>/<key>"))?;
            let cfg = alias_config(&sr.alias)?;
            get_to_file(&c, &cfg, &bucket, &key, Path::new(dst)).await
        }
        (None, Some(dr)) => {
            let bucket = dr
                .bucket
                .clone()
                .ok_or_else(|| anyhow!("cp destination needs <alias>/<bucket>/<key>"))?;
            let key = dr
                .key
                .clone()
                .ok_or_else(|| anyhow!("cp destination needs <alias>/<bucket>/<key>"))?;
            let cfg = alias_config(&dr.alias)?;
            put_from_file(&c, &cfg, &bucket, &key, Path::new(src)).await
        }
        (Some(_), Some(_)) => bail!("remote-to-remote cp is not implemented yet"),
        (None, None) => bail!("at least one of src / dst must be a remote (<alias>/...)"),
    }
}

async fn get_to_file(
    c: &reqwest::Client,
    cfg: &AliasConfig,
    bucket: &str,
    key: &str,
    out: &Path,
) -> Result<()> {
    let path = format!("/{}/{}", bucket, encode_key(key));
    let resp = signed_request(c, cfg, reqwest::Method::GET, &path, &[], None, &[]).await?;
    check_status(&resp)?;
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await.ok();
        }
    }
    // response body を chunk 単位で File に書き出す (200 MB+ でも memory は一定)
    use futures::StreamExt as _;
    use tokio::io::AsyncWriteExt as _;
    let mut stream = resp.bytes_stream();
    let mut f = tokio::fs::File::create(out).await?;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        f.write_all(&chunk).await?;
    }
    f.flush().await?;
    Ok(())
}

async fn put_from_file(
    c: &reqwest::Client,
    cfg: &AliasConfig,
    bucket: &str,
    key: &str,
    file: &Path,
) -> Result<()> {
    // 64 MiB を超える file は multipart upload で送る (mcli と同じパス)。
    const MULTIPART_THRESHOLD: u64 = 64 * 1024 * 1024;
    let meta = tokio::fs::metadata(file)
        .await
        .with_context(|| format!("stat local file {}", file.display()))?;
    if meta.len() > MULTIPART_THRESHOLD {
        return multipart_put(c, cfg, bucket, key, file, meta.len()).await;
    }
    let bytes = tokio::fs::read(file)
        .await
        .with_context(|| format!("read local file {}", file.display()))?;
    let path = format!("/{}/{}", bucket, encode_key(key));
    let resp = signed_request(
        c,
        cfg,
        reqwest::Method::PUT,
        &path,
        &[],
        Some(bytes),
        &[("content-type".into(), "application/octet-stream".into())],
    )
    .await?;
    check_status(&resp)?;
    Ok(())
}

/// S3 multipart upload (Initiate → UploadPart × N → Complete)。 part サイズ 16 MiB、
/// tokio::fs::File で chunk ごとに読むので file 全体をメモリに乗せない。
async fn multipart_put(
    c: &reqwest::Client,
    cfg: &AliasConfig,
    bucket: &str,
    key: &str,
    file: &Path,
    total_size: u64,
) -> Result<()> {
    use tokio::io::AsyncReadExt;
    const PART_SIZE: usize = 16 * 1024 * 1024;
    let path = format!("/{}/{}", bucket, encode_key(key));

    // 1. Initiate
    let resp = signed_request(
        c,
        cfg,
        reqwest::Method::POST,
        &path,
        &[("uploads", "")],
        None,
        &[("content-type".into(), "application/octet-stream".into())],
    )
    .await?;
    check_status(&resp)?;
    let init_body = resp.text().await?;
    let init: InitiateMultipartUploadResultXml = parse_xml(&init_body)?;
    let upload_id = init.upload_id;

    // 2. UploadPart × N
    let mut f = tokio::fs::File::open(file)
        .await
        .with_context(|| format!("open local file {}", file.display()))?;
    let mut parts: Vec<(u32, String)> = Vec::new();
    let mut part_num: u32 = 1;
    let mut buf = vec![0u8; PART_SIZE];
    let mut sent: u64 = 0;
    loop {
        // 先頭から PART_SIZE 分を buffer へ (部分充填を充填)
        let mut filled = 0usize;
        while filled < buf.len() {
            let n = f.read(&mut buf[filled..]).await?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled == 0 {
            break;
        }
        let part = buf[..filled].to_vec();
        let resp = signed_request(
            c,
            cfg,
            reqwest::Method::PUT,
            &path,
            &[
                ("partNumber", &part_num.to_string()),
                ("uploadId", &upload_id),
            ],
            Some(part),
            &[],
        )
        .await?;
        check_status(&resp)?;
        let etag = resp
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim_matches('"')
            .to_string();
        parts.push((part_num, etag));
        sent += filled as u64;
        eprintln!(
            "  part {} uploaded ({} / {} bytes)",
            part_num, sent, total_size
        );
        part_num += 1;
        if filled < buf.len() {
            break; // EOF
        }
    }

    // 3. Complete
    let mut cbody = String::from("<CompleteMultipartUpload>");
    for (n, etag) in &parts {
        cbody.push_str(&format!(
            "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>",
            n,
            xml_escape(etag)
        ));
    }
    cbody.push_str("</CompleteMultipartUpload>");
    let resp = signed_request(
        c,
        cfg,
        reqwest::Method::POST,
        &path,
        &[("uploadId", &upload_id)],
        Some(cbody.into_bytes()),
        &[("content-type".into(), "application/xml".into())],
    )
    .await?;
    check_status(&resp)?;
    Ok(())
}

// ─────────────────────────────────────────────
// cat
// ─────────────────────────────────────────────

async fn cmd_cat(target: &str) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("expected remote target"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("cat requires <alias>/<bucket>/<key>"))?;
    let key = r
        .key
        .ok_or_else(|| anyhow!("cat requires <alias>/<bucket>/<key>"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    let path = format!("/{}/{}", bucket, encode_key(&key));
    let resp = signed_request(&c, &cfg, reqwest::Method::GET, &path, &[], None, &[]).await?;
    check_status(&resp)?;
    // response body を chunk 単位に読んで stdout に流す (200 MB+ の file で client 側 OOM 回避)
    use futures::StreamExt as _;
    use tokio::io::AsyncWriteExt as _;
    let mut stream = resp.bytes_stream();
    let mut stdout = tokio::io::stdout();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        stdout.write_all(&chunk).await?;
    }
    stdout.flush().await?;
    Ok(())
}

// ─────────────────────────────────────────────
// rm
// ─────────────────────────────────────────────

/// mcli 互換の短い期間文字列 ("30d", "1h", "7d" 等) を chrono::Duration に parse。
/// 単位は s/m/h/d/w のいずれか、 はじめは数字。
fn parse_duration_short(s: &str) -> Result<chrono::Duration> {
    let s = s.trim();
    if s.is_empty() {
        return Err(anyhow!("empty duration"));
    }
    let last = s.chars().last().unwrap();
    let num_str = match last {
        's' | 'm' | 'h' | 'd' | 'w' => &s[..s.len() - 1],
        _ => return Err(anyhow!("duration must end in s/m/h/d/w: {}", s)),
    };
    let num: i64 = num_str
        .parse()
        .map_err(|e| anyhow!("cannot parse duration number {:?}: {}", num_str, e))?;
    Ok(match last {
        's' => chrono::Duration::seconds(num),
        'm' => chrono::Duration::minutes(num),
        'h' => chrono::Duration::hours(num),
        'd' => chrono::Duration::days(num),
        'w' => chrono::Duration::weeks(num),
        _ => unreachable!(),
    })
}

async fn cmd_rm(
    target: &str,
    recursive: bool,
    _force: bool,
    older_than: Option<&str>,
    version_id: Option<&str>,
) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("expected remote target"))?;
    let bucket = r
        .bucket
        .clone()
        .ok_or_else(|| anyhow!("rm requires <alias>/<bucket>[/...]"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    if let Some(vid) = version_id {
        if recursive {
            bail!("--version-id and --recursive are mutually exclusive");
        }
        let key = r
            .key
            .ok_or_else(|| anyhow!("rm --version-id requires <alias>/<bucket>/<key>"))?;
        let path = format!("/{}/{}", bucket, encode_key(&key));
        let resp = signed_request(
            &c,
            &cfg,
            reqwest::Method::DELETE,
            &path,
            &[("versionId", vid)],
            None,
            &[],
        )
        .await?;
        check_status(&resp)?;
        println!(
            "Removed `{}/{}/{}` (version {}).",
            r.alias, bucket, key, vid
        );
        return Ok(());
    }
    if recursive {
        let prefix = r.key.clone().unwrap_or_default();
        // --older-than があれば "現在 - 期間" より古い object のみ削除対象にする
        let cutoff: Option<chrono::DateTime<chrono::Utc>> = match older_than {
            Some(d) => {
                let dur = parse_duration_short(d)?;
                Some(chrono::Utc::now() - dur)
            }
            None => None,
        };
        let mut keys: Vec<String> = Vec::new();
        list_bucket_stream(&c, &cfg, &bucket, &prefix, "", &mut |o| {
            if let Some(cutoff) = cutoff {
                // last_modified は ISO 8601、 例: "2026-01-01T00:00:00.000Z"
                if let Ok(t) = chrono::DateTime::parse_from_rfc3339(&o.last_modified) {
                    if t.with_timezone(&chrono::Utc) < cutoff {
                        keys.push(o.key.clone());
                    }
                }
            } else {
                keys.push(o.key.clone());
            }
        })
        .await?;
        if keys.is_empty() {
            return Ok(());
        }
        let deleted = multi_object_delete(&c, &cfg, &bucket, &keys).await?;
        for k in deleted {
            println!("Removed `{}/{}/{}`.", r.alias, bucket, k);
        }
        Ok(())
    } else {
        let key = r
            .key
            .ok_or_else(|| anyhow!("rm requires <alias>/<bucket>/<key>"))?;
        let path = format!("/{}/{}", bucket, encode_key(&key));
        let resp = signed_request(&c, &cfg, reqwest::Method::DELETE, &path, &[], None, &[]).await?;
        check_status(&resp)?;
        println!("Removed `{}/{}/{}`.", r.alias, bucket, key);
        Ok(())
    }
}

/// mc undo: 対象 key の現在の Delete Marker を hard delete して元のオブジェクトを復元。
/// mcli の `mc rm --version-id <DM>` は client-s3.go の Stat 事前確認で 404 早期 return し
/// DELETE を送らないので DeleteMarker の hard delete が不可能。 mc-rust の undo は
/// GET /bucket?versions&prefix=<key> で IsLatest=true の DeleteMarker を探し、
/// DELETE /bucket/key?versionId=<VID> を直接送る (Stat 経由しない)。
async fn cmd_undo(target: &str) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("expected remote target"))?;
    let bucket = r
        .bucket
        .clone()
        .ok_or_else(|| anyhow!("undo requires <alias>/<bucket>/<key>"))?;
    let key = r
        .key
        .clone()
        .ok_or_else(|| anyhow!("undo requires <alias>/<bucket>/<key>"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    // 1. ListObjectVersions で対象 key の全 version を取得
    let list_path = format!("/{}", bucket);
    let resp = signed_request(
        &c,
        &cfg,
        reqwest::Method::GET,
        &list_path,
        &[("versions", ""), ("prefix", &key)],
        None,
        &[],
    )
    .await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("list versions failed: {}: {}", status, text);
    }
    let parsed: ListVersionsResultXml = parse_xml(&text)
        .with_context(|| format!("parse ListVersionsResult: {}", text))?;
    // 2. 対象 key で IsLatest=true の DeleteMarker を探す
    let dm = parsed
        .delete_markers
        .into_iter()
        .find(|d| d.key == key && d.is_latest)
        .ok_or_else(|| {
            anyhow!(
                "no current Delete Marker for `{}/{}/{}` (nothing to undo)",
                r.alias,
                bucket,
                key
            )
        })?;
    // 3. DELETE /bucket/key?versionId=<DM_VID> で hard delete
    let del_path = format!("/{}/{}", bucket, encode_key(&key));
    let resp = signed_request(
        &c,
        &cfg,
        reqwest::Method::DELETE,
        &del_path,
        &[("versionId", &dm.version_id)],
        None,
        &[],
    )
    .await?;
    check_status(&resp)?;
    // 4. 復元されたカレント (直前の Version) を報告する
    let prev = parsed
        .versions
        .into_iter()
        .find(|v| v.key == key);
    match prev {
        Some(v) => println!(
            "Restored `{}/{}/{}` (removed Delete Marker {}, current version now {}).",
            r.alias, bucket, key, dm.version_id, v.version_id
        ),
        None => println!(
            "Removed Delete Marker `{}/{}/{}` (VersionId {}). No prior version remained.",
            r.alias, bucket, key, dm.version_id
        ),
    }
    Ok(())
}

/// バケット削除。 --force で中の object を先に全削除してから bucket を削除する。
async fn cmd_rb(target: &str, force: bool) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("expected remote target"))?;
    let bucket = r
        .bucket
        .clone()
        .ok_or_else(|| anyhow!("rb requires <alias>/<bucket>"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    if force {
        // 1 st pass: list → multi_object_delete
        let mut keys: Vec<String> = Vec::new();
        list_bucket_stream(&c, &cfg, &bucket, "", "", &mut |o| {
            keys.push(o.key.clone());
        })
        .await?;
        for chunk in keys.chunks(1000) {
            let deleted = multi_object_delete(&c, &cfg, &bucket, chunk).await?;
            for k in deleted {
                eprintln!("Removing `{}/{}/{}`.", r.alias, bucket, k);
            }
        }
        // 2 nd pass: 残存 object がないか確認して、 残っていたら 1 個ずつ DELETE (保険)
        let mut remaining: Vec<String> = Vec::new();
        list_bucket_stream(&c, &cfg, &bucket, "", "", &mut |o| {
            remaining.push(o.key.clone());
        })
        .await?;
        for k in &remaining {
            let dpath = format!("/{}/{}", bucket, encode_key(k));
            let resp =
                signed_request(&c, &cfg, reqwest::Method::DELETE, &dpath, &[], None, &[]).await?;
            check_status(&resp)?;
            eprintln!("Removed `{}/{}/{}` (single).", r.alias, bucket, k);
        }
    }
    let path = format!("/{}", bucket);
    let resp = signed_request(&c, &cfg, reqwest::Method::DELETE, &path, &[], None, &[]).await?;
    if resp.status().is_success() || resp.status() == reqwest::StatusCode::NO_CONTENT {
        println!("Removed `{}/{}`.", r.alias, bucket);
        Ok(())
    } else if resp.status() == reqwest::StatusCode::CONFLICT {
        Err(anyhow!(
            "bucket {} is not empty; retry with --force",
            bucket
        ))
    } else {
        Err(anyhow!("rb failed: {}", resp.status()))
    }
}

/// stat: HEAD /:bucket/:key でメタ情報を取得して mcli 互換のフォーマットで表示。
async fn cmd_stat(target: &str) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("expected remote target"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("stat requires <alias>/<bucket>/<key>"))?;
    let key = r
        .key
        .ok_or_else(|| anyhow!("stat requires <alias>/<bucket>/<key>"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    let path = format!("/{}/{}", bucket, encode_key(&key));
    let resp = signed_request(&c, &cfg, reqwest::Method::HEAD, &path, &[], None, &[]).await?;
    check_status(&resp)?;
    let headers = resp.headers();
    let size = headers
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("0");
    let ctype = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream");
    let etag = headers
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim_matches('"');
    let last_modified = headers
        .get("last-modified")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    println!("Name      : {}", key);
    println!("Date      : {}", last_modified);
    println!("Size      : {} bytes", size);
    println!("ETag      : {}", etag);
    println!("Type      : file");
    println!("Metadata  :");
    println!("  Content-Type: {}", ctype);
    Ok(())
}

/// Multi-Object Delete (POST /:bucket?delete=)。 引数 keys をバッチに分けて削除する。
/// 返り値は削除成功した key のリスト。 S3 は 1 batch につき最大 1000 keys。
async fn multi_object_delete(
    c: &reqwest::Client,
    cfg: &AliasConfig,
    bucket: &str,
    keys: &[String],
) -> Result<Vec<String>> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    use md5::{Digest, Md5};
    let mut deleted = Vec::new();
    for chunk in keys.chunks(1000) {
        // request XML を手書き (Serialize でも作れるが まずしなめやかに)
        let mut body = String::from("<Delete>");
        for k in chunk {
            body.push_str(&format!(
                "<Object><Key>{}</Key></Object>",
                xml_escape(k)
            ));
        }
        body.push_str("</Delete>");
        let body_bytes = body.into_bytes();
        // Multi-Object Delete は S3 標準で Content-MD5 header 必須 (Go 版 minio は厳格)
        let md5_hash = Md5::digest(&body_bytes);
        let md5_b64 = B64.encode(md5_hash);
        let path = format!("/{}", bucket);
        let resp = signed_request(
            c,
            cfg,
            reqwest::Method::POST,
            &path,
            &[("delete", "")],
            Some(body_bytes),
            &[
                ("content-type".into(), "application/xml".into()),
                ("content-md5".into(), md5_b64),
            ],
        )
        .await?;
        check_status(&resp)?;
        let text = resp.text().await?;
        // silo-rust の DeleteResult を parse して <Deleted><Key>...</Key></Deleted> を抽出
        let parsed: DeleteResultXml = parse_xml(&text)?;
        for d in parsed.deleted {
            deleted.push(d.key);
        }
    }
    Ok(deleted)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// ─────────────────────────────────────────────
// mirror
// ─────────────────────────────────────────────

async fn cmd_mirror(src: &str, dst: &str, _remove: bool, overwrite: bool) -> Result<()> {
    let s = RemoteRef::parse(src);
    let d = RemoteRef::parse(dst);
    let c = client();
    match (s, d) {
        (Some(sr), None) => {
            let bucket = sr
                .bucket
                .clone()
                .ok_or_else(|| anyhow!("mirror source needs a bucket"))?;
            let prefix = sr.key.clone().unwrap_or_default();
            let cfg = alias_config(&sr.alias)?;
            let dst_root = PathBuf::from(dst);
            tokio::fs::create_dir_all(&dst_root).await.ok();

            let mut collected: BTreeMap<String, ObjectXml> = BTreeMap::new();
            list_bucket_stream(&c, &cfg, &bucket, &prefix, "", &mut |o| {
                collected.insert(o.key.clone(), ObjectXml {
                    key: o.key.clone(),
                    last_modified: o.last_modified.clone(),
                    size: o.size,
                    etag: o.etag.clone(),
                });
            })
            .await?;
            // 転送本体: size 一致で skip + 4 並列。
            // - silo-rust の etag は本家 minio と生成方式が異なるため etag 比較は使わず、
            //   size 一致で skip する (etcd snapshot や model は同名で内容が変わる
            //   ケースが実質無い運用のため、 size 一致で「転送済」と判定して安全)。
            // - --overwrite は「size 不一致時に上書きするかどうか」の意味に留める。
            //   size 一致は overwrite の有無にかかわらず常に skip する。
            use futures::stream::StreamExt;
            use std::sync::Arc;
            let c = Arc::new(c);
            let cfg = Arc::new(cfg);
            let bucket = Arc::new(bucket);
            let prefix = Arc::new(prefix);
            let dst_root = Arc::new(dst_root);
            let objects: Vec<ObjectXml> = collected.into_values().collect();
            let mut stream = futures::stream::iter(objects.into_iter().map(|obj| {
                let c = Arc::clone(&c);
                let cfg = Arc::clone(&cfg);
                let bucket = Arc::clone(&bucket);
                let prefix = Arc::clone(&prefix);
                let dst_root = Arc::clone(&dst_root);
                async move {
                    let rel = obj.key.strip_prefix(prefix.as_str()).unwrap_or(&obj.key);
                    let out_path = dst_root.join(rel.trim_start_matches('/'));
                    if let Ok(meta) = tokio::fs::metadata(&out_path).await {
                        // size 一致で skip 判定。 ただし remote 側の last_modified が
                        // local mtime より新しい場合は 「同名で内容更新」の可能性ありとして
                        // 再取得する (契約書の同名再アップロード、 モデル更新など)。
                        // last_modified の parse に失敗した場合や mtime 取得失敗時は
                        // size 一致のみで判定 (元の挙動を維持)。
                        let size_matches = meta.len() == obj.size;
                        let mut should_skip = size_matches;
                        if size_matches {
                            if let (Ok(remote), Ok(local)) = (
                                chrono::DateTime::parse_from_rfc3339(&obj.last_modified),
                                meta.modified(),
                            ) {
                                let local_chrono: chrono::DateTime<chrono::Utc> = local.into();
                                // 1 秒の許容誤差 (EFS mtime 精度と clock skew 対策)
                                if remote.with_timezone(&chrono::Utc)
                                    > local_chrono + chrono::Duration::seconds(1)
                                {
                                    should_skip = false;
                                }
                            }
                        }
                        if should_skip {
                            return Ok::<(), anyhow::Error>(());
                        }
                        if !overwrite {
                            return Ok(());
                        }
                    }
                    if let Some(parent) = out_path.parent() {
                        tokio::fs::create_dir_all(parent).await.ok();
                    }
                    get_to_file(&c, &cfg, bucket.as_str(), &obj.key, &out_path).await?;
                    println!("`{}/{}` -> `{}`", bucket.as_str(), obj.key, out_path.display());
                    Ok(())
                }
            })).buffer_unordered(4);
            while let Some(r) = stream.next().await {
                r?;
            }
            Ok(())
        }
        (None, Some(dr)) => {
            let bucket = dr
                .bucket
                .clone()
                .ok_or_else(|| anyhow!("mirror destination needs a bucket"))?;
            let prefix = dr.key.clone().unwrap_or_default();
            let cfg = alias_config(&dr.alias)?;
            let src_root = PathBuf::from(src);
            let files = collect_files(&src_root).await?;
            for f in files {
                let rel = f.strip_prefix(&src_root).unwrap_or(&f);
                let key = if prefix.is_empty() {
                    rel.to_string_lossy().replace('\\', "/")
                } else {
                    format!(
                        "{}/{}",
                        prefix.trim_end_matches('/'),
                        rel.to_string_lossy().replace('\\', "/")
                    )
                };
                put_from_file(&c, &cfg, &bucket, &key, &f).await?;
                println!("`{}` -> `{}/{}`", f.display(), bucket, key);
            }
            Ok(())
        }
        (Some(_), Some(_)) => bail!("remote-to-remote mirror is not implemented yet"),
        (None, None) => bail!("at least one side of mirror must be a remote"),
    }
}

fn collect_files<'a>(
    root: &'a Path,
) -> futures::future::BoxFuture<'a, Result<Vec<PathBuf>>> {
    Box::pin(async move {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let mut rd = tokio::fs::read_dir(&dir).await?;
            while let Some(ent) = rd.next_entry().await? {
                let ft = ent.file_type().await?;
                let path = ent.path();
                if ft.is_dir() {
                    stack.push(path);
                } else if ft.is_file() {
                    out.push(path);
                }
            }
        }
        Ok(out)
    })
}

// ─────────────────────────────────────────────
// 共通
// ─────────────────────────────────────────────

fn parse_xml<'a, T: Deserialize<'a>>(s: &'a str) -> Result<T> {
    quick_xml::de::from_str(s).map_err(|e| anyhow!("XML parse error: {}", e))
}

fn check_status(resp: &reqwest::Response) -> Result<()> {
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(anyhow!("HTTP {}", resp.status()))
    }
}

fn encode_key(key: &str) -> String {
    use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS};
    // S3 のキー: '/' はディレクトリ区切りとしてそのまま送る。
    const KEY_SET: &AsciiSet = &CONTROLS
        .add(b' ').add(b'"').add(b'#').add(b'<').add(b'>').add(b'?')
        .add(b'`').add(b'{').add(b'}').add(b'%');
    utf8_percent_encode(key, KEY_SET).to_string()
}

// ─────────────────────────────────────────────
// AWS Signature V4 (client 側の生成)
// ─────────────────────────────────────────────
//
// silo-rust の sigv4.rs (検証側) と対称に、 mc 側で Authorization ヘッダを生成する。
// 現状は UNSIGNED-PAYLOAD ではなく実 sha256 を送る (mcli / minio-go と同等)。
// STREAMING-*-PAYLOAD (chunked upload) は今後の拡張、 現在は single-shot PUT のみ。

fn uri_encode_seg(input: &str, encode_slash: bool) -> String {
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

fn canonical_query_sig(url: &url::Url) -> String {
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    if pairs.is_empty() {
        return String::new();
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    pairs
        .into_iter()
        .map(|(k, v)| format!("{}={}", uri_encode_seg(&k, true), uri_encode_seg(&v, true)))
        .collect::<Vec<_>>()
        .join("&")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac key length is arbitrary");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn derive_signing_key(secret: &str, date_stamp: &str, region: &str, service: &str) -> Vec<u8> {
    let k_secret = format!("AWS4{}", secret);
    let k_date = hmac_sha256(k_secret.as_bytes(), date_stamp.as_bytes());
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    hmac_sha256(&k_service, b"aws4_request")
}

/// 追加ヘッダ (name は小文字で正規化)。 SigV4 の SignedHeaders に含める。
type Header = (String, String);

/// SigV4 で署名して request を送る。 credential が空なら anonymous で送る。
async fn sign_and_send(
    c: &reqwest::Client,
    cfg: &AliasConfig,
    method: reqwest::Method,
    url: url::Url,
    body: Option<Vec<u8>>,
    extra_headers: &[Header],
) -> Result<reqwest::Response> {
    // anonymous fallback (credential 未設定時)
    if cfg.access_key.is_empty() || cfg.secret_key.is_empty() {
        let mut rb = c.request(method, url);
        for (k, v) in extra_headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        if let Some(b) = body {
            rb = rb.body(b);
        }
        return Ok(rb.send().await?);
    }

    let now = chrono::Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();

    // host header (default port なら省略、 それ以外は host:port)
    let host = url.host_str().ok_or_else(|| anyhow!("no host"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| anyhow!("no port"))?;
    let default_port = matches!((url.scheme(), port), ("http", 80) | ("https", 443));
    let host_hdr = if default_port {
        host.to_string()
    } else {
        format!("{}:{}", host, port)
    };

    // body sha256 (empty body は e3b0c44... = SHA256(""))
    let body_slice = body.as_deref().unwrap_or(&[]);
    let payload_hash = hex::encode(Sha256::digest(body_slice));

    // signed headers: host, x-amz-content-sha256, x-amz-date + extra
    let mut all: Vec<Header> = vec![
        ("host".into(), host_hdr.clone()),
        ("x-amz-content-sha256".into(), payload_hash.clone()),
        ("x-amz-date".into(), amz_date.clone()),
    ];
    for (k, v) in extra_headers {
        all.push((k.to_ascii_lowercase(), v.clone()));
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let signed_headers = all
        .iter()
        .map(|(k, _)| k.as_str())
        .collect::<Vec<_>>()
        .join(";");

    // silo-rust の canonical_uri と対称: url::Url が既に percent-encode 済
    // (日本語や UTF-8 特殊文字) の path を返すので、 まず percent_decode で
    // raw に戻してから uri_encode_seg で再 encode する。 さもないと %E9...
    // が %25E9... に double-encode されて signature 不一致になる (raw の
    // `(` `)` を含む key で顕在化)。
    let decoded_path = percent_encoding::percent_decode_str(url.path())
        .decode_utf8_lossy()
        .into_owned();
    let c_uri = uri_encode_seg(&decoded_path, false);
    let c_query = canonical_query_sig(&url);
    let c_headers = all
        .iter()
        .map(|(k, v)| format!("{}:{}\n", k, v.trim()))
        .collect::<String>();
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.as_str(),
        c_uri,
        c_query,
        c_headers,
        signed_headers,
        payload_hash
    );
    let cr_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));

    let scope = format!(
        "{}/{}/{}/aws4_request",
        date_stamp, cfg.region, cfg.service
    );
    let string_to_sign = format!("AWS4-HMAC-SHA256\n{}\n{}\n{}", amz_date, scope, cr_hash);

    let signing_key = derive_signing_key(&cfg.secret_key, &date_stamp, &cfg.region, &cfg.service);
    let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        cfg.access_key, scope, signed_headers, signature
    );

    let mut rb = c
        .request(method, url)
        .header("x-amz-date", &amz_date)
        .header("x-amz-content-sha256", &payload_hash)
        .header("authorization", &authorization);
    for (k, v) in extra_headers {
        rb = rb.header(k.as_str(), v.as_str());
    }
    if let Some(b) = body {
        rb = rb.body(b);
    }
    Ok(rb.send().await?)
}

/// 便利ラッパー: alias 指定で URL を組み立てて sign_and_send する。
async fn signed_request(
    c: &reqwest::Client,
    cfg: &AliasConfig,
    method: reqwest::Method,
    path: &str,
    query: &[(&str, &str)],
    body: Option<Vec<u8>>,
    extra_headers: &[Header],
) -> Result<reqwest::Response> {
    let mut url = url::Url::parse(&format!("{}{}", cfg.endpoint, path))
        .with_context(|| format!("build url: {}{}", cfg.endpoint, path))?;
    if !query.is_empty() {
        let mut qp = url.query_pairs_mut();
        for (k, v) in query {
            qp.append_pair(k, v);
        }
        drop(qp);
    }
    sign_and_send(c, cfg, method, url, body, extra_headers).await
}

// ─────────────────────────────────────────────
// mv (cp + rm、 mcli 互換)
// ─────────────────────────────────────────────

async fn cmd_mv(src: &str, dst: &str) -> Result<()> {
    // まず cp、 成功したら src を削除する。
    // remote → remote / local → remote / remote → local / local → local すべて対応
    // (cp が対応する範囲に従う)。
    cmd_cp(src, dst).await?;
    if let Some(sr) = RemoteRef::parse(src) {
        let bucket = sr
            .bucket
            .ok_or_else(|| anyhow!("mv source needs <alias>/<bucket>/<key>"))?;
        let key = sr
            .key
            .ok_or_else(|| anyhow!("mv source needs <alias>/<bucket>/<key>"))?;
        let cfg = alias_config(&sr.alias)?;
        let c = client();
        let path = format!("/{}/{}", bucket, encode_key(&key));
        let resp =
            signed_request(&c, &cfg, reqwest::Method::DELETE, &path, &[], None, &[]).await?;
        check_status(&resp)?;
    } else {
        tokio::fs::remove_file(src)
            .await
            .with_context(|| format!("remove local {}", src))?;
    }
    Ok(())
}

// ─────────────────────────────────────────────
// pipe (標準入力から object を put)
// ─────────────────────────────────────────────

async fn cmd_pipe(target: &str, content_type: Option<&str>) -> Result<()> {
    use tokio::io::AsyncReadExt;
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("pipe requires remote target"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("pipe requires <alias>/<bucket>/<key>"))?;
    let key = r
        .key
        .ok_or_else(|| anyhow!("pipe requires <alias>/<bucket>/<key>"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    let ct = content_type.unwrap_or("application/octet-stream").to_string();
    // stdin を全読 (mcli の pipe は stream 化しているが、 まず MVP は memory)。
    // 64 MiB 超は tempfile 経由で multipart_put に渡す。
    const MULTIPART_THRESHOLD: usize = 64 * 1024 * 1024;
    let mut stdin = tokio::io::stdin();
    let mut buf: Vec<u8> = Vec::new();
    stdin.read_to_end(&mut buf).await?;
    if buf.len() > MULTIPART_THRESHOLD {
        let tmp = std::env::temp_dir().join(format!(
            "mc-rust-pipe-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
        ));
        tokio::fs::write(&tmp, &buf).await?;
        let size = buf.len() as u64;
        drop(buf);
        let result = multipart_put(&c, &cfg, &bucket, &key, &tmp, size).await;
        let _ = tokio::fs::remove_file(&tmp).await;
        return result;
    }
    let path = format!("/{}/{}", bucket, encode_key(&key));
    let resp = signed_request(
        &c,
        &cfg,
        reqwest::Method::PUT,
        &path,
        &[],
        Some(buf),
        &[("content-type".into(), ct)],
    )
    .await?;
    check_status(&resp)?;
    Ok(())
}

// ─────────────────────────────────────────────
// share (SigV4 Presigned URL の発行)
// ─────────────────────────────────────────────

async fn cmd_share(target: &str, expire: &str) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("share requires remote target"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("share requires <alias>/<bucket>/<key>"))?;
    let key = r
        .key
        .ok_or_else(|| anyhow!("share requires <alias>/<bucket>/<key>"))?;
    let cfg = alias_config(&r.alias)?;
    if cfg.access_key.is_empty() || cfg.secret_key.is_empty() {
        bail!("share requires access_key / secret_key (匿名 alias では発行不可)");
    }
    let dur = parse_duration_short(expire)?;
    let expires_sec = dur.num_seconds();
    if expires_sec <= 0 {
        bail!("share expire must be positive: {}", expire);
    }
    if expires_sec > 7 * 24 * 3600 {
        bail!("share expire max is 7 days (168h), got {} sec", expires_sec);
    }
    let url = presign_get_url(&cfg, &bucket, &key, expires_sec as u64)?;
    println!("URL: {}", url);
    let now = chrono::Utc::now();
    let expire_at = now + dur;
    println!("Expire: {}", expire_at.to_rfc3339());
    Ok(())
}

/// SigV4 の Presigned URL (GET) を生成する。 X-Amz-* を query に埋める形式。
/// AWS の Presigned URL 上限は 7 日。 匿名 alias では動作しない。
fn presign_get_url(cfg: &AliasConfig, bucket: &str, key: &str, expires_sec: u64) -> Result<String> {
    let now = chrono::Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let scope = format!("{}/{}/{}/aws4_request", date_stamp, cfg.region, cfg.service);
    let credential = format!("{}/{}", cfg.access_key, scope);

    let path = format!("/{}/{}", bucket, encode_key(key));
    let mut url = url::Url::parse(&format!("{}{}", cfg.endpoint, path))
        .with_context(|| format!("build url: {}{}", cfg.endpoint, path))?;

    // host header の値 (default port は省略)
    let host = url.host_str().ok_or_else(|| anyhow!("no host"))?;
    let port = url
        .port_or_known_default()
        .ok_or_else(|| anyhow!("no port"))?;
    let default_port = matches!((url.scheme(), port), ("http", 80) | ("https", 443));
    let host_hdr = if default_port {
        host.to_string()
    } else {
        format!("{}:{}", host, port)
    };

    // X-Amz-* を query に付加 (Signature 以外はここまでで確定)
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("X-Amz-Algorithm", "AWS4-HMAC-SHA256");
        qp.append_pair("X-Amz-Credential", &credential);
        qp.append_pair("X-Amz-Date", &amz_date);
        qp.append_pair("X-Amz-Expires", &expires_sec.to_string());
        qp.append_pair("X-Amz-SignedHeaders", "host");
    }

    // canonical request の組立
    // silo-rust の canonical_uri と対称: url::Url が既に percent-encode 済
    // (日本語や UTF-8 特殊文字) の path を返すので、 まず percent_decode で
    // raw に戻してから uri_encode_seg で再 encode する (sign_and_send と同じ)。
    let decoded_path = percent_encoding::percent_decode_str(url.path())
        .decode_utf8_lossy()
        .into_owned();
    let c_uri = uri_encode_seg(&decoded_path, false);
    let c_query = canonical_query_sig(&url);
    let c_headers = format!("host:{}\n", host_hdr);
    let signed_headers = "host";
    let payload_hash = "UNSIGNED-PAYLOAD";
    let canonical_request = format!(
        "GET\n{}\n{}\n{}\n{}\n{}",
        c_uri, c_query, c_headers, signed_headers, payload_hash
    );
    let cr_hash = hex::encode(Sha256::digest(canonical_request.as_bytes()));
    let string_to_sign = format!("AWS4-HMAC-SHA256\n{}\n{}\n{}", amz_date, scope, cr_hash);
    let signing_key = derive_signing_key(&cfg.secret_key, &date_stamp, &cfg.region, &cfg.service);
    let signature = hex::encode(hmac_sha256(&signing_key, string_to_sign.as_bytes()));
    url.query_pairs_mut()
        .append_pair("X-Amz-Signature", &signature);
    Ok(url.to_string())
}

// ─────────────────────────────────────────────
// head (先頭 N 行 or N バイト)
// ─────────────────────────────────────────────

async fn cmd_head(target: &str, lines: usize, bytes: Option<u64>) -> Result<()> {
    use tokio::io::AsyncWriteExt as _;
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("head requires remote target"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("head requires <alias>/<bucket>/<key>"))?;
    let key = r
        .key
        .ok_or_else(|| anyhow!("head requires <alias>/<bucket>/<key>"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    let path = format!("/{}/{}", bucket, encode_key(&key));
    let extra: Vec<Header> = if let Some(nb) = bytes {
        vec![(
            "range".into(),
            format!("bytes=0-{}", nb.saturating_sub(1)),
        )]
    } else {
        // 行モードは default で先頭 1 MB を取り、 その中で N 行を切り出す
        // (S3 に「N 行」の概念はない。 大きい行のときは --bytes 指定を推奨)
        vec![(
            "range".into(),
            format!("bytes=0-{}", 1024 * 1024 - 1),
        )]
    };
    let resp = signed_request(&c, &cfg, reqwest::Method::GET, &path, &[], None, &extra).await?;
    check_status(&resp)?;
    let body = resp.bytes().await?;
    if bytes.is_some() {
        let mut stdout = tokio::io::stdout();
        stdout.write_all(&body).await?;
        stdout.flush().await?;
        return Ok(());
    }
    let text = String::from_utf8_lossy(&body);
    for (i, line) in text.lines().enumerate() {
        if i >= lines {
            break;
        }
        println!("{}", line);
    }
    Ok(())
}

// ─────────────────────────────────────────────
// alias set / list / remove (~/.mc/config.json)
// ─────────────────────────────────────────────

async fn cmd_alias(cmd: AliasCmd) -> Result<()> {
    match cmd {
        AliasCmd::Set {
            alias,
            url,
            access_key,
            secret_key,
            api,
        } => {
            let mut cfg = read_mc_config_file()?;
            cfg.aliases.insert(
                alias.clone(),
                McAliasEntry {
                    url,
                    access_key,
                    secret_key,
                    api,
                    path: default_mc_alias_path(),
                },
            );
            write_mc_config_file(&cfg)?;
            println!("Added `{}` successfully.", alias);
        }
        AliasCmd::List => {
            let cfg = read_mc_config_file()?;
            if cfg.aliases.is_empty() {
                println!("(no aliases)");
            } else {
                for (name, entry) in &cfg.aliases {
                    println!("{:20} URL: {}", name, entry.url);
                    println!("{:20} AccessKey: {}", "", entry.access_key);
                    println!("{:20} API: {}", "", entry.api);
                    println!("{:20} Path: {}", "", entry.path);
                }
            }
        }
        AliasCmd::Remove { alias } => {
            let mut cfg = read_mc_config_file()?;
            if cfg.aliases.remove(&alias).is_some() {
                write_mc_config_file(&cfg)?;
                println!("Removed `{}` successfully.", alias);
            } else {
                bail!("alias `{}` not found", alias);
            }
        }
    }
    Ok(())
}

// ─────────────────────────────────────────────
// tag (S3 Object / Bucket Tagging、 mcli 互換)
// ─────────────────────────────────────────────

/// Tagging XML の deserialize 用 (S3 が返す `<Tagging><TagSet><Tag>...`)
#[derive(Debug, serde::Deserialize)]
struct TaggingDoc {
    #[serde(rename = "TagSet", default)]
    tag_set: TagSetDoc,
}

#[derive(Debug, Default, serde::Deserialize)]
struct TagSetDoc {
    #[serde(rename = "Tag", default)]
    tags: Vec<TagEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct TagEntry {
    #[serde(rename = "Key")]
    key: String,
    #[serde(rename = "Value")]
    value: String,
}

async fn cmd_tag(cmd: TagCmd) -> Result<()> {
    match cmd {
        TagCmd::Set { target, tags } => cmd_tag_set(&target, &tags).await,
        TagCmd::List { target } => cmd_tag_list(&target).await,
        TagCmd::Remove { target } => cmd_tag_remove(&target).await,
    }
}

async fn cmd_tag_set(target: &str, tag_spec: &str) -> Result<()> {
    let (alias, bucket, key) = split_tag_target(target)?;
    let cfg = alias_config(&alias)?;
    let c = client();
    // "k1=v1;k2=v2" → Vec<(k, v)>
    let mut entries: Vec<(String, String)> = Vec::new();
    for pair in tag_spec.split(';') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').ok_or_else(|| {
            anyhow!("tag entry must be `key=value` (got {:?})", pair)
        })?;
        entries.push((k.trim().to_string(), v.trim().to_string()));
    }
    if entries.is_empty() {
        bail!("no tags parsed from --tags {:?}", tag_spec);
    }
    let xml = build_tagging_xml(&entries);
    let path = match key.as_deref() {
        Some(k) => format!("/{}/{}", bucket, encode_key(k)),
        None => format!("/{}", bucket),
    };
    let resp = signed_request(
        &c,
        &cfg,
        reqwest::Method::PUT,
        &path,
        &[("tagging", "")],
        Some(xml.into_bytes()),
        &[("content-type".into(), "application/xml".into())],
    )
    .await?;
    check_status(&resp)?;
    println!("Tags set on {}.", target);
    Ok(())
}

async fn cmd_tag_list(target: &str) -> Result<()> {
    let (alias, bucket, key) = split_tag_target(target)?;
    let cfg = alias_config(&alias)?;
    let c = client();
    let path = match key.as_deref() {
        Some(k) => format!("/{}/{}", bucket, encode_key(k)),
        None => format!("/{}", bucket),
    };
    let resp = signed_request(
        &c,
        &cfg,
        reqwest::Method::GET,
        &path,
        &[("tagging", "")],
        None,
        &[],
    )
    .await?;
    let status = resp.status();
    let body = resp.bytes().await?;
    if !status.is_success() {
        bail!(
            "GetTagging failed: HTTP {} body={:?}",
            status,
            String::from_utf8_lossy(&body).chars().take(400).collect::<String>()
        );
    }
    let doc: TaggingDoc = quick_xml::de::from_reader(&body[..])
        .with_context(|| "parse Tagging XML")?;
    if doc.tag_set.tags.is_empty() {
        println!("(no tags)");
    } else {
        for t in &doc.tag_set.tags {
            println!("{}={}", t.key, t.value);
        }
    }
    Ok(())
}

async fn cmd_tag_remove(target: &str) -> Result<()> {
    let (alias, bucket, key) = split_tag_target(target)?;
    let cfg = alias_config(&alias)?;
    let c = client();
    let path = match key.as_deref() {
        Some(k) => format!("/{}/{}", bucket, encode_key(k)),
        None => format!("/{}", bucket),
    };
    let resp = signed_request(
        &c,
        &cfg,
        reqwest::Method::DELETE,
        &path,
        &[("tagging", "")],
        None,
        &[],
    )
    .await?;
    check_status(&resp)?;
    println!("Tags removed from {}.", target);
    Ok(())
}

/// `alias/bucket[/key...]` を (alias, bucket, key?) に割る。
fn split_tag_target(target: &str) -> Result<(String, String, Option<String>)> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("tag target must be remote"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("tag target needs at least alias/bucket"))?;
    Ok((r.alias, bucket, r.key))
}

/// `<Tagging><TagSet><Tag><Key>..</Key><Value>..</Value></Tag>...</TagSet></Tagging>` を生成する。
fn build_tagging_xml(entries: &[(String, String)]) -> String {
    let mut s = String::new();
    s.push_str(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    s.push_str(r#"<Tagging xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><TagSet>"#);
    for (k, v) in entries {
        s.push_str("<Tag><Key>");
        s.push_str(&xml_escape(k));
        s.push_str("</Key><Value>");
        s.push_str(&xml_escape(v));
        s.push_str("</Value></Tag>");
    }
    s.push_str("</TagSet></Tagging>");
    s
}

// ─────────────────────────────────────────────
// du / find / tree / diff
// ─────────────────────────────────────────────

/// `10MB` `1GiB` `500` などのサイズ表記をバイト数にパースする (mcli 互換)。
fn parse_size_spec(s: &str) -> Result<u64> {
    let s = s.trim();
    if s.is_empty() {
        bail!("empty size spec");
    }
    let bytes = s.as_bytes();
    let mut split = bytes.len();
    for (i, b) in bytes.iter().enumerate() {
        if !b.is_ascii_digit() && *b != b'.' {
            split = i;
            break;
        }
    }
    let (num_part, unit_part) = s.split_at(split);
    let n: f64 = num_part
        .parse()
        .map_err(|_| anyhow!("bad size number: {:?}", num_part))?;
    let mul: u64 = match unit_part.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" => 1_000,
        "ki" | "kib" => 1_024,
        "m" | "mb" => 1_000_000,
        "mi" | "mib" => 1_048_576,
        "g" | "gb" => 1_000_000_000,
        "gi" | "gib" => 1_073_741_824,
        "t" | "tb" => 1_000_000_000_000,
        "ti" | "tib" => 1_099_511_627_776,
        other => bail!("unknown size unit: {:?}", other),
    };
    Ok((n * mul as f64) as u64)
}

/// `10MB` `1.2GiB` に整形する (10 進表記)。
fn human_size(bytes: u64) -> String {
    const UNITS: &[(&str, u64)] = &[
        ("PB", 1_000_000_000_000_000),
        ("TB", 1_000_000_000_000),
        ("GB", 1_000_000_000),
        ("MB", 1_000_000),
        ("kB", 1_000),
    ];
    for (u, base) in UNITS {
        if bytes >= *base {
            return format!("{:.2} {}", bytes as f64 / *base as f64, u);
        }
    }
    format!("{} B", bytes)
}

/// glob (`*.log` / `foo?.txt` / `[abc]*.bin`) を素朴にマッチする。
/// mcli の --name も同様に「末尾セグメント (basename) に対する glob」 で動く。
fn glob_match(pattern: &str, s: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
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
                    b'[' => {
                        // シンプルな [chars] マッチ、 [!...] は未サポート
                        let close = p[pi + 1..].iter().position(|b| *b == b']');
                        if let Some(off) = close {
                            let set = &p[pi + 1..pi + 1 + off];
                            if set.contains(&s[si]) {
                                pi += off + 2;
                                si += 1;
                                continue;
                            }
                        }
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
    go(pattern.as_bytes(), s.as_bytes())
}

/// alias/bucket[/prefix] を分解する。
fn parse_remote_prefix(target: &str) -> Result<(String, String, String)> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("expected remote target"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("target needs at least alias/bucket"))?;
    let prefix = r.key.unwrap_or_default();
    Ok((r.alias, bucket, prefix))
}

/// 対象 prefix 配下の全 object を集めて返す (再帰、 delimiter なし)。
/// list_bucket_stream は internal に `[DIR]` を println するので、
/// du / find / tree / diff などの純粋集計用には使えない。 直接 signed_request で叩く。
async fn collect_all_objects(
    c: &reqwest::Client,
    cfg: &AliasConfig,
    bucket: &str,
    prefix: &str,
) -> Result<Vec<ObjectXml>> {
    let path = format!("/{}", bucket);
    let mut collected: Vec<ObjectXml> = Vec::new();
    let mut continuation_token: Option<String> = None;
    loop {
        let mut query: Vec<(&str, &str)> = vec![
            ("list-type", "2"),
            ("prefix", prefix),
            ("delimiter", ""),
            ("max-keys", "1000"),
        ];
        if let Some(ref t) = continuation_token {
            query.push(("continuation-token", t.as_str()));
        }
        let resp = signed_request(
            c,
            cfg,
            reqwest::Method::GET,
            &path,
            &query,
            None,
            &[],
        )
        .await?;
        check_status(&resp)?;
        let text = resp.text().await?;
        let list: ListBucketResult = parse_xml(&text)?;
        collected.extend(list.contents);
        if list.is_truncated {
            if let Some(t) = list.next_continuation_token {
                continuation_token = Some(t);
                continue;
            }
            eprintln!("(warning: listing truncated but server returned no NextContinuationToken; stopping)");
        }
        break;
    }
    Ok(collected)
}

async fn cmd_du(target: &str, depth: Option<usize>) -> Result<()> {
    let (alias, bucket, prefix) = parse_remote_prefix(target)?;
    let cfg = alias_config(&alias)?;
    let c = client();
    let objs = collect_all_objects(&c, &cfg, &bucket, &prefix).await?;

    // depth 指定なしなら合計だけ、 depth 指定ありなら prefix 直下の N 階層ごとに集計する。
    let base_depth = if prefix.is_empty() {
        0
    } else {
        prefix.trim_end_matches('/').split('/').count()
    };
    let mut groups: std::collections::BTreeMap<String, (u64, u64)> =
        std::collections::BTreeMap::new();
    for o in &objs {
        let key_after: Vec<&str> = o
            .key
            .trim_start_matches(prefix.as_str())
            .split('/')
            .collect();
        let bucket_root = format!("{}/{}", bucket, prefix);
        let group_key = match depth {
            None => bucket_root.trim_end_matches('/').to_string(),
            Some(d) => {
                let mut segs: Vec<&str> = key_after.iter().take(d).copied().collect();
                if key_after.len() > d {
                    segs.push("");
                }
                let sub = segs.join("/");
                format!("{}/{}", bucket_root.trim_end_matches('/'), sub)
            }
        };
        let e = groups.entry(group_key).or_insert((0, 0));
        e.0 += o.size;
        e.1 += 1;
    }
    let _ = base_depth;
    if groups.is_empty() {
        println!("(empty)");
        return Ok(());
    }
    for (path, (size, count)) in &groups {
        println!("{:>12}  ({} objects) {}", human_size(*size), count, path);
    }
    Ok(())
}

async fn cmd_find(
    target: &str,
    name: Option<&str>,
    larger: Option<&str>,
    smaller: Option<&str>,
) -> Result<()> {
    let (alias, bucket, prefix) = parse_remote_prefix(target)?;
    let cfg = alias_config(&alias)?;
    let c = client();
    let min_size = larger.map(parse_size_spec).transpose()?;
    let max_size = smaller.map(parse_size_spec).transpose()?;
    let objs = collect_all_objects(&c, &cfg, &bucket, &prefix).await?;
    for o in &objs {
        if let Some(min) = min_size {
            if o.size < min {
                continue;
            }
        }
        if let Some(max) = max_size {
            if o.size > max {
                continue;
            }
        }
        if let Some(pat) = name {
            let base = o.key.rsplit_once('/').map(|(_, b)| b).unwrap_or(&o.key);
            if !glob_match(pat, base) {
                continue;
            }
        }
        println!("{}/{}", bucket, o.key);
    }
    Ok(())
}

async fn cmd_tree(target: &str, depth: Option<usize>) -> Result<()> {
    let (alias, bucket, prefix) = parse_remote_prefix(target)?;
    let cfg = alias_config(&alias)?;
    let c = client();
    let objs = collect_all_objects(&c, &cfg, &bucket, &prefix).await?;
    // key を prefix 剥がしてセグメントに分解、 tree 構造に集約する。
    // シンプルに sorted list → indent で表現。
    let mut all_paths: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for o in &objs {
        let rel = o.key.trim_start_matches(prefix.as_str()).to_string();
        let segs: Vec<&str> = rel.split('/').collect();
        for i in 1..=segs.len() {
            let sub = segs[..i].join("/");
            if let Some(d) = depth {
                if i > d {
                    break;
                }
            }
            all_paths.insert(sub);
        }
    }
    let root = if prefix.is_empty() {
        format!("{}", bucket)
    } else {
        format!("{}/{}", bucket, prefix.trim_end_matches('/'))
    };
    println!("{}", root);
    for p in &all_paths {
        let level = p.matches('/').count();
        let indent = "  ".repeat(level);
        let name = p.rsplit_once('/').map(|(_, b)| b).unwrap_or(p.as_str());
        println!("{}├── {}", indent, name);
    }
    Ok(())
}

async fn cmd_diff(first: &str, second: &str) -> Result<()> {
    let (a_map, a_label) = collect_diff_side(first).await?;
    let (b_map, b_label) = collect_diff_side(second).await?;
    let mut keys: std::collections::BTreeSet<&String> = std::collections::BTreeSet::new();
    keys.extend(a_map.keys());
    keys.extend(b_map.keys());
    let mut any = false;
    for k in keys {
        match (a_map.get(k), b_map.get(k)) {
            (Some(av), Some(bv)) if av == bv => {}
            (Some(av), Some(bv)) => {
                println!("! {}  ({} vs {} bytes)", k, av, bv);
                any = true;
            }
            (Some(_), None) => {
                println!("< {}  (only in {})", k, a_label);
                any = true;
            }
            (None, Some(_)) => {
                println!("> {}  (only in {})", k, b_label);
                any = true;
            }
            (None, None) => {}
        }
    }
    if !any {
        println!("(no differences)");
    }
    Ok(())
}

/// diff の片側を key → size の map で返す (remote / local 対応)。
async fn collect_diff_side(target: &str) -> Result<(std::collections::BTreeMap<String, u64>, String)> {
    if let Some(r) = RemoteRef::parse(target) {
        let cfg = alias_config(&r.alias)?;
        let c = client();
        let bucket = r
            .bucket
            .clone()
            .ok_or_else(|| anyhow!("diff remote side needs a bucket"))?;
        let prefix = r.key.clone().unwrap_or_default();
        let objs = collect_all_objects(&c, &cfg, &bucket, &prefix).await?;
        let mut m = std::collections::BTreeMap::new();
        for o in &objs {
            let rel = o.key.trim_start_matches(prefix.as_str()).trim_start_matches('/').to_string();
            m.insert(rel, o.size);
        }
        Ok((m, target.to_string()))
    } else {
        // local ディレクトリを再帰列挙。
        let root = std::path::PathBuf::from(target);
        let mut m = std::collections::BTreeMap::new();
        walk_local_dir(&root, &root, &mut m).await?;
        Ok((m, target.to_string()))
    }
}

fn walk_local_dir<'a>(
    root: &'a std::path::Path,
    dir: &'a std::path::Path,
    out: &'a mut std::collections::BTreeMap<String, u64>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let mut rd = tokio::fs::read_dir(dir).await?;
        while let Some(entry) = rd.next_entry().await? {
            let path = entry.path();
            let ft = entry.file_type().await?;
            if ft.is_dir() {
                walk_local_dir(root, &path, out).await?;
            } else if ft.is_file() {
                let meta = tokio::fs::metadata(&path).await?;
                let rel = path
                    .strip_prefix(root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel, meta.len());
            }
        }
        Ok(())
    })
}

// ─────────────────────────────────────────────
// anonymous (mcli 互換の canned bucket policy: none/download/upload/public)
// ─────────────────────────────────────────────

async fn cmd_anonymous(cmd: AnonymousCmd) -> Result<()> {
    match cmd {
        AnonymousCmd::Set { target, policy } => cmd_anonymous_set(&target, &policy).await,
        AnonymousCmd::Get { target } => cmd_anonymous_get(&target).await,
        AnonymousCmd::List { target } => cmd_anonymous_list(&target).await,
    }
}

async fn cmd_anonymous_set(target: &str, policy_kind: &str) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("anonymous target must be remote"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("anonymous target needs alias/bucket"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    let path = format!("/{}", bucket);
    match policy_kind {
        "none" => {
            // policy を削除
            let resp = signed_request(
                &c,
                &cfg,
                reqwest::Method::DELETE,
                &path,
                &[("policy", "")],
                None,
                &[],
            )
            .await?;
            check_status(&resp)?;
            println!("Access permission for `{}` is set to `none`.", target);
        }
        "download" | "upload" | "public" => {
            let json = canned_bucket_policy(&bucket, policy_kind);
            let resp = signed_request(
                &c,
                &cfg,
                reqwest::Method::PUT,
                &path,
                &[("policy", "")],
                Some(json.into_bytes()),
                &[("content-type".into(), "application/json".into())],
            )
            .await?;
            check_status(&resp)?;
            println!(
                "Access permission for `{}` is set to `{}`.",
                target, policy_kind
            );
        }
        other => bail!(
            "unknown anonymous policy: {:?} (want none / download / upload / public)",
            other
        ),
    }
    Ok(())
}

async fn cmd_anonymous_get(target: &str) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("anonymous target must be remote"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("anonymous target needs alias/bucket"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    let path = format!("/{}", bucket);
    let resp = signed_request(
        &c,
        &cfg,
        reqwest::Method::GET,
        &path,
        &[("policy", "")],
        None,
        &[],
    )
    .await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        println!("Access permission for `{}`: none", target);
        return Ok(());
    }
    if !resp.status().is_success() {
        bail!("GetBucketPolicy failed: HTTP {}", resp.status());
    }
    let json_bytes = resp.bytes().await?;
    let kind = classify_bucket_policy(&json_bytes, &bucket);
    println!("Access permission for `{}`: {}", target, kind);
    Ok(())
}

async fn cmd_anonymous_list(target: &str) -> Result<()> {
    let r = RemoteRef::parse(target).ok_or_else(|| anyhow!("anonymous target must be remote"))?;
    let bucket = r
        .bucket
        .ok_or_else(|| anyhow!("anonymous target needs alias/bucket"))?;
    let cfg = alias_config(&r.alias)?;
    let c = client();
    let path = format!("/{}", bucket);
    let resp = signed_request(
        &c,
        &cfg,
        reqwest::Method::GET,
        &path,
        &[("policy", "")],
        None,
        &[],
    )
    .await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        println!("(no bucket policy)");
        return Ok(());
    }
    check_status(&resp)?;
    let text = resp.text().await?;
    println!("{}", text);
    Ok(())
}

/// mcli 互換の canned bucket policy を JSON で返す。
fn canned_bucket_policy(bucket: &str, kind: &str) -> String {
    let bucket_arn = format!("arn:aws:s3:::{}", bucket);
    let object_arn = format!("arn:aws:s3:::{}/*", bucket);
    let actions: Vec<&str> = match kind {
        "download" => vec!["s3:GetObject", "s3:ListBucket"],
        "upload" => vec![
            "s3:PutObject",
            "s3:DeleteObject",
            "s3:AbortMultipartUpload",
            "s3:ListMultipartUploadParts",
        ],
        "public" => vec![
            "s3:GetObject",
            "s3:PutObject",
            "s3:DeleteObject",
            "s3:ListBucket",
            "s3:AbortMultipartUpload",
            "s3:ListMultipartUploadParts",
        ],
        _ => vec![],
    };
    let mut acts_json = String::new();
    for (i, a) in actions.iter().enumerate() {
        if i > 0 {
            acts_json.push(',');
        }
        acts_json.push('"');
        acts_json.push_str(a);
        acts_json.push('"');
    }
    format!(
        r#"{{"Version":"2012-10-17","Statement":[{{"Effect":"Allow","Principal":"*","Action":[{}],"Resource":["{}","{}"]}}]}}"#,
        acts_json, bucket_arn, object_arn
    )
}

/// policy JSON を mcli 互換ラベル (download / upload / public / custom) に分類する。
fn classify_bucket_policy(json_bytes: &[u8], bucket: &str) -> String {
    let v: serde_json::Value = match serde_json::from_slice(json_bytes) {
        Ok(v) => v,
        Err(_) => return "custom".to_string(),
    };
    let stmts = v
        .get("Statement")
        .and_then(|s| s.as_array())
        .cloned()
        .unwrap_or_default();
    let mut has_get = false;
    let mut has_put = false;
    let mut has_list = false;
    for st in stmts {
        if st.get("Effect").and_then(|e| e.as_str()) != Some("Allow") {
            continue;
        }
        // Principal が anonymous 相当かは緩めに判定
        let anon = match st.get("Principal") {
            Some(serde_json::Value::String(s)) => s == "*",
            Some(serde_json::Value::Object(m)) => m
                .get("AWS")
                .and_then(|a| match a {
                    serde_json::Value::String(s) => Some(s == "*"),
                    serde_json::Value::Array(arr) => {
                        Some(arr.iter().any(|x| x.as_str() == Some("*")))
                    }
                    _ => None,
                })
                .unwrap_or(false),
            _ => false,
        };
        if !anon {
            continue;
        }
        let acts: Vec<String> = match st.get("Action") {
            Some(serde_json::Value::String(s)) => vec![s.clone()],
            Some(serde_json::Value::Array(arr)) => arr
                .iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect(),
            _ => Vec::new(),
        };
        if acts.iter().any(|a| a == "s3:GetObject" || a == "s3:*") {
            has_get = true;
        }
        if acts.iter().any(|a| a == "s3:PutObject" || a == "s3:*") {
            has_put = true;
        }
        if acts.iter().any(|a| a == "s3:ListBucket" || a == "s3:*") {
            has_list = true;
        }
    }
    let _ = bucket;
    match (has_get, has_put, has_list) {
        (true, true, _) => "public".to_string(),
        (true, false, _) => "download".to_string(),
        (false, true, _) => "upload".to_string(),
        _ => "custom".to_string(),
    }
}
