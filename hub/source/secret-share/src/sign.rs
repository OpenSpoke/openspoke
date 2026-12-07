//! 窓口役 → 保管役の依頼の署名と検証 (Ed25519)。
//!
//! 署名対象の文字列:
//!   METHOD \n PATH_AND_QUERY \n UNIX秒 \n NONCE \n SHA256(本文) の16進
//!
//! 保管役は窓口役の公開鍵だけを持つ。秘密を運ぶ必要はない。
//! 時刻のずれは ±60 秒まで、同じ NONCE の再送は拒む。

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;

pub const H_TIME: &str = "x-ss-time";
pub const H_NONCE: &str = "x-ss-nonce";
pub const H_SIG: &str = "x-ss-signature";

const MAX_SKEW_SECS: i64 = 60;

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn canonical(method: &str, path: &str, time: i64, nonce: &str, body: &[u8]) -> Vec<u8> {
    let h = hex::encode(Sha256::digest(body));
    format!("{method}\n{path}\n{time}\n{nonce}\n{h}").into_bytes()
}

pub struct RequestSigner {
    key: SigningKey,
}

impl RequestSigner {
    pub fn new(seed: [u8; 32]) -> Self {
        Self { key: SigningKey::from_bytes(&seed) }
    }

    pub fn public_key_b64(&self) -> String {
        B64.encode(self.key.verifying_key().to_bytes())
    }

    /// 付けるべきヘッダー (名前, 値) を返す
    pub fn headers(&self, method: &str, path: &str, body: &[u8]) -> Vec<(&'static str, String)> {
        let time = now_secs();
        let mut n = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut n);
        let nonce = hex::encode(n);
        let sig = self.key.sign(&canonical(method, path, time, &nonce, body));
        vec![
            (H_TIME, time.to_string()),
            (H_NONCE, nonce),
            (H_SIG, B64.encode(sig.to_bytes())),
        ]
    }
}

pub struct RequestVerifier {
    key: VerifyingKey,
    seen: Mutex<HashMap<String, i64>>,
}

impl RequestVerifier {
    pub fn from_b64(public_key: &str) -> Result<Self, String> {
        let raw = B64
            .decode(public_key.trim())
            .map_err(|e| format!("public key base64: {e}"))?;
        let arr: [u8; 32] = raw
            .try_into()
            .map_err(|_| "public key must be 32 bytes".to_string())?;
        let key = VerifyingKey::from_bytes(&arr).map_err(|e| format!("public key: {e}"))?;
        Ok(Self { key, seen: Mutex::new(HashMap::new()) })
    }

    pub fn verify(
        &self,
        method: &str,
        path: &str,
        time: Option<&str>,
        nonce: Option<&str>,
        sig: Option<&str>,
        body: &[u8],
    ) -> Result<(), &'static str> {
        let (time, nonce, sig) = match (time, nonce, sig) {
            (Some(t), Some(n), Some(s)) => (t, n, s),
            _ => return Err("missing signature headers"),
        };
        let t: i64 = time.parse().map_err(|_| "bad time")?;
        let now = now_secs();
        if (now - t).abs() > MAX_SKEW_SECS {
            return Err("time skew");
        }
        if nonce.len() != 32 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("bad nonce");
        }
        let raw = B64.decode(sig).map_err(|_| "bad signature encoding")?;
        let arr: [u8; 64] = raw.try_into().map_err(|_| "bad signature length")?;
        let signature = Signature::from_bytes(&arr);
        self.key
            .verify(&canonical(method, path, t, nonce, body), &signature)
            .map_err(|_| "signature mismatch")?;

        // 再送の拒否 (署名が正しいと分かってから記録する)
        let mut seen = self.seen.lock().unwrap();
        seen.retain(|_, ts| now - *ts <= MAX_SKEW_SECS * 2);
        if seen.contains_key(nonce) {
            return Err("replayed");
        }
        seen.insert(nonce.to_string(), t);
        Ok(())
    }
}
