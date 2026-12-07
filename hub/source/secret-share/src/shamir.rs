//! GF(2^8) 上のシャミアの秘密分散 (標準ライブラリのみ)。
//!
//! - 体の既約多項式は AES と同じ x^8 + x^4 + x^3 + x + 1 (0x11b)
//! - 1 バイトごとに k-1 次の多項式を作り、x = 1..=n で評価した値を断片にする
//! - 断片 1 つの長さは元の値と同じ
//! - k 未満の断片からは元の値について何の情報も得られない (情報理論的安全)

use std::sync::OnceLock;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    BadParams(&'static str),
    BadShares(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::BadParams(m) => write!(f, "bad params: {m}"),
            Error::BadShares(m) => write!(f, "bad shares: {m}"),
        }
    }
}

impl std::error::Error for Error {}

struct Tables {
    exp: [u8; 512],
    log: [u8; 256],
}

fn mul_slow(mut a: u8, mut b: u8) -> u8 {
    let mut p = 0u8;
    while b != 0 {
        if b & 1 != 0 {
            p ^= a;
        }
        let hi = a & 0x80;
        a <<= 1;
        if hi != 0 {
            a ^= 0x1b;
        }
        b >>= 1;
    }
    p
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut x: u8 = 1;
        for i in 0..255 {
            exp[i] = x;
            log[x as usize] = i as u8;
            x = mul_slow(x, 3); // 3 は 0x11b の原始元
        }
        for i in 255..512 {
            exp[i] = exp[i - 255];
        }
        Tables { exp, log }
    })
}

#[inline]
fn mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    let t = tables();
    t.exp[t.log[a as usize] as usize + t.log[b as usize] as usize]
}

#[inline]
fn div(a: u8, b: u8) -> u8 {
    debug_assert!(b != 0);
    if a == 0 {
        return 0;
    }
    let t = tables();
    t.exp[t.log[a as usize] as usize + 255 - t.log[b as usize] as usize]
}

/// 秘密を n 個の断片に分ける。k 個あれば元に戻せる。
/// 戻り値の i 番目は x = i+1 の断片。
/// `fill_random` は暗号論的に安全な乱数で引数を埋める関数。
pub fn split(
    secret: &[u8],
    n: u8,
    k: u8,
    fill_random: &mut dyn FnMut(&mut [u8]),
) -> Result<Vec<Vec<u8>>, Error> {
    if k < 2 {
        return Err(Error::BadParams("k must be >= 2"));
    }
    if n < k {
        return Err(Error::BadParams("n must be >= k"));
    }
    if n == 255 {
        return Err(Error::BadParams("n must be <= 254"));
    }
    let len = secret.len();
    let deg = (k - 1) as usize;
    // 係数 a_1..a_{k-1} を一度に乱数で作る。 rnd[c*len + j] がバイト j の a_{c+1}
    let mut rnd = vec![0u8; deg * len];
    fill_random(&mut rnd);

    let mut shares = vec![vec![0u8; len]; n as usize];
    for (i, share) in shares.iter_mut().enumerate() {
        let x = (i + 1) as u8;
        for j in 0..len {
            // ホーナー法: p(x) = s + a1 x + ... + a_{k-1} x^{k-1}
            let mut acc = 0u8;
            for c in (0..deg).rev() {
                acc = mul(acc, x) ^ rnd[c * len + j];
            }
            share[j] = mul(acc, x) ^ secret[j];
        }
    }
    // 係数を消す
    for b in rnd.iter_mut() {
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    Ok(shares)
}

/// k 個以上の断片 (x, y) から元の値を戻す (x = 0 でのラグランジュ補間)。
pub fn combine(points: &[(u8, &[u8])]) -> Result<Vec<u8>, Error> {
    if points.is_empty() {
        return Err(Error::BadShares("no shares"));
    }
    let len = points[0].1.len();
    for (i, (xi, yi)) in points.iter().enumerate() {
        if *xi == 0 {
            return Err(Error::BadShares("x must not be 0"));
        }
        if yi.len() != len {
            return Err(Error::BadShares("length mismatch"));
        }
        for (xj, _) in &points[..i] {
            if xi == xj {
                return Err(Error::BadShares("duplicate x"));
            }
        }
    }
    // 基底係数 l_i = Π_{j≠i} x_j / (x_j - x_i)   (GF(2^8) では引き算 = XOR)
    let mut out = vec![0u8; len];
    for (i, (xi, yi)) in points.iter().enumerate() {
        let mut l = 1u8;
        for (j, (xj, _)) in points.iter().enumerate() {
            if i != j {
                l = mul(l, div(*xj, *xj ^ *xi));
            }
        }
        for b in 0..len {
            out[b] ^= mul(yi[b], l);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct XorShift(u64);
    impl XorShift {
        fn fill(&mut self, buf: &mut [u8]) {
            for b in buf.iter_mut() {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                *b = self.0 as u8;
            }
        }
    }

    #[test]
    fn field_inverse() {
        for a in 1..=255u8 {
            assert_eq!(mul(a, div(1, a)), 1, "a={a}");
            for b in 1..=255u8 {
                assert_eq!(mul(a, b), mul_slow(a, b));
            }
        }
    }

    #[test]
    fn roundtrip_every_subset() {
        let mut rng = XorShift(0x9e3779b97f4a7c15);
        let secret = "ghp_例のトークン🔑 personal data: 山田太郎 / 090-0000-0000".as_bytes();
        for (n, k) in [(3u8, 2u8), (3, 3), (5, 3), (7, 4)] {
            let shares = split(secret, n, k, &mut |b| rng.fill(b)).unwrap();
            assert_eq!(shares.len(), n as usize);
            // すべての k 個の組み合わせで戻ること
            let idx: Vec<usize> = (0..n as usize).collect();
            let mut combos = vec![];
            fn choose(
                idx: &[usize],
                k: usize,
                start: usize,
                cur: &mut Vec<usize>,
                out: &mut Vec<Vec<usize>>,
            ) {
                if cur.len() == k {
                    out.push(cur.clone());
                    return;
                }
                for i in start..idx.len() {
                    cur.push(idx[i]);
                    choose(idx, k, i + 1, cur, out);
                    cur.pop();
                }
            }
            choose(&idx, k as usize, 0, &mut vec![], &mut combos);
            for c in combos {
                let pts: Vec<(u8, &[u8])> =
                    c.iter().map(|&i| ((i + 1) as u8, shares[i].as_slice())).collect();
                assert_eq!(combine(&pts).unwrap(), secret);
            }
            // k 個より多くても戻る
            let all: Vec<(u8, &[u8])> = shares
                .iter()
                .enumerate()
                .map(|(i, s)| ((i + 1) as u8, s.as_slice()))
                .collect();
            assert_eq!(combine(&all).unwrap(), secret);
        }
    }

    #[test]
    fn too_few_shares_do_not_reveal() {
        // k-1 個で補間した値は元の値と一致しない (2-of-3 で 1 個なら断片そのもの)
        let mut rng = XorShift(42);
        let secret = vec![0x41u8; 64];
        let shares = split(&secret, 3, 2, &mut |b| rng.fill(b)).unwrap();
        for s in &shares {
            assert_ne!(s, &secret);
        }
    }

    #[test]
    fn empty_and_errors() {
        let mut rng = XorShift(7);
        let shares = split(b"", 3, 2, &mut |b| rng.fill(b)).unwrap();
        assert!(shares.iter().all(|s| s.is_empty()));
        assert_eq!(
            combine(&[(1, &shares[0]), (2, &shares[1])]).unwrap(),
            Vec::<u8>::new()
        );
        assert!(split(b"x", 1, 2, &mut |b| rng.fill(b)).is_err());
        assert!(split(b"x", 3, 1, &mut |b| rng.fill(b)).is_err());
        assert!(combine(&[(1, b"a"), (1, b"b")]).is_err());
        assert!(combine(&[(0, b"a")]).is_err());
        assert!(combine(&[(1, b"a"), (2, b"bc")]).is_err());
    }
}
