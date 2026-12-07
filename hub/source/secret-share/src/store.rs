//! 断片の保管 (redb、組み込みのキーバリュー保管、ファイル 1 つ)。
//!
//! キーは窓口役が作る識別子 (用途と名前の SHA-256、64 桁の16進)。
//! 保管役には用途も名前も中身も渡らない。
//!
//! 1 つの識別子につき、新しい順に 2 組まで断片を持つ。
//! 書き込みが途中で失敗しても、1 つ前の組で元の値を戻せるようにするため。
//!
//! 窓口役だけは、識別子と用途・名前の対応 (名前の台帳、表 names) も持つ。
//! 値は持たない。点検の画面で「何が入っているか」を見せるためのもの。

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use redb::{Database, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

const TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("shares");
const NAMES: TableDefinition<&str, &[u8]> = TableDefinition::new("names");
const KEEP_SETS: usize = 2;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ShareSet {
    /// 書き込み 1 回ごとの組の識別子 (16 桁の16進)
    pub set: String,
    /// 書き込み時刻 (UNIX ミリ秒、窓口役の時計)
    pub t: i64,
    /// 断片の x 座標 (1..=254)
    pub x: u8,
    /// 断片の値 (base64)
    pub y: String,
}

/// 断片の値を含まない要約 (保管役の一覧で返す)
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ShareMeta {
    pub set: String,
    pub t: i64,
    pub x: u8,
    /// 断片の長さ (バイト)。元の値の長さと同じ
    pub len: usize,
}

impl ShareMeta {
    pub fn of(s: &ShareSet) -> Self {
        let len = B64.decode(&s.y).map(|v| v.len()).unwrap_or(0);
        Self { set: s.set.clone(), t: s.t, x: s.x, len }
    }
}

#[derive(Serialize, Deserialize, Default, Debug)]
pub struct Record {
    pub sets: Vec<ShareSet>,
}

/// 名前の台帳の 1 行 (窓口役のみ)
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Name {
    pub ns: String,
    pub key: String,
    /// 台帳に載せた時刻 (UNIX ミリ秒)
    pub t: i64,
}

#[derive(Clone)]
pub struct ShareStore {
    db: Arc<Database>,
}

fn e<E: std::fmt::Display>(x: E) -> String {
    x.to_string()
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

impl ShareStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        let db = Database::create(path).map_err(e)?;
        // 表を先に作っておく (読み取りで「表が無い」を出さないため)
        let tx = db.begin_write().map_err(e)?;
        {
            let _t = tx.open_table(TABLE).map_err(e)?;
            let _n = tx.open_table(NAMES).map_err(e)?;
        }
        tx.commit().map_err(e)?;
        Ok(Self { db: Arc::new(db) })
    }

    pub fn get(&self, id: &str) -> Result<Option<Record>, String> {
        let tx = self.db.begin_read().map_err(e)?;
        let t = tx.open_table(TABLE).map_err(e)?;
        let raw = t.get(id).map_err(e)?.map(|g| g.value().to_vec());
        match raw {
            None => Ok(None),
            Some(v) => serde_json::from_slice(&v).map(Some).map_err(e),
        }
    }

    /// 預かっている識別子と、その断片の要約 (断片の値は含めない)
    pub fn list(&self) -> Result<Vec<(String, Vec<ShareMeta>)>, String> {
        let tx = self.db.begin_read().map_err(e)?;
        let t = tx.open_table(TABLE).map_err(e)?;
        let mut out = vec![];
        for row in t.iter().map_err(e)? {
            let (k, v) = row.map_err(e)?;
            let rec: Record = serde_json::from_slice(v.value()).unwrap_or_default();
            out.push((k.value().to_string(), rec.sets.iter().map(ShareMeta::of).collect()));
        }
        Ok(out)
    }

    pub fn put(&self, id: &str, share: ShareSet) -> Result<(), String> {
        let tx = self.db.begin_write().map_err(e)?;
        {
            let mut t = tx.open_table(TABLE).map_err(e)?;
            let cur = t.get(id).map_err(e)?.map(|g| g.value().to_vec());
            let mut rec: Record = match cur {
                None => Record::default(),
                Some(v) => serde_json::from_slice(&v).unwrap_or_default(),
            };
            rec.sets.retain(|s| s.set != share.set);
            rec.sets.push(share);
            rec.sets.sort_by(|a, b| b.t.cmp(&a.t));
            rec.sets.truncate(KEEP_SETS);
            let bytes = serde_json::to_vec(&rec).map_err(e)?;
            t.insert(id, bytes.as_slice()).map_err(e)?;
        }
        tx.commit().map_err(e)
    }

    /// set を指定すればその組だけ、指定しなければ識別子ごと消す。
    /// 消すものがあったら true。
    pub fn delete(&self, id: &str, set: Option<&str>) -> Result<bool, String> {
        let tx = self.db.begin_write().map_err(e)?;
        let removed;
        {
            let mut t = tx.open_table(TABLE).map_err(e)?;
            match set {
                None => {
                    removed = t.remove(id).map_err(e)?.is_some();
                }
                Some(set) => {
                    let cur = t.get(id).map_err(e)?.map(|g| g.value().to_vec());
                    match cur {
                        None => removed = false,
                        Some(v) => {
                            let mut rec: Record = serde_json::from_slice(&v).unwrap_or_default();
                            let before = rec.sets.len();
                            rec.sets.retain(|s| s.set != set);
                            removed = rec.sets.len() != before;
                            if rec.sets.is_empty() {
                                t.remove(id).map_err(e)?;
                            } else if removed {
                                let bytes = serde_json::to_vec(&rec).map_err(e)?;
                                t.insert(id, bytes.as_slice()).map_err(e)?;
                            }
                        }
                    }
                }
            }
        }
        tx.commit().map_err(e)?;
        Ok(removed)
    }

    // ---- 名前の台帳 (窓口役のみ使う) ----

    pub fn name_known(&self, id: &str) -> Result<bool, String> {
        let tx = self.db.begin_read().map_err(e)?;
        let t = tx.open_table(NAMES).map_err(e)?;
        let hit = t.get(id).map_err(e)?.is_some();
        Ok(hit)
    }

    pub fn name_put(&self, id: &str, name: &Name) -> Result<(), String> {
        let bytes = serde_json::to_vec(name).map_err(e)?;
        let tx = self.db.begin_write().map_err(e)?;
        {
            let mut t = tx.open_table(NAMES).map_err(e)?;
            t.insert(id, bytes.as_slice()).map_err(e)?;
        }
        tx.commit().map_err(e)
    }

    pub fn name_delete(&self, id: &str) -> Result<(), String> {
        let tx = self.db.begin_write().map_err(e)?;
        {
            let mut t = tx.open_table(NAMES).map_err(e)?;
            t.remove(id).map_err(e)?;
        }
        tx.commit().map_err(e)
    }

    pub fn names(&self) -> Result<HashMap<String, Name>, String> {
        let tx = self.db.begin_read().map_err(e)?;
        let t = tx.open_table(NAMES).map_err(e)?;
        let mut out = HashMap::new();
        for row in t.iter().map_err(e)? {
            let (k, v) = row.map_err(e)?;
            if let Ok(n) = serde_json::from_slice::<Name>(v.value()) {
                out.insert(k.value().to_string(), n);
            }
        }
        Ok(out)
    }
}
