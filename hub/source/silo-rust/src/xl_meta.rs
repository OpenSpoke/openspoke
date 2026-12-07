//! MinIO XL v3 (xl-single / SNSD) の xl.meta ファイルフォーマット完全実装。
//!
//! 仕様源: your-org-name/silo cmd/xl-storage-format-v2.go と
//! cmd/xl-storage-meta-inline.go を系統的に読解した結果に基づく。
//!
//!
//! 独立実装 (Go コード直接コピーはなし)、 仕様理解と実データからの検証のみを流用。
//!
//! # ワイヤーフォーマット
//!
//! ```text
//! [0..4]   "XL2 " (magic)
//! [4..6]   xlVersionMajor (u16 LE) = 1
//! [6..8]   xlVersionMinor (u16 LE) = 3
//! [8]      0xc6 (msgpack bin32)
//! [9..13]  outer_len (u32 BE)
//! [13..13+outer_len]
//!          msgpack payload:
//!            fixint xlHeaderVersion = 3
//!            fixint xlMetaVersion   = 3
//!            fixint versions_count
//!            for each version:
//!              bin(header_bytes)  = fixarray 7 の xlMetaV2VersionHeader
//!              bin(meta_bytes)    = fixmap の xlMetaV2Version
//! [payload_end..payload_end+5]
//!          CRC: 0xce + xxhash.Sum64(payload) 下位 32 bit (u32 BE)
//! [payload_end+5..]
//!          xlMetaInlineData (Flag に InlineData がある場合):
//!            [1 バイト] xlMetaInlineDataVer = 1
//!            msgpack map:
//!              key: string (バージョン ID 文字列)
//!              value: bin (先頭 32 バイト HighwayHash256 + 実データ)
//! ```

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use byteorder::{BigEndian, LittleEndian, ReadBytesExt, WriteBytesExt};
use serde::{Deserialize, Serialize};
use serde_bytes::ByteBuf;
use xxhash_rust::xxh64::xxh64;

// ─── 定数 ──────────────────────────────────

pub const MAGIC: [u8; 4] = *b"XL2 ";
pub const XL_VERSION_MAJOR: u16 = 1;
pub const XL_VERSION_MINOR: u16 = 3;

pub const XL_HEADER_VERSION: u8 = 3;
pub const XL_META_VERSION: u8 = 3;

pub const XL_META_INLINE_DATA_VER: u8 = 1;

/// VersionType (xl-storage-format-v2.go line 108-114)。
pub const VERSION_TYPE_OBJECT: u8 = 1;
pub const VERSION_TYPE_DELETE: u8 = 2;
pub const VERSION_TYPE_LEGACY: u8 = 3;

/// ErasureAlgo (line 124-127)。 SNSD でも常に Reed-Solomon = 1。
pub const ERASURE_ALGO_REED_SOLOMON: u8 = 1;

/// ChecksumAlgo (line 138-141)。 現行は HighwayHash256 = 1。
pub const CHECKSUM_ALGO_HIGHWAY: u8 = 1;

/// xlFlags (line 193-197)。
pub const FLAG_FREE_VERSION: u8 = 1 << 0;
pub const FLAG_USES_DATA_DIR: u8 = 1 << 1;
pub const FLAG_INLINE_DATA: u8 = 1 << 2;

/// MinIO 内部メタデータのキー接頭辞と inline-data キー。
pub const RESERVED_METADATA_PREFIX_LOWER: &str = "x-minio-internal-";
pub const INLINE_DATA_KEY: &str = "x-minio-internal-inline-data";

// ─── 型定義 ──────────────────────────────────

/// xlMetaV2VersionHeader は `msgp:tuple` で fixarray として書かれる。
/// 現行の書き込みは 7 要素、 古い書き込みは 5 要素 (EcN, EcM なし)。 パーサは両方に対応する。
#[derive(Debug, Clone, Default)]
pub struct VersionHeader {
    pub version_id: [u8; 16],
    pub mod_time: i64,
    pub signature: [u8; 4],
    pub ty: u8,
    pub flags: u8,
    pub ec_n: u8,
    pub ec_m: u8,
}

/// xlMetaV2Object (17〜18 field の fixmap)。
///
/// 注意: msgpack のキーは "MetaUsr" (Go の field 名 MetaUser とは別、 msgp タグでこう定義されている)。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct V2Obj {
    #[serde(rename = "ID", with = "bytes16")]
    pub id: [u8; 16],
    #[serde(rename = "DDir", with = "bytes16")]
    pub ddir: [u8; 16],
    #[serde(rename = "EcAlgo")]
    pub ec_algo: u8,
    #[serde(rename = "EcM")]
    pub ec_m: i64,
    #[serde(rename = "EcN")]
    pub ec_n: i64,
    #[serde(rename = "EcBSize")]
    pub ec_bsize: i64,
    #[serde(rename = "EcIndex")]
    pub ec_index: i64,
    #[serde(rename = "EcDist")]
    pub ec_dist: Vec<u8>,
    #[serde(rename = "CSumAlgo")]
    pub csum_algo: u8,
    #[serde(rename = "PartNums")]
    pub part_nums: Vec<i64>,
    #[serde(rename = "PartETags", default)]
    pub part_etags: Option<Vec<String>>,
    #[serde(rename = "PartSizes")]
    pub part_sizes: Vec<i64>,
    #[serde(rename = "PartASizes", default)]
    pub part_asizes: Option<Vec<i64>>,
    #[serde(rename = "PartIdx", default, skip_serializing_if = "Option::is_none")]
    pub part_idx: Option<Vec<ByteBuf>>,
    #[serde(rename = "Size")]
    pub size: i64,
    #[serde(rename = "MTime")]
    pub mtime: i64,
    #[serde(rename = "MetaSys", default)]
    pub meta_sys: Option<BTreeMap<String, ByteBuf>>,
    #[serde(rename = "MetaUsr", default)]
    pub meta_user: Option<BTreeMap<String, String>>,
}

/// xlMetaV2DeleteMarker (3 field の fixmap)。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeleteMarker {
    #[serde(rename = "ID", with = "bytes16")]
    pub id: [u8; 16],
    #[serde(rename = "MTime")]
    pub mtime: i64,
    #[serde(rename = "MetaSys", default, skip_serializing_if = "Option::is_none")]
    pub meta_sys: Option<BTreeMap<String, ByteBuf>>,
}

/// xlMetaV2Version は fixmap で、 `Type` と `v` は必須、 V1Obj/V2Obj/DelObj は omitempty。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VersionMeta {
    #[serde(rename = "Type")]
    pub ty: u8,
    #[serde(rename = "V2Obj", default, skip_serializing_if = "Option::is_none")]
    pub v2: Option<V2Obj>,
    #[serde(rename = "DelObj", default, skip_serializing_if = "Option::is_none")]
    pub del: Option<DeleteMarker>,
    #[serde(rename = "v", default)]
    pub written_by_version: u64,
}

/// 1 バージョンぶんのエントリ (header + meta)。
#[derive(Debug, Clone, Default)]
pub struct Version {
    pub header: VersionHeader,
    pub meta: VersionMeta,
}

/// xl.meta ファイル全体の論理表現。
#[derive(Debug, Clone, Default)]
pub struct XlMeta {
    pub versions: Vec<Version>,
    /// key = バージョン ID 文字列 (null バージョンは "")、 value = [32 バイト HighwayHash256][実データ]。
    pub inline_data: BTreeMap<String, Vec<u8>>,
}

/// `[u8; 16]` を msgpack bin として serialize/deserialize するアダプタ。
mod bytes16 {
    use serde::{Deserialize, Deserializer, Serializer};
    use serde_bytes::ByteBuf;

    pub fn serialize<S: Serializer>(v: &[u8; 16], s: S) -> Result<S::Ok, S::Error> {
        serde_bytes::serialize(v.as_slice(), s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 16], D::Error> {
        let bb = ByteBuf::deserialize(d)?;
        let mut out = [0u8; 16];
        let n = bb.len().min(16);
        out[..n].copy_from_slice(&bb[..n]);
        Ok(out)
    }
}

// ─── XlMeta 本体 ──────────────────────────────

impl XlMeta {
    pub fn new() -> Self {
        Self::default()
    }

    /// xl.meta ファイル全体をシリアライズして返す。
    pub fn serialize(&self) -> Result<Vec<u8>> {
        // 内側の msgpack payload を先に組み立てる
        let mut payload = Vec::with_capacity(512);
        write_uint(&mut payload, XL_HEADER_VERSION as u64);
        write_uint(&mut payload, XL_META_VERSION as u64);
        write_int(&mut payload, self.versions.len() as i64);
        for v in &self.versions {
            let hdr_bytes = serialize_version_header(&v.header)?;
            write_bin(&mut payload, &hdr_bytes);
            let meta_bytes =
                rmp_serde::to_vec_named(&v.meta).with_context(|| "encode VersionMeta")?;
            write_bin(&mut payload, &meta_bytes);
        }

        // ファイル全体を組み立てる
        let inline_bytes = serialize_inline_data(&self.inline_data)?;
        let mut out = Vec::with_capacity(13 + payload.len() + 5 + inline_bytes.len());
        out.extend_from_slice(&MAGIC);
        out.write_u16::<LittleEndian>(XL_VERSION_MAJOR)?;
        out.write_u16::<LittleEndian>(XL_VERSION_MINOR)?;
        out.push(0xc6);
        out.write_u32::<BigEndian>(payload.len() as u32)?;
        out.extend_from_slice(&payload);

        // CRC 5 バイト: 0xce + xxhash64(payload) の下位 32 bit BE
        let crc = xxh64(&payload, 0) as u32;
        out.push(0xce);
        out.write_u32::<BigEndian>(crc)?;

        // Inline data (存在すれば)
        if !inline_bytes.is_empty() {
            out.extend_from_slice(&inline_bytes);
        }
        Ok(out)
    }

    /// xl.meta のバイト列全体をパースする。
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 13 {
            bail!("xl.meta too short: {} bytes", bytes.len());
        }
        if &bytes[0..4] != MAGIC.as_slice() {
            bail!("bad xl.meta magic: {:x?}", &bytes[0..4]);
        }
        let _major = (&bytes[4..6]).read_u16::<LittleEndian>()?;
        let _minor = (&bytes[6..8]).read_u16::<LittleEndian>()?;
        if bytes[8] != 0xc6 {
            bail!("expected bin32 outer marker at offset 8, got 0x{:02x}", bytes[8]);
        }
        let payload_len = (&bytes[9..13]).read_u32::<BigEndian>()? as usize;
        let payload_end = 13 + payload_len;
        if payload_end > bytes.len() {
            bail!("payload overflow: payload_len={} file_len={}", payload_len, bytes.len());
        }
        let payload = &bytes[13..payload_end];

        // CRC 5 バイト (0xce + u32 BE)。 現状は marker のみ確認、 値は許容 (書き手が古い可能性)。
        if payload_end + 5 > bytes.len() {
            bail!("no CRC after payload");
        }
        if bytes[payload_end] != 0xce {
            bail!("expected 0xce CRC marker, got 0x{:02x}", bytes[payload_end]);
        }

        // Inline data
        let inline_start = payload_end + 5;
        let inline_data = if inline_start < bytes.len() {
            parse_inline_data(&bytes[inline_start..])?
        } else {
            BTreeMap::new()
        };

        // Payload の decode
        let mut pos = 0;
        let _hdr_v = read_uint(payload, &mut pos)? as u8;
        let _meta_v = read_uint(payload, &mut pos)? as u8;
        let count = read_int(payload, &mut pos)? as usize;

        let mut versions = Vec::with_capacity(count);
        for _ in 0..count {
            let hdr_bytes = read_bin(payload, &mut pos)?;
            let header = parse_version_header(hdr_bytes)?;
            let meta_bytes = read_bin(payload, &mut pos)?;
            let meta: VersionMeta = rmp_serde::from_slice(meta_bytes)
                .with_context(|| "decode VersionMeta")?;
            versions.push(Version { header, meta });
        }

        Ok(XlMeta {
            versions,
            inline_data,
        })
    }
}

// ─── VersionHeader の serialize/parse ────────────────────

fn serialize_version_header(hdr: &VersionHeader) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(64);
    out.push(0x97); // fixarray of 7 (現行書き込みは常に 7 要素)
    write_bin(&mut out, &hdr.version_id);
    out.push(0xd3);
    out.write_i64::<BigEndian>(hdr.mod_time)?;
    write_bin(&mut out, &hdr.signature);
    write_uint(&mut out, hdr.ty as u64);
    write_uint(&mut out, hdr.flags as u64);
    write_uint(&mut out, hdr.ec_n as u64);
    write_uint(&mut out, hdr.ec_m as u64);
    Ok(out)
}

fn parse_version_header(bytes: &[u8]) -> Result<VersionHeader> {
    if bytes.is_empty() {
        bail!("empty version header");
    }
    let marker = bytes[0];
    if !(0x90..=0x9f).contains(&marker) {
        bail!("expected fixarray for version header, got 0x{:02x}", marker);
    }
    let count = (marker & 0x0f) as usize;
    let mut pos = 1;

    // VersionID (bin 16)
    let vid_bytes = read_bin(bytes, &mut pos)?;
    let mut version_id = [0u8; 16];
    let n = vid_bytes.len().min(16);
    version_id[..n].copy_from_slice(&vid_bytes[..n]);

    // ModTime (int64 marker = 0xd3)
    if pos + 9 > bytes.len() || bytes[pos] != 0xd3 {
        bail!(
            "expected int64 marker (0xd3) for ModTime at offset {}, got 0x{:02x}",
            pos,
            bytes.get(pos).copied().unwrap_or(0)
        );
    }
    pos += 1;
    let mod_time = (&bytes[pos..pos + 8]).read_i64::<BigEndian>()?;
    pos += 8;

    // Signature (bin 4)
    let sig_bytes = read_bin(bytes, &mut pos)?;
    let mut signature = [0u8; 4];
    let n = sig_bytes.len().min(4);
    signature[..n].copy_from_slice(&sig_bytes[..n]);

    // Type (u8)
    let ty = read_uint(bytes, &mut pos)? as u8;

    let mut flags = 0u8;
    let mut ec_n = 0u8;
    let mut ec_m = 0u8;
    if count >= 5 {
        flags = read_uint(bytes, &mut pos)? as u8;
    }
    if count >= 7 {
        ec_n = read_uint(bytes, &mut pos)? as u8;
        ec_m = read_uint(bytes, &mut pos)? as u8;
    }
    Ok(VersionHeader {
        version_id,
        mod_time,
        signature,
        ty,
        flags,
        ec_n,
        ec_m,
    })
}

// ─── xlMetaInlineData ────────────────────────────

fn serialize_inline_data(data: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(data.values().map(|v| v.len() + 32).sum::<usize>() + 32);
    out.push(XL_META_INLINE_DATA_VER);
    write_map_header(&mut out, data.len())?;
    for (k, v) in data {
        write_str(&mut out, k)?;
        write_bin(&mut out, v);
    }
    Ok(out)
}

fn parse_inline_data(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    if bytes.is_empty() {
        return Ok(BTreeMap::new());
    }
    let ver = bytes[0];
    if ver != XL_META_INLINE_DATA_VER {
        // 不明バージョンでもエラーにはせず空を返す (Go 実装の behavior 互換)
        return Ok(BTreeMap::new());
    }
    let mut pos = 1;
    let count = read_map_header(bytes, &mut pos)?;
    let mut out = BTreeMap::new();
    for _ in 0..count {
        let k = read_str(bytes, &mut pos)?.to_string();
        let v = read_bin(bytes, &mut pos)?.to_vec();
        out.insert(k, v);
    }
    Ok(out)
}

// ─── msgpack low-level helpers (bin, uint, int, str, map header) ─────

fn write_uint(out: &mut Vec<u8>, v: u64) {
    if v <= 0x7f {
        out.push(v as u8);
    } else if v <= 0xff {
        out.push(0xcc);
        out.push(v as u8);
    } else if v <= 0xffff {
        out.push(0xcd);
        out.write_u16::<BigEndian>(v as u16).unwrap();
    } else if v <= 0xffff_ffff {
        out.push(0xce);
        out.write_u32::<BigEndian>(v as u32).unwrap();
    } else {
        out.push(0xcf);
        out.write_u64::<BigEndian>(v).unwrap();
    }
}

fn write_int(out: &mut Vec<u8>, v: i64) {
    if v >= 0 {
        write_uint(out, v as u64);
    } else if v >= -32 {
        // negative fixint
        out.push(v as i8 as u8);
    } else if v >= i8::MIN as i64 {
        out.push(0xd0);
        out.push(v as i8 as u8);
    } else if v >= i16::MIN as i64 {
        out.push(0xd1);
        out.write_i16::<BigEndian>(v as i16).unwrap();
    } else if v >= i32::MIN as i64 {
        out.push(0xd2);
        out.write_i32::<BigEndian>(v as i32).unwrap();
    } else {
        out.push(0xd3);
        out.write_i64::<BigEndian>(v).unwrap();
    }
}

fn write_bin(out: &mut Vec<u8>, data: &[u8]) {
    match data.len() {
        n if n <= 0xff => {
            out.push(0xc4);
            out.push(n as u8);
        }
        n if n <= 0xffff => {
            out.push(0xc5);
            out.write_u16::<BigEndian>(n as u16).unwrap();
        }
        n => {
            out.push(0xc6);
            out.write_u32::<BigEndian>(n as u32).unwrap();
        }
    }
    out.extend_from_slice(data);
}

fn write_str(out: &mut Vec<u8>, s: &str) -> Result<()> {
    let bytes = s.as_bytes();
    match bytes.len() {
        n if n <= 31 => out.push(0xa0 | (n as u8)),
        n if n <= 0xff => {
            out.push(0xd9);
            out.push(n as u8);
        }
        n if n <= 0xffff => {
            out.push(0xda);
            out.write_u16::<BigEndian>(n as u16)?;
        }
        n => {
            out.push(0xdb);
            out.write_u32::<BigEndian>(n as u32)?;
        }
    }
    out.extend_from_slice(bytes);
    Ok(())
}

fn write_map_header(out: &mut Vec<u8>, n: usize) -> Result<()> {
    match n {
        0..=15 => out.push(0x80 | (n as u8)),
        16..=0xffff => {
            out.push(0xde);
            out.write_u16::<BigEndian>(n as u16)?;
        }
        _ => {
            out.push(0xdf);
            out.write_u32::<BigEndian>(n as u32)?;
        }
    }
    Ok(())
}

fn read_uint(bytes: &[u8], pos: &mut usize) -> Result<u64> {
    if *pos >= bytes.len() {
        bail!("read_uint: EOF");
    }
    let b = bytes[*pos];
    *pos += 1;
    match b {
        0x00..=0x7f => Ok(b as u64),
        0xcc => {
            let n = bytes[*pos] as u64;
            *pos += 1;
            Ok(n)
        }
        0xcd => {
            let n = (&bytes[*pos..*pos + 2]).read_u16::<BigEndian>()? as u64;
            *pos += 2;
            Ok(n)
        }
        0xce => {
            let n = (&bytes[*pos..*pos + 4]).read_u32::<BigEndian>()? as u64;
            *pos += 4;
            Ok(n)
        }
        0xcf => {
            let n = (&bytes[*pos..*pos + 8]).read_u64::<BigEndian>()?;
            *pos += 8;
            Ok(n)
        }
        _ => bail!("read_uint: unexpected marker 0x{:02x}", b),
    }
}

fn read_int(bytes: &[u8], pos: &mut usize) -> Result<i64> {
    if *pos >= bytes.len() {
        bail!("read_int: EOF");
    }
    let b = bytes[*pos];
    *pos += 1;
    match b {
        0x00..=0x7f => Ok(b as i64),
        0xe0..=0xff => Ok((b as i8) as i64),
        0xcc => {
            let n = bytes[*pos] as i64;
            *pos += 1;
            Ok(n)
        }
        0xcd => {
            let n = (&bytes[*pos..*pos + 2]).read_u16::<BigEndian>()? as i64;
            *pos += 2;
            Ok(n)
        }
        0xce => {
            let n = (&bytes[*pos..*pos + 4]).read_u32::<BigEndian>()? as i64;
            *pos += 4;
            Ok(n)
        }
        0xcf => {
            let n = (&bytes[*pos..*pos + 8]).read_u64::<BigEndian>()? as i64;
            *pos += 8;
            Ok(n)
        }
        0xd0 => {
            let n = bytes[*pos] as i8 as i64;
            *pos += 1;
            Ok(n)
        }
        0xd1 => {
            let n = (&bytes[*pos..*pos + 2]).read_i16::<BigEndian>()? as i64;
            *pos += 2;
            Ok(n)
        }
        0xd2 => {
            let n = (&bytes[*pos..*pos + 4]).read_i32::<BigEndian>()? as i64;
            *pos += 4;
            Ok(n)
        }
        0xd3 => {
            let n = (&bytes[*pos..*pos + 8]).read_i64::<BigEndian>()?;
            *pos += 8;
            Ok(n)
        }
        _ => bail!("read_int: unexpected marker 0x{:02x}", b),
    }
}

fn read_bin<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    if *pos >= bytes.len() {
        bail!("read_bin: EOF");
    }
    let b = bytes[*pos];
    *pos += 1;
    let len = match b {
        0xc4 => {
            let n = bytes[*pos] as usize;
            *pos += 1;
            n
        }
        0xc5 => {
            let n = (&bytes[*pos..*pos + 2]).read_u16::<BigEndian>()? as usize;
            *pos += 2;
            n
        }
        0xc6 => {
            let n = (&bytes[*pos..*pos + 4]).read_u32::<BigEndian>()? as usize;
            *pos += 4;
            n
        }
        _ => bail!("read_bin: unexpected marker 0x{:02x}", b),
    };
    let end = *pos + len;
    if end > bytes.len() {
        bail!("read_bin: overflow");
    }
    let slice = &bytes[*pos..end];
    *pos = end;
    Ok(slice)
}

fn read_str<'a>(bytes: &'a [u8], pos: &mut usize) -> Result<&'a str> {
    if *pos >= bytes.len() {
        bail!("read_str: EOF");
    }
    let b = bytes[*pos];
    *pos += 1;
    let len = match b {
        0xa0..=0xbf => (b & 0x1f) as usize,
        0xd9 => {
            let n = bytes[*pos] as usize;
            *pos += 1;
            n
        }
        0xda => {
            let n = (&bytes[*pos..*pos + 2]).read_u16::<BigEndian>()? as usize;
            *pos += 2;
            n
        }
        0xdb => {
            let n = (&bytes[*pos..*pos + 4]).read_u32::<BigEndian>()? as usize;
            *pos += 4;
            n
        }
        _ => bail!("read_str: unexpected marker 0x{:02x}", b),
    };
    let end = *pos + len;
    if end > bytes.len() {
        bail!("read_str: overflow");
    }
    let s = std::str::from_utf8(&bytes[*pos..end])
        .with_context(|| "read_str: invalid utf-8")?;
    *pos = end;
    Ok(s)
}

fn read_map_header(bytes: &[u8], pos: &mut usize) -> Result<usize> {
    if *pos >= bytes.len() {
        bail!("read_map_header: EOF");
    }
    let b = bytes[*pos];
    *pos += 1;
    match b {
        0x80..=0x8f => Ok((b & 0x0f) as usize),
        0xde => {
            let n = (&bytes[*pos..*pos + 2]).read_u16::<BigEndian>()? as usize;
            *pos += 2;
            Ok(n)
        }
        0xdf => {
            let n = (&bytes[*pos..*pos + 4]).read_u32::<BigEndian>()? as usize;
            *pos += 4;
            Ok(n)
        }
        _ => bail!("read_map_header: unexpected marker 0x{:02x}", b),
    }
}

// ─── HighwayHash256 (inline data の checksum) ────────────────

/// MinIO の bitrot 用 magic key。 silo/cmd/bitrot.go の `magicHighwayHash256Key` と同じ 32 バイト。
/// > magic HH-256 key as HH-256 hash of the first 100 decimals of π as utf-8 string with a zero key.
const MINIO_HIGHWAY_KEY: [u8; 32] = [
    0x4b, 0xe7, 0x34, 0xfa, 0x8e, 0x23, 0x8a, 0xcd, 0x26, 0x3e, 0x83, 0xe6, 0xbb, 0x96, 0x85, 0x52,
    0x04, 0x0f, 0x93, 0x5d, 0xa3, 0x9f, 0x44, 0x14, 0x97, 0xe0, 0x9d, 0x13, 0x22, 0xde, 0x36, 0xa0,
];

fn highway_key() -> highway::Key {
    // highway::Key([u64; 4]) は LE で 4 個の u64。 32 バイトを LE で 8 バイトずつ切って u64 に。
    let mut ks = [0u64; 4];
    for i in 0..4 {
        let mut buf = [0u8; 8];
        buf.copy_from_slice(&MINIO_HIGHWAY_KEY[i * 8..(i + 1) * 8]);
        ks[i] = u64::from_le_bytes(buf);
    }
    highway::Key(ks)
}

/// MinIO は inline data / part.N の各 1 MiB ブロックの先頭 32 バイトに HighwayHash256 チェックサムを埋め込む。
/// `payload` の HighwayHash256 (MinIO magic key) を計算して返す。
pub fn highway_hash_256(payload: &[u8]) -> [u8; 32] {
    use highway::{HighwayHash, HighwayHasher};
    let mut hasher = HighwayHasher::new(highway_key());
    hasher.append(payload);
    let hash = hasher.finalize256();
    let mut out = [0u8; 32];
    for (i, v) in hash.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    out
}
