//! secret-share: OpenSpoke の秘密分散サービス
//!
//! 値をシャミアの秘密分散 (既定 3 個中 2 個で復元) で断片に分け、
//! 別々のクラスターに 1 つずつ預ける。どの 1 か所が丸ごと読まれても、
//! そこからは元の値は戻らない。暗号化はしないので、管理すべき暗号鍵は無い。
//! 用途は限らない: トークン、パスワード、個人情報、鍵、設定など何でも入る。
//!
//! 1 つのバイナリで 2 つの役を持つ (環境変数 MODE で切り替え):
//!
//!   MODE=front   窓口役 (ハブ)。呼び出し元の確認・認可・分割・復元・監査。
//!                断片の 1 つ目は自分で保管する。
//!     LISTEN            既定 0.0.0.0:8800
//!     DATA_DIR          既定 /data      (断片の保管ファイルと署名鍵)
//!     HOLDERS           保管役の URL をカンマ区切り (例: http://tunnel-server.mcp.svc.cluster.local:10031)
//!     THRESHOLD         復元に要る断片の数。既定 2
//!     REMOTE_TIMEOUT_MS 保管役 1 件あたりの待ち時間。既定 3000
//!     MAX_SECRET_BYTES  値の上限。既定 1048576
//!     POLICY_FILE       認可規則。既定 /config/policy.json (書式は auth.rs)
//!     K8S_API           既定 https://kubernetes.default.svc
//!     SELF_NAME         点検画面での窓口役自身の表示名。既定 rag
//!     HOLDER_NAMES      保管役の表示名を HOLDERS と同じ順にカンマ区切り (例: rke2,rancher)
//!
//!   MODE=holder  保管役 (スポーク)。窓口役の署名付きの依頼だけ受け付ける。
//!     LISTEN            既定 0.0.0.0:8700
//!     DATA_DIR          既定 /data
//!     FRONT_PUBLIC_KEY  窓口役の公開鍵 (base64)。窓口役の GET /v1/public-key で得る。秘密ではない
//!
//! 呼び出し方 (クラスター内の Pod から):
//!
//!   TOKEN=$(cat /var/run/secrets/kubernetes.io/serviceaccount/token)
//!   curl -X PUT  -H "Authorization: Bearer $TOKEN" --data-binary @value \
//!        http://secret-share.secret-share.svc:8800/v1/secrets/<用途>/<名前>
//!   curl         -H "Authorization: Bearer $TOKEN" \
//!        http://secret-share.secret-share.svc:8800/v1/secrets/<用途>/<名前>
//!   curl -X DELETE -H "Authorization: Bearer $TOKEN" \
//!        http://secret-share.secret-share.svc:8800/v1/secrets/<用途>/<名前>

mod auth;
mod front;
mod holder;
mod shamir;
mod sign;
mod store;

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use rand::RngCore;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn fail(msg: impl std::fmt::Display) -> ! {
    tracing::error!("{msg}");
    std::process::exit(1)
}

/// 署名鍵 (32 バイトの種) を読む。無ければ作って 0600 で保存する。
/// 失っても断片は残る: 作り直して保管役の公開鍵を差し替えればよい。
fn load_or_create_seed(path: &Path) -> Result<[u8; 32], String> {
    if path.exists() {
        let s = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let raw = B64.decode(s.trim()).map_err(|e| e.to_string())?;
        return raw.try_into().map_err(|_| "signing key must be 32 bytes".to_string());
    }
    let mut seed = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut seed);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| e.to_string())?;
    f.write_all(B64.encode(seed).as_bytes()).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    tracing::info!("signing key created");
    Ok(seed)
}

async fn shutdown_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("signal handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {},
        _ = term.recv() => {},
    }
}

async fn serve(listen: &str, app: axum::Router) {
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .unwrap_or_else(|e| fail(format!("bind {listen}: {e}")));
    tracing::info!(listen = listen, "listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .unwrap_or_else(|e| fail(format!("serve: {e}")));
}

async fn run_holder() {
    let data = PathBuf::from(env_or("DATA_DIR", "/data"));
    let listen = env_or("LISTEN", "0.0.0.0:8700");
    let pk = std::env::var("FRONT_PUBLIC_KEY").unwrap_or_else(|_| fail("FRONT_PUBLIC_KEY is required"));
    let verifier = sign::RequestVerifier::from_b64(&pk).unwrap_or_else(|e| fail(e));
    let store = store::ShareStore::open(&data.join("shares.redb")).unwrap_or_else(|e| fail(e));
    let h = Arc::new(holder::Holder { store, verifier });
    let app = holder::router(h).layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024));
    serve(&listen, app).await;
}

async fn run_front() {
    let data = PathBuf::from(env_or("DATA_DIR", "/data"));
    let listen = env_or("LISTEN", "0.0.0.0:8800");
    let remotes: Vec<String> = env_or("HOLDERS", "")
        .split(',')
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let k: u8 = env_or("THRESHOLD", "2").parse().unwrap_or_else(|_| fail("THRESHOLD must be a number"));
    let n = 1 + remotes.len();
    if k < 2 || n < k as usize || n > 254 {
        fail(format!("need 2 <= THRESHOLD <= holders (THRESHOLD={k}, holders incl. self={n})"));
    }
    let timeout = Duration::from_millis(
        env_or("REMOTE_TIMEOUT_MS", "3000").parse().unwrap_or_else(|_| fail("bad REMOTE_TIMEOUT_MS")),
    );
    let max_bytes: usize = env_or("MAX_SECRET_BYTES", "1048576")
        .parse()
        .unwrap_or_else(|_| fail("bad MAX_SECRET_BYTES"));

    let seed = load_or_create_seed(&data.join("front.key")).unwrap_or_else(|e| fail(e));
    let signer = sign::RequestSigner::new(seed);
    tracing::info!(public_key = %signer.public_key_b64(), holders = n, threshold = k, "front ready");

    let local = store::ShareStore::open(&data.join("shares.redb")).unwrap_or_else(|e| fail(e));
    let http = reqwest::Client::builder()
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .build()
        .unwrap_or_else(|e| fail(e));
    let oidc_path = PathBuf::from(env_or(
        "TRUSTED_ISSUERS_FILE",
        "/config/trusted-issuers.json",
    ));
    let oidc = auth::OidcVerifier::load(&oidc_path)
        .await
        .unwrap_or_else(|e| fail(format!("OIDC verifier load: {e}")))
        .map(Arc::new);
    let authn = auth::Authn::new(env_or("K8S_API", "https://kubernetes.default.svc"), oidc)
        .unwrap_or_else(|e| fail(e));
    let policy = auth::PolicyHolder::load(PathBuf::from(env_or("POLICY_FILE", "/config/policy.json")));

    let given: Vec<String> = env_or("HOLDER_NAMES", "")
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let mut holder_names = vec![env_or("SELF_NAME", "rag")];
    for i in 0..remotes.len() {
        holder_names.push(given.get(i).cloned().unwrap_or_else(|| format!("holder{}", i + 2)));
    }

    let f = Arc::new(front::Front {
        local,
        remotes,
        holder_names,
        k,
        signer,
        http,
        timeout,
        max_bytes,
        authn,
        policy,
    });
    serve(&listen, front::router(f)).await;
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    match env_or("MODE", "").as_str() {
        "front" => run_front().await,
        "holder" => run_holder().await,
        other => fail(format!("MODE must be front or holder (got {other:?})")),
    }
}
