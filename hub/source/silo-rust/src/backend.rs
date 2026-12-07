//! xl-single (SNSD) レイアウトの FS backend。
//!
//! 現状は 1 オブジェクト 1 バージョン (null バージョン) を扱い、 データ本体は
//! `<bucket>/<key>/<DDir>/part.1..N` に、 メタデータは `<bucket>/<key>/xl.meta` に置く。
//! `format.json`、 `.minio.sys/buckets/<bucket>/` の骨格も維持する。
//!
//! 将来の multipart / versioning / inline data 書き込みは、 xl_meta モジュールの
//! `XlMeta` / `VersionHeader` / `V2Obj` を組み合わせて拡張する。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, TimeZone, Utc};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tracing::info;
use uuid::Uuid;

use crate::xl_meta::{
    self, Version, VersionHeader, VersionMeta, XlMeta, CHECKSUM_ALGO_HIGHWAY,
    ERASURE_ALGO_REED_SOLOMON, FLAG_USES_DATA_DIR, VERSION_TYPE_OBJECT,
};

/// 1 パートの最大 payload バイト数 (bitrot チェックサムを除いた実データ量)。
/// MinIO のマルチパートアップロード既定値 16 MiB に合わせる。 物理ファイル (part.N) には
/// これに 32 バイト/block の HighwayHash256 checksum が interleave されて書かれるので、
/// 物理サイズは payload_len + 32*ceil(payload_len/EC_BSIZE) になる。
const PART_MAX_PAYLOAD: usize = 16 * 1024 * 1024;
/// V2Obj.EcBSize (Erasure block size)。
const EC_BSIZE: i64 = 1_048_576;
/// bitrot checksum サイズ (HighwayHash256)
const BITROT_HASH_LEN: usize = 32;

// ─── ドメイン型 ──────────────────────────────

#[derive(thiserror::Error, Debug)]
pub enum StoreError {
    #[error("resource not found")]
    NotFound,
    #[error("resource already exists")]
    AlreadyExists,
    #[error("bucket not empty")]
    BucketNotEmpty,
    /// M12: 指定バージョンが Delete Marker で、 GET/HEAD 対象として不適切な場合。
    #[error("delete marker for version {version_id}")]
    DeleteMarker { version_id: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

pub struct BucketInfo {
    pub name: String,
    pub creation_date: DateTime<Utc>,
}

pub struct ObjectInfo {
    pub key: String,
    pub last_modified: DateTime<Utc>,
    pub size: u64,
    pub etag: String,
}

/// 進行中の multipart upload の要約 (ListMultipartUploads で返す)。
pub struct MultipartUploadInfo {
    pub upload_id: String,
    pub bucket: String,
    pub key: String,
    pub initiated: DateTime<Utc>,
    pub content_type: String,
}

/// 進行中の multipart upload に含まれる 1 part の情報 (ListParts で返す)。
pub struct PartInfo {
    pub part_number: u32,
    pub etag: String,
    pub size: u64,
    pub last_modified: DateTime<Utc>,
}

/// バケットバージョニングの 3 モード (`.versioning.json` が無ければ Disabled)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersioningStatus {
    /// バージョニング未設定 (default)。 従来の挙動 (単一の null バージョン)。
    Disabled,
    /// バージョニング有効。 put ごとに新 version_id を発番、 delete は Delete Marker 追加。
    Enabled,
    /// 一時停止。 過去バージョンは保持、 新 put は null バージョンで既存 null を上書き。
    Suspended,
}

impl VersioningStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Disabled => "Disabled",
            Self::Enabled => "Enabled",
            Self::Suspended => "Suspended",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "Enabled" => Some(Self::Enabled),
            "Suspended" => Some(Self::Suspended),
            "Disabled" => Some(Self::Disabled),
            _ => None,
        }
    }

    /// put/delete で新しい version_id を発番するべきかどうか (Enabled のみ)。
    pub fn issues_version_id(&self) -> bool {
        matches!(self, Self::Enabled)
    }

    /// 過去バージョンを保持するかどうか (Enabled と Suspended)。
    pub fn keeps_history(&self) -> bool {
        matches!(self, Self::Enabled | Self::Suspended)
    }
}

/// put_object の戻り値 (M12 でバージョン ID を返せるように etag と対で返す)。
#[derive(Debug, Clone)]
pub struct PutObjectResult {
    pub etag: String,
    /// バージョニング Enabled 時のみ UUID 文字列、 それ以外 (Disabled / Suspended) は空文字。
    pub version_id: String,
}

/// delete_object の戻り値 (M12)。
#[derive(Debug, Clone, Default)]
pub struct DeleteObjectResult {
    /// 削除対象バージョンの ID。 新規 Delete Marker 場合はその ID、 hard delete 場合は指定された version_id。
    /// null バージョンは空文字。
    pub version_id: String,
    /// この操作が Delete Marker を作成した、 又は削除対象が Delete Marker だったか。
    pub delete_marker: bool,
}

pub struct ObjectPage {
    pub objects: Vec<ObjectInfo>,
    pub common_prefixes: Vec<String>,
    pub is_truncated: bool,
    /// truncated == true のときの次回 resume 用トークン。
    /// silo-rust は内部では 「次に続ける start_after key」 をそのまま使う (base64 encode なし)。
    pub next_continuation_token: Option<String>,
}

/// M12: ListObjectVersions の 1 バージョンエントリ (Object 又は Delete Marker)。
pub struct ObjectVersionEntry {
    pub key: String,
    /// UUID 文字列、 null バージョンは空文字。
    pub version_id: String,
    /// 同 key の中で最新バージョンかどうか。
    pub is_latest: bool,
    pub last_modified: DateTime<Utc>,
    pub size: u64,
    pub etag: String,
    /// true なら Delete Marker (XML で <DeleteMarker> 要素にマッピング)。
    pub is_delete_marker: bool,
}

pub struct ObjectVersionsPage {
    pub versions: Vec<ObjectVersionEntry>,
    pub common_prefixes: Vec<String>,
    pub is_truncated: bool,
}

pub struct StoredObject {
    pub body: Vec<u8>,
    pub content_type: String,
    pub size: u64,
    pub etag: String,
    pub last_modified: DateTime<Utc>,
    /// M12: 選択されたバージョンの ID (UUID 文字列、 null バージョンは空文字)。
    pub version_id: String,
}

/// Streaming GET 用の metadata (body は同時に返される BoxStream で提供)。
pub struct ObjectStreamHead {
    pub content_type: String,
    pub size: u64,
    pub etag: String,
    pub last_modified: DateTime<Utc>,
    /// M12: 選択されたバージョンの ID (UUID 文字列、 null バージョンは空文字)。
    pub version_id: String,
}

// ─── format.json ─────────────────────────

#[derive(Serialize, Deserialize)]
struct FormatJson {
    version: String,
    format: String,
    id: String,
    xl: FormatJsonXl,
}

#[derive(Serialize, Deserialize)]
struct FormatJsonXl {
    version: String,
    this: String,
    sets: Vec<Vec<String>>,
    #[serde(rename = "distributionAlgo")]
    distribution_algo: String,
}

// ─── XlFsBackend ─────────────────────────

pub struct XlFsBackend {
    pub root: PathBuf,
    #[allow(dead_code)]
    pub format_id: Uuid,
    #[allow(dead_code)]
    pub drive_id: Uuid,
}

impl XlFsBackend {
    pub async fn open(dir: &str) -> Result<Self> {
        let root = PathBuf::from(dir);
        tokio::fs::create_dir_all(&root)
            .await
            .with_context(|| format!("create data dir {}", root.display()))?;

        let sys_dir = root.join(".minio.sys");
        for sub in ["buckets", "config", "multipart", "tmp", "pool.bin"] {
            tokio::fs::create_dir_all(sys_dir.join(sub)).await?;
        }

        let format_path = sys_dir.join("format.json");
        let (format_id, drive_id) = match tokio::fs::read(&format_path).await {
            Ok(bytes) => {
                let fj: FormatJson = serde_json::from_slice(&bytes)
                    .with_context(|| format!("parse {}", format_path.display()))?;
                let format_id = Uuid::parse_str(&fj.id).unwrap_or_else(|_| Uuid::new_v4());
                let drive_id = Uuid::parse_str(&fj.xl.this).unwrap_or_else(|_| Uuid::new_v4());
                info!(
                    "loaded existing format.json drive={} format_id={}",
                    drive_id, format_id
                );
                (format_id, drive_id)
            }
            Err(_) => {
                let format_id = Uuid::new_v4();
                let drive_id = Uuid::new_v4();
                let fj = FormatJson {
                    version: "1".into(),
                    format: "xl-single".into(),
                    id: format_id.to_string(),
                    xl: FormatJsonXl {
                        version: "3".into(),
                        this: drive_id.to_string(),
                        sets: vec![vec![drive_id.to_string()]],
                        distribution_algo: "SIPMOD+PARITY".into(),
                    },
                };
                let json = serde_json::to_vec(&fj)?;
                tokio::fs::write(&format_path, &json).await?;
                info!(
                    "created new format.json drive={} format_id={}",
                    drive_id, format_id
                );
                (format_id, drive_id)
            }
        };

        Ok(Self {
            root,
            format_id,
            drive_id,
        })
    }

    fn bucket_path(&self, bucket: &str) -> PathBuf {
        self.root.join(bucket)
    }

    fn object_dir(&self, bucket: &str, key: &str) -> PathBuf {
        let mut p = self.bucket_path(bucket);
        for seg in key.split('/') {
            if seg == ".." || seg.is_empty() {
                continue;
            }
            p = p.join(seg);
        }
        p
    }

    // ─── buckets ─────────────────────────

    pub async fn list_buckets(&self) -> Result<Vec<BucketInfo>> {
        let mut out = Vec::new();
        let mut rd = match tokio::fs::read_dir(&self.root).await {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.into()),
        };
        while let Some(ent) = rd.next_entry().await? {
            let ft = ent.file_type().await?;
            if !ft.is_dir() {
                continue;
            }
            let name = match ent.file_name().to_str() {
                Some(n) => n.to_string(),
                None => continue,
            };
            if name.starts_with('.') {
                continue;
            }
            let meta = ent.metadata().await?;
            let creation_date: DateTime<Utc> = meta
                .created()
                .map(DateTime::<Utc>::from)
                .unwrap_or_else(|_| Utc::now());
            out.push(BucketInfo {
                name,
                creation_date,
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub async fn bucket_exists(&self, bucket: &str) -> Result<bool> {
        match tokio::fs::metadata(self.bucket_path(bucket)).await {
            Ok(m) => Ok(m.is_dir()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    pub async fn create_bucket(&self, bucket: &str) -> std::result::Result<(), StoreError> {
        let p = self.bucket_path(bucket);
        match tokio::fs::create_dir(&p).await {
            Ok(_) => {
                let meta_dir = self.root.join(".minio.sys/buckets").join(bucket);
                tokio::fs::create_dir_all(&meta_dir)
                    .await
                    .map_err(StoreError::Io)?;
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(StoreError::AlreadyExists)
            }
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    pub async fn delete_bucket(&self, bucket: &str) -> std::result::Result<(), StoreError> {
        let p = self.bucket_path(bucket);
        match tokio::fs::read_dir(&p).await {
            Ok(mut rd) => {
                if rd.next_entry().await.map_err(StoreError::Io)?.is_some() {
                    return Err(StoreError::BucketNotEmpty);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(StoreError::NotFound),
            Err(e) => return Err(StoreError::Io(e)),
        }
        tokio::fs::remove_dir(&p).await.map_err(StoreError::Io)?;
        let meta_dir = self.root.join(".minio.sys/buckets").join(bucket);
        let _ = tokio::fs::remove_dir_all(&meta_dir).await;
        Ok(())
    }

    // ─── objects ─────────────────────────

    pub async fn put_object(
        &self,
        bucket: &str,
        key: &str,
        bytes: &[u8],
        content_type: &str,
    ) -> std::result::Result<PutObjectResult, StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }

        // M12: バケットバージョニング状態を取得。
        let versioning = self
            .get_bucket_versioning(bucket)
            .await
            .unwrap_or(VersioningStatus::Disabled);

        // 新 version_id は Enabled のみ UUID 発番、 Disabled/Suspended では null ([0u8; 16])。
        let (new_version_id_bytes, new_version_id_str): ([u8; 16], String) =
            if versioning.issues_version_id() {
                let u = Uuid::new_v4();
                (*u.as_bytes(), u.to_string())
            } else {
                ([0u8; 16], String::new())
            };

        let mut hasher = Md5::new();
        hasher.update(bytes);
        let etag = hex::encode(hasher.finalize());

        let obj_dir = self.object_dir(bucket, key);

        // 既存 xl.meta の扱い:
        //  - Disabled: obj_dir 丈ごと消して単一バージョン (M11 までの挙動)。
        //  - Enabled/Suspended: 既存 xl.meta を読んで versions を選択的に保持。
        let existing_meta: Option<XlMeta> = if versioning.keeps_history() {
            match tokio::fs::read(obj_dir.join("xl.meta")).await {
                Ok(b) => XlMeta::parse(&b).ok(),
                Err(_) => None,
            }
        } else {
            let _ = tokio::fs::remove_dir_all(&obj_dir).await;
            None
        };

        tokio::fs::create_dir_all(&obj_dir)
            .await
            .map_err(StoreError::Io)?;

        // 新バージョン用の ddir を作る (version 別に独立、 xl.meta 内の V2Obj.ddir で参照される)。
        let ddir = Uuid::new_v4();
        let ddir_dir = obj_dir.join(ddir.to_string());
        tokio::fs::create_dir_all(&ddir_dir)
            .await
            .map_err(StoreError::Io)?;

        let mut part_nums: Vec<i64> = Vec::new();
        let mut part_sizes: Vec<i64> = Vec::new();
        let bsize = EC_BSIZE as usize;
        let mut off = 0usize;
        let mut n: i64 = 1;
        loop {
            let end = (off + PART_MAX_PAYLOAD).min(bytes.len());
            let part_payload = &bytes[off..end];
            let part_path = ddir_dir.join(format!("part.{}", n));
            let mut f = tokio::fs::File::create(&part_path)
                .await
                .map_err(StoreError::Io)?;
            // part.N は `[32B HighwayHash256][最大 bsize=1 MiB payload]` の繰り返し
            // 形式で書く (M3 の read path と対称化)。 read 側は現状 checksum を skip する
            // だけだが、 write 側は正しい形式で残しておかないと後で読み戻せない。
            let mut inner_off = 0usize;
            while inner_off < part_payload.len() {
                let block_end = (inner_off + bsize).min(part_payload.len());
                let block = &part_payload[inner_off..block_end];
                let checksum = xl_meta::highway_hash_256(block);
                f.write_all(&checksum).await.map_err(StoreError::Io)?;
                f.write_all(block).await.map_err(StoreError::Io)?;
                inner_off = block_end;
            }
            // 空 part (0 バイト payload) の場合はファイルを空のままにする。
            f.sync_all().await.map_err(StoreError::Io)?;
            part_nums.push(n);
            part_sizes.push(part_payload.len() as i64);
            n += 1;
            off = end;
            if off >= bytes.len() {
                break;
            }
        }
        let _ = BITROT_HASH_LEN; // 定数を最低限一度参照させる (将来の refactor 用)

        let mtime_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
        let mut meta_user = BTreeMap::new();
        meta_user.insert("content-type".to_string(), content_type.to_string());
        meta_user.insert("etag".to_string(), etag.clone());

        let v2 = xl_meta::V2Obj {
            id: new_version_id_bytes,
            ddir: *ddir.as_bytes(),
            ec_algo: ERASURE_ALGO_REED_SOLOMON,
            ec_m: 1,
            ec_n: 0,
            ec_bsize: EC_BSIZE,
            ec_index: 1,
            ec_dist: vec![1],
            csum_algo: CHECKSUM_ALGO_HIGHWAY,
            part_nums,
            part_etags: None,
            part_sizes: part_sizes.clone(),
            part_asizes: Some(part_sizes),
            part_idx: None,
            size: bytes.len() as i64,
            mtime: mtime_ns,
            meta_sys: None,
            meta_user: Some(meta_user),
        };
        let header = VersionHeader {
            version_id: new_version_id_bytes,
            mod_time: mtime_ns,
            signature: [0u8; 4],
            ty: VERSION_TYPE_OBJECT,
            flags: FLAG_USES_DATA_DIR,
            ec_n: 0,
            ec_m: 1,
        };
        let meta = VersionMeta {
            ty: VERSION_TYPE_OBJECT,
            v2: Some(v2),
            del: None,
            written_by_version: 0,
        };
        let new_version = Version { header, meta };

        // Versions の組み立て:
        //  - Disabled: [new] のみ (existing_meta = None なのでループはスキップ)
        //  - Enabled: [new, ...existing_all]
        //  - Suspended: [new, ...existing_except_null] (削除された旧 null Object の ddir を掃除)
        let mut versions_to_write: Vec<Version> = Vec::with_capacity(4);
        versions_to_write.push(new_version);
        let mut ddirs_to_remove: Vec<[u8; 16]> = Vec::new();

        if let Some(existing) = existing_meta {
            for v in existing.versions {
                let is_null = v.header.version_id == [0u8; 16];
                let should_keep = match versioning {
                    VersioningStatus::Disabled => false,
                    VersioningStatus::Enabled => true,
                    VersioningStatus::Suspended => !is_null,
                };
                if should_keep {
                    versions_to_write.push(v);
                } else if let Some(ref o) = v.meta.v2 {
                    ddirs_to_remove.push(o.ddir);
                }
            }
        }

        for old_ddir_bytes in ddirs_to_remove {
            let old_ddir_uuid = Uuid::from_bytes(old_ddir_bytes);
            let old_ddir_dir = obj_dir.join(old_ddir_uuid.to_string());
            let _ = tokio::fs::remove_dir_all(&old_ddir_dir).await;
        }

        let xl = XlMeta {
            versions: versions_to_write,
            inline_data: BTreeMap::new(),
        };
        let xl_bytes = xl.serialize().map_err(StoreError::Other)?;
        let xl_meta_path = obj_dir.join("xl.meta");
        tokio::fs::write(&xl_meta_path, &xl_bytes)
            .await
            .map_err(StoreError::Io)?;

        Ok(PutObjectResult {
            etag,
            version_id: new_version_id_str,
        })
    }

    pub async fn get_object(
        &self,
        bucket: &str,
        key: &str,
    ) -> std::result::Result<StoredObject, StoreError> {
        self.get_object_range(bucket, key, None, None).await
    }

    /// Range 指定 (bytes=start-end 相当) の GET。 range=None なら全体。
    /// 現状は body 全体を組み立ててから slice する暫定実装。
    /// streaming (メモリ回避) は将来別途対応。
    pub async fn get_object_range(
        &self,
        bucket: &str,
        key: &str,
        range: Option<(u64, u64)>,
        version_id: Option<&str>,
    ) -> std::result::Result<StoredObject, StoreError> {
        let obj_dir = self.object_dir(bucket, key);
        let xl_meta_path = obj_dir.join("xl.meta");
        let xl_bytes = match tokio::fs::read(&xl_meta_path).await {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(StoreError::NotFound),
            Err(e) => return Err(StoreError::Io(e)),
        };
        let xl = XlMeta::parse(&xl_bytes).map_err(StoreError::Other)?;

        // M12: version_id 指定なら該当バージョン、 未指定なら最初 (最新) を選ぶ。
        let ver = if let Some(vid) = version_id {
            let vid_bytes: [u8; 16] = if vid.is_empty() || vid == "null" {
                [0u8; 16]
            } else {
                match Uuid::parse_str(vid) {
                    Ok(u) => *u.as_bytes(),
                    Err(_) => return Err(StoreError::NotFound),
                }
            };
            xl.versions
                .into_iter()
                .find(|v| v.header.version_id == vid_bytes)
                .ok_or(StoreError::NotFound)?
        } else {
            xl.versions
                .into_iter()
                .next()
                .ok_or(StoreError::NotFound)?
        };

        // M12: Delete Marker なら専用エラー。 main.rs 側で 404 + x-amz-delete-marker: true 返却。
        if ver.header.ty == xl_meta::VERSION_TYPE_DELETE {
            let vid_str = if ver.header.version_id == [0u8; 16] {
                String::new()
            } else {
                Uuid::from_bytes(ver.header.version_id).to_string()
            };
            return Err(StoreError::DeleteMarker { version_id: vid_str });
        }

        let selected_version_id = if ver.header.version_id == [0u8; 16] {
            String::new()
        } else {
            Uuid::from_bytes(ver.header.version_id).to_string()
        };

        let v2 = ver.meta.v2.ok_or_else(|| {
            StoreError::Other(anyhow::anyhow!("no V2Obj in xl.meta (unsupported type)"))
        })?;

        // Inline data 対応: MetaSys に inline-data フラグがあるか、 Flags で InlineData bit が立っていれば
        // xl.inline_data から取り出す。 それ以外は part.N を連結する。
        let body = if is_inline_data(&v2, ver.header.flags) && !xl.inline_data.is_empty() {
            // 現状 null version の 1 個をそのまま返す。 先頭 32 バイトの HighwayHash256 は skip。
            let raw = xl
                .inline_data
                .values()
                .next()
                .cloned()
                .unwrap_or_default();
            if raw.len() >= 32 {
                raw[32..].to_vec()
            } else {
                raw
            }
        } else {
            let ddir = Uuid::from_bytes(v2.ddir);
            let ddir_dir = obj_dir.join(ddir.to_string());
            let mut body = Vec::with_capacity(v2.size.max(0) as usize);
            // part.N は `[32B HighwayHash256][最大 bsize バイトの payload]` を繰り返した bitrot 保護形式で
            // 保存されている (V2Obj.ec_bsize=1 MiB がデフォルト)。 最後のブロックだけ payload が短く、
            // ファイルの物理サイズは payload_total + N_blocks × 32 になる。 実データ検証で確認済。
            // checksum の中身を検証するのは M6 以降とし、 現状は skip して payload だけ抽出する。
            const HASH_LEN: usize = 32;
            let bsize = v2.ec_bsize.max(1) as usize;
            for (idx, n) in v2.part_nums.iter().enumerate() {
                let part_path = ddir_dir.join(format!("part.{}", n));
                let part_bytes = match tokio::fs::read(&part_path).await {
                    Ok(b) => b,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        return Err(StoreError::NotFound)
                    }
                    Err(e) => return Err(StoreError::Io(e)),
                };
                let payload_total = v2
                    .part_sizes
                    .get(idx)
                    .copied()
                    .unwrap_or(0)
                    .max(0) as usize;
                let mut remaining = payload_total;
                let mut off = 0usize;
                while remaining > 0 {
                    if off + HASH_LEN > part_bytes.len() {
                        return Err(StoreError::Other(anyhow::anyhow!(
                            "part.{} truncated: expected {} more payload, hit EOF at offset {}",
                            n,
                            remaining,
                            off
                        )));
                    }
                    let expected_hash = &part_bytes[off..off + HASH_LEN];
                    off += HASH_LEN;
                    let take = bsize.min(remaining).min(part_bytes.len() - off);
                    let block = &part_bytes[off..off + take];
                    // bitrot verify: block の HighwayHash256 を再計算して checksum と比較。
                    // MinIO の magic key で計算する。 mismatch なら NG (ディスク破損 or 別実装で書かれた)。
                    let computed = xl_meta::highway_hash_256(block);
                    if expected_hash != computed {
                        return Err(StoreError::Other(anyhow::anyhow!(
                            "bitrot check failed: part.{} block at offset {} (size={}): expected checksum {}, computed {}",
                            n,
                            off - HASH_LEN,
                            take,
                            hex::encode(expected_hash),
                            hex::encode(&computed)
                        )));
                    }
                    body.extend_from_slice(block);
                    off += take;
                    remaining -= take;
                }
            }
            body
        };

        // Range 切り出し (start..=end、 end は inclusive)。
        let full_len = body.len() as u64;
        let body = if let Some((start, end)) = range {
            if start >= full_len {
                return Err(StoreError::Other(anyhow::anyhow!(
                    "Range start {} beyond object size {}",
                    start,
                    full_len
                )));
            }
            let end = end.min(full_len.saturating_sub(1));
            body[start as usize..=end as usize].to_vec()
        } else {
            body
        };

        let meta_user = v2.meta_user.unwrap_or_default();
        let etag = meta_user.get("etag").cloned().unwrap_or_default();
        let content_type = meta_user
            .get("content-type")
            .cloned()
            .unwrap_or_else(|| "application/octet-stream".into());
        let last_modified = chrono::Utc.timestamp_nanos(v2.mtime);
        let size = v2.size.max(0) as u64;
        Ok(StoredObject {
            body,
            content_type,
            size,
            etag,
            last_modified,
            version_id: selected_version_id,
        })
    }

    pub async fn delete_object(
        &self,
        bucket: &str,
        key: &str,
        version_id: Option<&str>,
    ) -> std::result::Result<DeleteObjectResult, StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }

        let versioning = self
            .get_bucket_versioning(bucket)
            .await
            .unwrap_or(VersioningStatus::Disabled);

        let obj_dir = self.object_dir(bucket, key);
        let xl_meta_path = obj_dir.join("xl.meta");

        // ケース 1: バージョニング Disabled → 現状挙動 (obj_dir 全削除)
        if matches!(versioning, VersioningStatus::Disabled) {
            match tokio::fs::metadata(&xl_meta_path).await {
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(StoreError::NotFound);
                }
                Err(e) => return Err(StoreError::Io(e)),
            }
            tokio::fs::remove_dir_all(&obj_dir)
                .await
                .map_err(StoreError::Io)?;
            return Ok(DeleteObjectResult {
                version_id: String::new(),
                delete_marker: false,
            });
        }

        // ケース 2/3: Enabled or Suspended → xl.meta を読んで意味論的に操作
        let existing_meta: XlMeta = match tokio::fs::read(&xl_meta_path).await {
            Ok(b) => XlMeta::parse(&b).map_err(StoreError::Other)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Enabled + version_id 未指定なら Delete Marker を新規登録 (S3 標準)。
                if version_id.is_none() {
                    XlMeta {
                        versions: Vec::new(),
                        inline_data: BTreeMap::new(),
                    }
                } else {
                    return Err(StoreError::NotFound);
                }
            }
            Err(e) => return Err(StoreError::Io(e)),
        };

        // ケース 2a: version_id 指定あり → 該当バージョンを hard delete
        if let Some(vid) = version_id {
            let vid_bytes: [u8; 16] = if vid.is_empty() || vid == "null" {
                [0u8; 16]
            } else {
                match Uuid::parse_str(vid) {
                    Ok(u) => *u.as_bytes(),
                    Err(_) => return Err(StoreError::NotFound),
                }
            };
            let mut new_versions: Vec<Version> = Vec::with_capacity(existing_meta.versions.len());
            let mut removed_was_delete_marker = false;
            let mut removed = false;
            let mut ddir_to_remove: Option<[u8; 16]> = None;
            for v in existing_meta.versions {
                if !removed && v.header.version_id == vid_bytes {
                    removed = true;
                    removed_was_delete_marker = v.header.ty == xl_meta::VERSION_TYPE_DELETE;
                    if let Some(ref o) = v.meta.v2 {
                        ddir_to_remove = Some(o.ddir);
                    }
                } else {
                    new_versions.push(v);
                }
            }
            if !removed {
                return Err(StoreError::NotFound);
            }
            if let Some(bytes) = ddir_to_remove {
                let old_ddir_uuid = Uuid::from_bytes(bytes);
                let old_ddir_dir = obj_dir.join(old_ddir_uuid.to_string());
                let _ = tokio::fs::remove_dir_all(&old_ddir_dir).await;
            }
            if new_versions.is_empty() {
                // 全バージョンが無くなったら obj_dir 全削除
                let _ = tokio::fs::remove_dir_all(&obj_dir).await;
            } else {
                let xl = XlMeta {
                    versions: new_versions,
                    inline_data: BTreeMap::new(),
                };
                let xl_bytes = xl.serialize().map_err(StoreError::Other)?;
                tokio::fs::write(&xl_meta_path, &xl_bytes)
                    .await
                    .map_err(StoreError::Io)?;
            }
            return Ok(DeleteObjectResult {
                version_id: vid.to_string(),
                delete_marker: removed_was_delete_marker,
            });
        }

        // ケース 2b/3b: version_id 未指定 → Delete Marker を追加
        // Enabled: 新 UUID の Delete Marker
        // Suspended: null Delete Marker (既存の null Object と null Delete Marker を除去)
        let (dm_id_bytes, dm_id_str): ([u8; 16], String) = if versioning.issues_version_id() {
            let u = Uuid::new_v4();
            (*u.as_bytes(), u.to_string())
        } else {
            ([0u8; 16], String::new())
        };
        let mtime_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
        let dm_header = VersionHeader {
            version_id: dm_id_bytes,
            mod_time: mtime_ns,
            signature: [0u8; 4],
            ty: xl_meta::VERSION_TYPE_DELETE,
            flags: 0,
            ec_n: 0,
            ec_m: 0,
        };
        let dm_meta = VersionMeta {
            ty: xl_meta::VERSION_TYPE_DELETE,
            v2: None,
            del: Some(xl_meta::DeleteMarker {
                id: dm_id_bytes,
                mtime: mtime_ns,
                meta_sys: None,
            }),
            written_by_version: 0,
        };
        let new_dm_version = Version {
            header: dm_header,
            meta: dm_meta,
        };

        // Suspended の場合、 既存の null (Object or Delete Marker) を除去して ddir も掃除
        let mut versions_to_write: Vec<Version> =
            Vec::with_capacity(existing_meta.versions.len() + 1);
        versions_to_write.push(new_dm_version);
        let mut ddirs_to_remove: Vec<[u8; 16]> = Vec::new();

        let is_suspended = matches!(versioning, VersioningStatus::Suspended);
        for v in existing_meta.versions {
            let is_null = v.header.version_id == [0u8; 16];
            let keep = if is_suspended { !is_null } else { true };
            if keep {
                versions_to_write.push(v);
            } else if let Some(ref o) = v.meta.v2 {
                ddirs_to_remove.push(o.ddir);
            }
        }
        for old_ddir_bytes in ddirs_to_remove {
            let old_ddir_uuid = Uuid::from_bytes(old_ddir_bytes);
            let old_ddir_dir = obj_dir.join(old_ddir_uuid.to_string());
            let _ = tokio::fs::remove_dir_all(&old_ddir_dir).await;
        }

        // obj_dir が存在しないケース (上記のケース 2 の分岐) を考慮して create_dir_all
        tokio::fs::create_dir_all(&obj_dir)
            .await
            .map_err(StoreError::Io)?;
        let xl = XlMeta {
            versions: versions_to_write,
            inline_data: BTreeMap::new(),
        };
        let xl_bytes = xl.serialize().map_err(StoreError::Other)?;
        tokio::fs::write(&xl_meta_path, &xl_bytes)
            .await
            .map_err(StoreError::Io)?;

        Ok(DeleteObjectResult {
            version_id: dm_id_str,
            delete_marker: true,
        })
    }

    /// Range 指定なしの GET を streaming で提供する。 body 全体をメモリに載せず、
    /// 各 part.N から 1 MiB block を順に読み、bitrot verify を通してから chunk を yield する。
    /// Range 対応や inline data は既存の `get_object_range` を使う (小サイズ想定)。
    /// 200 MB+ の大 file GET で OOM を回避するための M8 段階 2 実装。
    pub async fn get_object_stream(
        &self,
        bucket: &str,
        key: &str,
        version_id: Option<&str>,
    ) -> std::result::Result<
        (
            ObjectStreamHead,
            futures::stream::BoxStream<'static, std::result::Result<bytes::Bytes, std::io::Error>>,
        ),
        StoreError,
    > {
        let obj_dir = self.object_dir(bucket, key);
        let xl_meta_path = obj_dir.join("xl.meta");
        let xl_bytes = match tokio::fs::read(&xl_meta_path).await {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(StoreError::NotFound),
            Err(e) => return Err(StoreError::Io(e)),
        };
        let xl = XlMeta::parse(&xl_bytes).map_err(StoreError::Other)?;

        // M12: version_id 指定なら該当バージョン、 未指定なら最初 (最新) を選ぶ。
        let ver = if let Some(vid) = version_id {
            let vid_bytes: [u8; 16] = if vid.is_empty() || vid == "null" {
                [0u8; 16]
            } else {
                match Uuid::parse_str(vid) {
                    Ok(u) => *u.as_bytes(),
                    Err(_) => return Err(StoreError::NotFound),
                }
            };
            xl.versions
                .into_iter()
                .find(|v| v.header.version_id == vid_bytes)
                .ok_or(StoreError::NotFound)?
        } else {
            xl.versions
                .into_iter()
                .next()
                .ok_or(StoreError::NotFound)?
        };

        // M12: Delete Marker なら専用エラー。 main.rs 側で 404 + x-amz-delete-marker: true 返却。
        if ver.header.ty == xl_meta::VERSION_TYPE_DELETE {
            let vid_str = if ver.header.version_id == [0u8; 16] {
                String::new()
            } else {
                Uuid::from_bytes(ver.header.version_id).to_string()
            };
            return Err(StoreError::DeleteMarker { version_id: vid_str });
        }

        let selected_version_id = if ver.header.version_id == [0u8; 16] {
            String::new()
        } else {
            Uuid::from_bytes(ver.header.version_id).to_string()
        };

        let v2 = ver.meta.v2.ok_or_else(|| {
            StoreError::Other(anyhow::anyhow!("no V2Obj in xl.meta (unsupported type)"))
        })?;

        let meta_user = v2.meta_user.clone().unwrap_or_default();
        let etag = meta_user.get("etag").cloned().unwrap_or_default();
        let content_type = meta_user
            .get("content-type")
            .cloned()
            .unwrap_or_else(|| "application/octet-stream".into());
        let last_modified = chrono::Utc.timestamp_nanos(v2.mtime);
        let size = v2.size.max(0) as u64;
        let head = ObjectStreamHead {
            content_type,
            size,
            etag,
            last_modified,
            version_id: selected_version_id,
        };

        // inline data は単発 chunk で返す (小サイズ想定なのでメモリ問題なし)
        if is_inline_data(&v2, ver.header.flags) && !xl.inline_data.is_empty() {
            let raw = xl
                .inline_data
                .values()
                .next()
                .cloned()
                .unwrap_or_default();
            let payload = if raw.len() >= 32 {
                bytes::Bytes::copy_from_slice(&raw[32..])
            } else {
                bytes::Bytes::from(raw)
            };
            let stream = futures::stream::once(async move { Ok(payload) });
            return Ok((head, Box::pin(stream)));
        }

        // part.N を streaming 読み出し。 parts_info には (path, payload_size) を集める。
        let ddir = Uuid::from_bytes(v2.ddir);
        let ddir_dir = obj_dir.join(ddir.to_string());
        let bsize = v2.ec_bsize.max(1) as usize;
        let mut parts_info: Vec<(PathBuf, usize)> = Vec::with_capacity(v2.part_nums.len());
        for (idx, n) in v2.part_nums.iter().enumerate() {
            let part_path = ddir_dir.join(format!("part.{}", n));
            let payload_total = v2
                .part_sizes
                .get(idx)
                .copied()
                .unwrap_or(0)
                .max(0) as usize;
            parts_info.push((part_path, payload_total));
        }

        let stream = async_stream::try_stream! {
            use tokio::io::AsyncReadExt;
            for (part_path, payload_total) in parts_info {
                let mut f = tokio::fs::File::open(&part_path).await?;
                let mut remaining = payload_total;
                while remaining > 0 {
                    let mut hash_buf = [0u8; 32];
                    f.read_exact(&mut hash_buf).await?;
                    let take = bsize.min(remaining);
                    let mut block = vec![0u8; take];
                    f.read_exact(&mut block).await?;
                    let computed = xl_meta::highway_hash_256(&block);
                    if computed != hash_buf {
                        Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!(
                                "bitrot check failed: expected {}, computed {}",
                                hex::encode(&hash_buf),
                                hex::encode(&computed)
                            ),
                        ))?;
                    }
                    remaining -= take;
                    yield bytes::Bytes::from(block);
                }
            }
        };
        Ok((head, Box::pin(stream)))
    }

    pub async fn list_objects(
        &self,
        bucket: &str,
        prefix: &str,
        delimiter: &str,
        max_keys: usize,
        continuation_token: Option<&str>,
        include_delete_markers: bool,
    ) -> std::result::Result<ObjectPage, StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }
        let bucket_path = self.bucket_path(bucket);
        let mut objects: Vec<ObjectInfo> = Vec::new();
        walk_xl(&bucket_path, &bucket_path, prefix, &mut objects, include_delete_markers).await?;
        objects.sort_by(|a, b| a.key.cmp(&b.key));

        // delimiter で畳んだ後の entry (object か common prefix) を key の辞書順で
        // 1 本に並べ、 その並びに対して pagination する。
        //
        // S3 の ContinuationToken は Contents と CommonPrefixes を合わせた並びの
        // 位置を指す。 以前は token を object の key にだけ当てており、 畳んだ
        // common prefix は毎回ゼロから作り直していたため、 page の境界が
        // common prefix に当たると 「同じ prefix を返し、 同じ token を返す」 を
        // 繰り返して client が無限ループに陥った。 max-keys=1 で bucket 直下に
        // 2 つ以上の prefix がある場合に必ず起きる (2026-10-19、 milvus-backup
        // v0.5.12 の list / delete / 同名 create が返らなくなった原因)。
        enum Entry {
            Obj(ObjectInfo),
            Prefix(String),
        }
        fn entry_key(e: &Entry) -> &str {
            match e {
                Entry::Obj(o) => o.key.as_str(),
                Entry::Prefix(p) => p.as_str(),
            }
        }

        let mut entries: Vec<Entry> = Vec::new();
        if delimiter.is_empty() {
            entries.extend(objects.into_iter().map(Entry::Obj));
        } else {
            let mut seen: Vec<String> = Vec::new();
            for obj in objects.into_iter() {
                let cutoff = prefix.len().min(obj.key.len());
                let after = &obj.key[cutoff..];
                if let Some(idx) = after.find(delimiter) {
                    let cp = format!("{}{}{}", prefix, &after[..idx], delimiter);
                    if !seen.contains(&cp) {
                        seen.push(cp.clone());
                        entries.push(Entry::Prefix(cp));
                    }
                } else {
                    entries.push(Entry::Obj(obj));
                }
            }
        }
        entries.sort_by(|a, b| entry_key(a).cmp(entry_key(b)));

        // continuation_token 以降を残す (token と同じ key は除外 = 次の entry から)
        if let Some(token) = continuation_token {
            entries.retain(|e| entry_key(e) > token);
        }

        let (is_truncated, next_continuation_token) = if max_keys == 0 {
            entries.clear();
            (false, None)
        } else if entries.len() > max_keys {
            let token = entry_key(&entries[max_keys - 1]).to_string();
            (true, Some(token))
        } else {
            (false, None)
        };
        entries.truncate(max_keys);

        let mut objects: Vec<ObjectInfo> = Vec::new();
        let mut common_prefixes: Vec<String> = Vec::new();
        for e in entries {
            match e {
                Entry::Obj(o) => objects.push(o),
                Entry::Prefix(p) => common_prefixes.push(p),
            }
        }
        Ok(ObjectPage {
            objects,
            common_prefixes,
            is_truncated,
            next_continuation_token,
        })
    }

    /// M12: ListObjectVersions 。 各 key の xl.meta を読んで全 versions を展開。
    /// max_keys は key 単位ではなく version 単位のカウント (S3 標準と同じ)、
    /// truncate された場合は is_truncated=true を返す (現状 pagination 未対応)。
    pub async fn list_object_versions(
        &self,
        bucket: &str,
        prefix: &str,
        delimiter: &str,
        max_keys: usize,
    ) -> std::result::Result<ObjectVersionsPage, StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }
        // list_objects で key 一覧を取り、 各 key の xl.meta を読んで展開。
        // max_keys を key 単位ではなく version 単位に適用するため、 list_objects には
        // 十分大きな値を渡して後で truncate する。
        // list_object_versions は DeleteMarker only の key も見える必要があるので
        // include_delete_markers=true で walk_xl を呼ぶ。
        let page = self
            .list_objects(bucket, prefix, delimiter, max_keys * 4 + 1000, None, true)
            .await?;

        let mut versions: Vec<ObjectVersionEntry> = Vec::new();
        'objs: for obj in page.objects.iter() {
            let obj_dir = self.object_dir(bucket, &obj.key);
            let xl_meta_path = obj_dir.join("xl.meta");
            let bytes = match tokio::fs::read(&xl_meta_path).await {
                Ok(b) => b,
                Err(_) => continue,
            };
            let xl = match XlMeta::parse(&bytes) {
                Ok(x) => x,
                Err(_) => continue,
            };
            let mut is_first = true;
            for v in xl.versions {
                let vid_bytes = v.header.version_id;
                let version_id_str: String = if vid_bytes == [0u8; 16] {
                    String::new()
                } else {
                    Uuid::from_bytes(vid_bytes).to_string()
                };
                let is_delete_marker = v.header.ty == xl_meta::VERSION_TYPE_DELETE;
                let mtime_ns = v.header.mod_time;
                let last_modified = chrono::Utc.timestamp_nanos(mtime_ns);
                let (size, etag) = if let Some(ref v2) = v.meta.v2 {
                    let etag = v2
                        .meta_user
                        .as_ref()
                        .and_then(|m| m.get("etag"))
                        .cloned()
                        .unwrap_or_default();
                    (v2.size.max(0) as u64, etag)
                } else {
                    (0u64, String::new())
                };
                versions.push(ObjectVersionEntry {
                    key: obj.key.clone(),
                    version_id: version_id_str,
                    is_latest: is_first,
                    last_modified,
                    size,
                    etag,
                    is_delete_marker,
                });
                is_first = false;
                if versions.len() >= max_keys {
                    break 'objs;
                }
            }
        }
        let is_truncated = versions.len() >= max_keys && !page.objects.is_empty();
        Ok(ObjectVersionsPage {
            versions,
            common_prefixes: page.common_prefixes,
            is_truncated,
        })
    }

    // ─── multipart upload ─────────────────────────
    //
    // アップロード中の part は `<data-dir>/.minio.sys/multipart/<upload_id>/` に置く。
    //   - meta.json         … {bucket, key, content_type}
    //   - part.<N>          … 生 payload (bitrot は complete 時に付与)
    //   - part.<N>.etag     … その part の md5 hex (Complete 時の複合 ETag 計算に使う)

    fn multipart_dir(&self, upload_id: &str) -> PathBuf {
        self.root
            .join(".minio.sys")
            .join("multipart")
            .join(upload_id)
    }

    pub async fn init_multipart_upload(
        &self,
        bucket: &str,
        key: &str,
        content_type: &str,
    ) -> std::result::Result<String, StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }
        let upload_id = Uuid::new_v4().simple().to_string();
        let dir = self.multipart_dir(&upload_id);
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(StoreError::Io)?;
        let meta = MultipartMeta {
            bucket: bucket.to_string(),
            key: key.to_string(),
            content_type: content_type.to_string(),
        };
        let meta_json = serde_json::to_vec_pretty(&meta)
            .map_err(|e| StoreError::Other(anyhow::anyhow!(e)))?;
        tokio::fs::write(dir.join("meta.json"), &meta_json)
            .await
            .map_err(StoreError::Io)?;
        Ok(upload_id)
    }

    pub async fn upload_part(
        &self,
        upload_id: &str,
        part_number: u32,
        data: &[u8],
    ) -> std::result::Result<String, StoreError> {
        let dir = self.multipart_dir(upload_id);
        if !dir.is_dir() {
            return Err(StoreError::NotFound);
        }
        let part_path = dir.join(format!("part.{}", part_number));
        tokio::fs::write(&part_path, data)
            .await
            .map_err(StoreError::Io)?;
        let mut hasher = Md5::new();
        hasher.update(data);
        let etag = format!("{:x}", hasher.finalize());
        tokio::fs::write(dir.join(format!("part.{}.etag", part_number)), etag.as_bytes())
            .await
            .map_err(StoreError::Io)?;
        Ok(etag)
    }

    pub async fn complete_multipart_upload(
        &self,
        upload_id: &str,
        parts: &[(u32, String)],
    ) -> std::result::Result<String, StoreError> {
        let dir = self.multipart_dir(upload_id);
        if !dir.is_dir() {
            return Err(StoreError::NotFound);
        }
        let meta_bytes = tokio::fs::read(dir.join("meta.json"))
            .await
            .map_err(StoreError::Io)?;
        let meta: MultipartMeta = serde_json::from_slice(&meta_bytes)
            .map_err(|e| StoreError::Other(anyhow::anyhow!(e)))?;
        if !self
            .bucket_exists(&meta.bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }

        // 各 part の client 提示 etag と server が upload 時に保存した etag を照合し、
        // 複合 ETag = md5(各 part の md5 バイト連結) + "-N" を計算する。
        let mut sorted: Vec<(u32, String)> = parts.to_vec();
        sorted.sort_by_key(|(n, _)| *n);
        let mut etags_bin: Vec<u8> = Vec::new();
        for (n, want_etag) in sorted.iter() {
            let saved_etag_path = dir.join(format!("part.{}.etag", n));
            let saved_etag = tokio::fs::read_to_string(&saved_etag_path)
                .await
                .map_err(|e| {
                    StoreError::Other(anyhow::anyhow!("read part {} etag: {}", n, e))
                })?;
            let real_etag = saved_etag.trim();
            let cleaned = want_etag.trim_matches('"');
            if !cleaned.is_empty() && cleaned != real_etag {
                return Err(StoreError::Other(anyhow::anyhow!(
                    "part {} etag mismatch: client says {}, server computed {}",
                    n,
                    cleaned,
                    real_etag
                )));
            }
            let raw = hex::decode(real_etag)
                .map_err(|e| StoreError::Other(anyhow::anyhow!("etag hex decode: {}", e)))?;
            etags_bin.extend_from_slice(&raw);
        }
        let mut hasher = Md5::new();
        hasher.update(&etags_bin);
        let composite_etag = format!("{:x}-{}", hasher.finalize(), sorted.len());

        // M12: バケットバージョニング状態を取得して既存 versions を保持するか判定。
        let versioning = self
            .get_bucket_versioning(&meta.bucket)
            .await
            .unwrap_or(VersioningStatus::Disabled);

        let new_version_id_bytes: [u8; 16] = if versioning.issues_version_id() {
            let u = Uuid::new_v4();
            *u.as_bytes()
        } else {
            [0u8; 16]
        };

        // 最終 object の directory と ddir を作成、 各 raw part を 1 MiB block 単位で
        // streaming に xl-format の part.N (bitrot 付き) にコピーする。
        // Vec に全体を保持せず、 メモリ使用は bsize=1 MiB のみに保つ。
        let ddir = Uuid::new_v4();
        let obj_dir = self.object_dir(&meta.bucket, &meta.key);

        // 既存 xl.meta を読み込み (Enabled/Suspended のみ)。
        let existing_meta: Option<XlMeta> = if versioning.keeps_history() {
            match tokio::fs::read(obj_dir.join("xl.meta")).await {
                Ok(b) => XlMeta::parse(&b).ok(),
                Err(_) => None,
            }
        } else {
            let _ = tokio::fs::remove_dir_all(&obj_dir).await;
            None
        };

        tokio::fs::create_dir_all(&obj_dir)
            .await
            .map_err(StoreError::Io)?;
        let ddir_dir = obj_dir.join(ddir.to_string());
        tokio::fs::create_dir_all(&ddir_dir)
            .await
            .map_err(StoreError::Io)?;

        let bsize = EC_BSIZE as usize;
        let mut part_nums: Vec<i64> = Vec::new();
        let mut part_sizes: Vec<i64> = Vec::new();
        let mut total_size: i64 = 0;
        for (n, _) in sorted.iter() {
            let src_part_path = dir.join(format!("part.{}", n));
            let dst_part_path = ddir_dir.join(format!("part.{}", *n as i64));
            let payload_size =
                copy_part_with_bitrot(&src_part_path, &dst_part_path, bsize).await?;
            part_nums.push(*n as i64);
            part_sizes.push(payload_size);
            total_size += payload_size;
        }

        let mtime_ns = chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0);
        let mut meta_user = BTreeMap::new();
        meta_user.insert("content-type".to_string(), meta.content_type.clone());
        meta_user.insert("etag".to_string(), composite_etag.clone());

        let v2 = xl_meta::V2Obj {
            id: new_version_id_bytes,
            ddir: *ddir.as_bytes(),
            ec_algo: ERASURE_ALGO_REED_SOLOMON,
            ec_m: 1,
            ec_n: 0,
            ec_bsize: EC_BSIZE,
            ec_index: 1,
            ec_dist: vec![1],
            csum_algo: CHECKSUM_ALGO_HIGHWAY,
            part_nums,
            part_etags: None,
            part_sizes: part_sizes.clone(),
            part_asizes: Some(part_sizes),
            part_idx: None,
            size: total_size,
            mtime: mtime_ns,
            meta_sys: None,
            meta_user: Some(meta_user),
        };
        let header = VersionHeader {
            version_id: new_version_id_bytes,
            mod_time: mtime_ns,
            signature: [0u8; 4],
            ty: VERSION_TYPE_OBJECT,
            flags: FLAG_USES_DATA_DIR,
            ec_n: 0,
            ec_m: 1,
        };
        let vmeta = VersionMeta {
            ty: VERSION_TYPE_OBJECT,
            v2: Some(v2),
            del: None,
            written_by_version: 0,
        };
        let new_version = Version { header, meta: vmeta };

        // Versions の選択的マージ (put_object と同じ logic)。
        let mut versions_to_write: Vec<Version> = Vec::with_capacity(4);
        versions_to_write.push(new_version);
        let mut ddirs_to_remove: Vec<[u8; 16]> = Vec::new();
        if let Some(existing) = existing_meta {
            for v in existing.versions {
                let is_null = v.header.version_id == [0u8; 16];
                let should_keep = match versioning {
                    VersioningStatus::Disabled => false,
                    VersioningStatus::Enabled => true,
                    VersioningStatus::Suspended => !is_null,
                };
                if should_keep {
                    versions_to_write.push(v);
                } else if let Some(ref o) = v.meta.v2 {
                    ddirs_to_remove.push(o.ddir);
                }
            }
        }
        for old_ddir_bytes in ddirs_to_remove {
            let old_ddir_uuid = Uuid::from_bytes(old_ddir_bytes);
            let old_ddir_dir = obj_dir.join(old_ddir_uuid.to_string());
            let _ = tokio::fs::remove_dir_all(&old_ddir_dir).await;
        }

        let xl = XlMeta {
            versions: versions_to_write,
            inline_data: BTreeMap::new(),
        };
        let xl_bytes = xl.serialize().map_err(StoreError::Other)?;
        let xl_meta_path = obj_dir.join("xl.meta");
        tokio::fs::write(&xl_meta_path, &xl_bytes)
            .await
            .map_err(StoreError::Io)?;

        // multipart 作業領域を削除
        let _ = tokio::fs::remove_dir_all(&dir).await;

        Ok(composite_etag)
    }

    pub async fn abort_multipart_upload(
        &self,
        upload_id: &str,
    ) -> std::result::Result<(), StoreError> {
        let dir = self.multipart_dir(upload_id);
        if !dir.is_dir() {
            return Err(StoreError::NotFound);
        }
        tokio::fs::remove_dir_all(&dir)
            .await
            .map_err(StoreError::Io)?;
        Ok(())
    }

    /// `.minio.sys/multipart/` 配下のディレクトリを列挙し、 meta.json の `bucket` が
    /// 一致するものだけ返す。 prefix が空でなければ meta.json の `key` の前方一致で絞る。
    /// pagination は現状 handler 側で max_uploads truncate だけで実装。
    pub async fn list_multipart_uploads(
        &self,
        bucket: &str,
        prefix: &str,
    ) -> std::result::Result<Vec<MultipartUploadInfo>, StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }
        let base = self.root.join(".minio.sys").join("multipart");
        let mut out: Vec<MultipartUploadInfo> = Vec::new();
        if !base.is_dir() {
            return Ok(out);
        }
        let mut entries = tokio::fs::read_dir(&base).await.map_err(StoreError::Io)?;
        while let Some(entry) = entries.next_entry().await.map_err(StoreError::Io)? {
            let path = entry.path();
            let meta_path = path.join("meta.json");
            if !meta_path.is_file() {
                continue;
            }
            let meta_bytes = match tokio::fs::read(&meta_path).await {
                Ok(b) => b,
                Err(_) => continue,
            };
            let meta: MultipartMeta = match serde_json::from_slice(&meta_bytes) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.bucket != bucket {
                continue;
            }
            if !prefix.is_empty() && !meta.key.starts_with(prefix) {
                continue;
            }
            let initiated: DateTime<Utc> = entry
                .metadata()
                .await
                .ok()
                .and_then(|m| m.modified().ok())
                .map(DateTime::<Utc>::from)
                .unwrap_or_else(Utc::now);
            let upload_id = entry.file_name().to_string_lossy().to_string();
            out.push(MultipartUploadInfo {
                upload_id,
                bucket: meta.bucket,
                key: meta.key,
                initiated,
                content_type: meta.content_type,
            });
        }
        out.sort_by(|a, b| {
            a.key
                .cmp(&b.key)
                .then_with(|| a.upload_id.cmp(&b.upload_id))
        });
        Ok(out)
    }

    /// 指定 upload_id の multipart 領域から part.<N> ファイルを列挙する。
    /// bucket / key は meta.json から取り出して合わせて返す。
    pub async fn list_multipart_parts(
        &self,
        upload_id: &str,
    ) -> std::result::Result<(String, String, Vec<PartInfo>), StoreError> {
        let dir = self.multipart_dir(upload_id);
        if !dir.is_dir() {
            return Err(StoreError::NotFound);
        }
        let meta_bytes = tokio::fs::read(dir.join("meta.json"))
            .await
            .map_err(StoreError::Io)?;
        let meta: MultipartMeta = serde_json::from_slice(&meta_bytes)
            .map_err(|e| StoreError::Other(anyhow::anyhow!(e)))?;
        let mut entries = tokio::fs::read_dir(&dir).await.map_err(StoreError::Io)?;
        let mut parts: Vec<PartInfo> = Vec::new();
        while let Some(entry) = entries.next_entry().await.map_err(StoreError::Io)? {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            // "part.<N>" のみを対象にする ("part.<N>.etag" 付きは除外)。
            let rest = match name_str.strip_prefix("part.") {
                Some(r) => r,
                None => continue,
            };
            if rest.contains('.') {
                continue;
            }
            let n: u32 = match rest.parse() {
                Ok(v) => v,
                Err(_) => continue,
            };
            let file_meta = entry.metadata().await.map_err(StoreError::Io)?;
            let size = file_meta.len();
            let etag_path = dir.join(format!("part.{}.etag", n));
            let etag = tokio::fs::read_to_string(&etag_path)
                .await
                .unwrap_or_default()
                .trim()
                .to_string();
            let last_modified: DateTime<Utc> = file_meta
                .modified()
                .ok()
                .map(DateTime::<Utc>::from)
                .unwrap_or_else(Utc::now);
            parts.push(PartInfo {
                part_number: n,
                etag,
                size,
                last_modified,
            });
        }
        parts.sort_by_key(|p| p.part_number);
        Ok((meta.bucket, meta.key, parts))
    }

    /// UploadPartCopy: 既存 object の (任意 range の) データを、 進行中 multipart の
    /// 指定 part_number として保存する。 CopyObject + UploadPart の合成。
    /// range=None なら object 全体を copy する。 大 file (5 GB+) の並列 copy で使う。
    pub async fn upload_part_copy(
        &self,
        upload_id: &str,
        part_number: u32,
        src_bucket: &str,
        src_key: &str,
        range: Option<(u64, u64)>,
    ) -> std::result::Result<(String, u64, DateTime<Utc>), StoreError> {
        // upload_id の妥当性を先に確認する (存在しなければ NoSuchUpload 相当)
        let dir = self.multipart_dir(upload_id);
        if !dir.is_dir() {
            return Err(StoreError::NotFound);
        }
        let src_obj = self.get_object_range(src_bucket, src_key, range, None).await?;
        let etag = self.upload_part(upload_id, part_number, &src_obj.body).await?;
        Ok((etag, src_obj.body.len() as u64, Utc::now()))
    }

    /// put_object と同じロジックだが etag を外部指定できる版。 complete_multipart_upload から呼ぶ。
    async fn put_object_with_etag(
        &self,
        bucket: &str,
        key: &str,
        bytes: &[u8],
        content_type: &str,
        etag: &str,
    ) -> std::result::Result<(), StoreError> {
        // put_object の実装を再利用したいが etag だけ差し替えたいので、 現状は
        // put_object をコピーせず、 一旦通常 put_object して xl.meta を書き換える経路にする。
        let _real_etag = self
            .put_object(bucket, key, bytes, content_type)
            .await?;
        // xl.meta を読み直して MetaUsr.etag を差し替える
        let obj_dir = self.object_dir(bucket, key);
        let xl_meta_path = obj_dir.join("xl.meta");
        let xl_bytes = tokio::fs::read(&xl_meta_path).await.map_err(StoreError::Io)?;
        let mut xl = xl_meta::XlMeta::parse(&xl_bytes).map_err(StoreError::Other)?;
        if let Some(ver) = xl.versions.get_mut(0) {
            if let Some(v2) = ver.meta.v2.as_mut() {
                let mut mu = v2.meta_user.clone().unwrap_or_default();
                mu.insert("etag".to_string(), etag.to_string());
                v2.meta_user = Some(mu);
            }
        }
        let new_bytes = xl.serialize().map_err(StoreError::Other)?;
        tokio::fs::write(&xl_meta_path, &new_bytes)
            .await
            .map_err(StoreError::Io)?;
        Ok(())
    }

    // ─── object tagging (sidecar file: <object_dir>/tags.xml) ─────────

    fn object_tags_path(&self, bucket: &str, key: &str) -> PathBuf {
        self.object_dir(bucket, key).join("tags.xml")
    }

    /// PutObjectTagging: xl-fs のオブジェクト隣接ファイル `tags.xml` に生 XML を保存する。
    /// 呼び出し側で XML の validate は済ませておくこと。
    /// object が存在しない bucket ではエラー、 object 自体は存在しなくても OK (S3 も同挙動)。
    pub async fn put_object_tagging(
        &self,
        bucket: &str,
        key: &str,
        xml: &[u8],
    ) -> std::result::Result<(), StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }
        let obj_dir = self.object_dir(bucket, key);
        if !obj_dir.is_dir() {
            return Err(StoreError::NotFound);
        }
        let p = self.object_tags_path(bucket, key);
        tokio::fs::write(&p, xml).await.map_err(StoreError::Io)?;
        Ok(())
    }

    /// GetObjectTagging: なければ None (空 TagSet を返すのは呼び出し側の責任)。
    pub async fn get_object_tagging(
        &self,
        bucket: &str,
        key: &str,
    ) -> std::result::Result<Option<Vec<u8>>, StoreError> {
        let p = self.object_tags_path(bucket, key);
        match tokio::fs::read(&p).await {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    /// DeleteObjectTagging: 冪等 (存在しなくても Ok(false))。
    pub async fn delete_object_tagging(
        &self,
        bucket: &str,
        key: &str,
    ) -> std::result::Result<bool, StoreError> {
        let p = self.object_tags_path(bucket, key);
        match tokio::fs::remove_file(&p).await {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    // ─── bucket tagging (sidecar file: <bucket_dir>/.tags.xml) ─────────

    fn bucket_tags_path(&self, bucket: &str) -> PathBuf {
        self.bucket_path(bucket).join(".tags.xml")
    }

    pub async fn put_bucket_tagging(
        &self,
        bucket: &str,
        xml: &[u8],
    ) -> std::result::Result<(), StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }
        let p = self.bucket_tags_path(bucket);
        tokio::fs::write(&p, xml).await.map_err(StoreError::Io)?;
        Ok(())
    }

    pub async fn get_bucket_tagging(
        &self,
        bucket: &str,
    ) -> std::result::Result<Option<Vec<u8>>, StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }
        let p = self.bucket_tags_path(bucket);
        match tokio::fs::read(&p).await {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    pub async fn delete_bucket_tagging(
        &self,
        bucket: &str,
    ) -> std::result::Result<bool, StoreError> {
        let p = self.bucket_tags_path(bucket);
        match tokio::fs::remove_file(&p).await {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    // ─── bucket policy (sidecar file: <bucket_dir>/.policy.json) ─────────

    fn bucket_policy_path(&self, bucket: &str) -> PathBuf {
        self.bucket_path(bucket).join(".policy.json")
    }

    pub async fn put_bucket_policy(
        &self,
        bucket: &str,
        json: &[u8],
    ) -> std::result::Result<(), StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }
        let p = self.bucket_policy_path(bucket);
        tokio::fs::write(&p, json).await.map_err(StoreError::Io)?;
        Ok(())
    }

    pub async fn get_bucket_policy(
        &self,
        bucket: &str,
    ) -> std::result::Result<Option<Vec<u8>>, StoreError> {
        let p = self.bucket_policy_path(bucket);
        match tokio::fs::read(&p).await {
            Ok(b) => Ok(Some(b)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    pub async fn delete_bucket_policy(
        &self,
        bucket: &str,
    ) -> std::result::Result<bool, StoreError> {
        let p = self.bucket_policy_path(bucket);
        match tokio::fs::remove_file(&p).await {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StoreError::Io(e)),
        }
    }

    // ─── bucket versioning (sidecar file: <bucket_dir>/.versioning.json) ─────────

    fn bucket_versioning_path(&self, bucket: &str) -> PathBuf {
        self.bucket_path(bucket).join(".versioning.json")
    }

    pub async fn put_bucket_versioning(
        &self,
        bucket: &str,
        status: VersioningStatus,
    ) -> std::result::Result<(), StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }
        // AWS S3 では PUT BucketVersioning に Disabled は指定できない (S3 API 制約)。
        // 呼び出し側で reject するのが本来だが、 backend としては受け入れて記録するだけにする。
        let json = format!(r#"{{"status":"{}"}}"#, status.as_str());
        let p = self.bucket_versioning_path(bucket);
        tokio::fs::write(&p, json.as_bytes())
            .await
            .map_err(StoreError::Io)?;
        Ok(())
    }

    pub async fn get_bucket_versioning(
        &self,
        bucket: &str,
    ) -> std::result::Result<VersioningStatus, StoreError> {
        if !self
            .bucket_exists(bucket)
            .await
            .map_err(StoreError::Other)?
        {
            return Err(StoreError::NotFound);
        }
        let p = self.bucket_versioning_path(bucket);
        match tokio::fs::read(&p).await {
            Ok(b) => {
                let text = String::from_utf8_lossy(&b);
                let status = if text.contains("\"Enabled\"") {
                    VersioningStatus::Enabled
                } else if text.contains("\"Suspended\"") {
                    VersioningStatus::Suspended
                } else {
                    VersioningStatus::Disabled
                };
                Ok(status)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(VersioningStatus::Disabled),
            Err(e) => Err(StoreError::Io(e)),
        }
    }
}

/// multipart upload の meta.json スキーマ。
#[derive(Debug, Serialize, Deserialize)]
struct MultipartMeta {
    bucket: String,
    key: String,
    content_type: String,
}

fn is_inline_data(v2: &xl_meta::V2Obj, flags: u8) -> bool {
    if flags & xl_meta::FLAG_INLINE_DATA != 0 {
        return true;
    }
    if let Some(ms) = &v2.meta_sys {
        return ms.contains_key(xl_meta::INLINE_DATA_KEY);
    }
    false
}

/// 生 payload ファイル (multipart 作業領域の part.N) を、 xl-format の bitrot 付き
/// part.N ファイルに streaming コピーする。 メモリ使用は bsize (=1 MiB) のみで、
/// 200 MB+ の part でも OOM を起こさない。 各 bsize バイトごとに HighwayHash256 の
/// checksum を前置して `[32B checksum][<= bsize payload]` の繰り返しを書き出す。
/// 戻り値: 書き込んだ payload 総バイト数 (checksum は含まない)。
async fn copy_part_with_bitrot(
    src: &Path,
    dst: &Path,
    bsize: usize,
) -> std::result::Result<i64, StoreError> {
    use tokio::io::AsyncReadExt;
    let mut src_f = tokio::fs::File::open(src).await.map_err(StoreError::Io)?;
    let mut dst_f = tokio::fs::File::create(dst).await.map_err(StoreError::Io)?;
    let mut block = vec![0u8; bsize];
    let mut payload_size: i64 = 0;
    loop {
        // block バッファを bsize バイト分埋めるまで src から読む (EOF まで)
        let mut filled = 0usize;
        while filled < block.len() {
            let n = src_f
                .read(&mut block[filled..])
                .await
                .map_err(StoreError::Io)?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        if filled == 0 {
            break;
        }
        let payload = &block[..filled];
        let checksum = xl_meta::highway_hash_256(payload);
        dst_f.write_all(&checksum).await.map_err(StoreError::Io)?;
        dst_f.write_all(payload).await.map_err(StoreError::Io)?;
        payload_size += filled as i64;
        if filled < block.len() {
            break; // EOF
        }
    }
    dst_f.sync_all().await.map_err(StoreError::Io)?;
    Ok(payload_size)
}

fn walk_xl<'a>(
    root: &'a Path,
    dir: &'a Path,
    prefix: &'a str,
    out: &'a mut Vec<ObjectInfo>,
    include_delete_markers: bool,
) -> futures::future::BoxFuture<'a, std::result::Result<(), StoreError>> {
    Box::pin(async move {
        let mut rd = tokio::fs::read_dir(dir).await.map_err(StoreError::Io)?;
        while let Some(ent) = rd.next_entry().await.map_err(StoreError::Io)? {
            let path = ent.path();
            let ft = ent.file_type().await.map_err(StoreError::Io)?;
            if !ft.is_dir() {
                continue;
            }
            let name = ent.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let xl_meta_path = path.join("xl.meta");
            match tokio::fs::metadata(&xl_meta_path).await {
                Ok(_) => {
                    let rel = path.strip_prefix(root).unwrap_or(&path);
                    let key = rel.to_string_lossy().replace('\\', "/");
                    if !prefix.is_empty() && !key.starts_with(prefix) {
                        continue;
                    }
                    if let Ok(bytes) = tokio::fs::read(&xl_meta_path).await {
                        if let Ok(xl) = XlMeta::parse(&bytes) {
                            if let Some(ver) = xl.versions.into_iter().next() {
                                // M12: Delete Marker only の obj_dir は
                                // include_delete_markers=false のときスキップ。
                                // list_objects (versions なし) で DM current の key を
                                // 隠すのが S3 仕様。 list_object_versions 側は
                                // include_delete_markers=true で呼ぶので DM も一覧に含まれる。
                                let is_delete_marker = ver.meta.v2.is_none();
                                if is_delete_marker && !include_delete_markers {
                                    continue;
                                }
                                let last_modified =
                                    chrono::Utc.timestamp_nanos(ver.header.mod_time);
                                let (size, etag) = if let Some(v2) = ver.meta.v2 {
                                    let etag = v2
                                        .meta_user
                                        .as_ref()
                                        .and_then(|m| m.get("etag").cloned())
                                        .unwrap_or_default();
                                    (v2.size.max(0) as u64, etag)
                                } else {
                                    (0u64, String::new())
                                };
                                out.push(ObjectInfo {
                                    key,
                                    last_modified,
                                    size,
                                    etag,
                                });
                            }
                        }
                    }
                }
                Err(_) => {
                    walk_xl(root, &path, prefix, out, include_delete_markers).await?;
                }
            }
        }
        Ok(())
    })
}
