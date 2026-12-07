// tunnel-client は OpenSpoke の spoke -> hub reverse tunnel の spoke 側実装。
//
// - hub.example.com に gRPC で接続し、 Tunnel.Connect(stream) を張る
// - hub からの HandshakeChallenge に対して SPOKE_ID + TOKEN で応答する
// - hub からの OpenStream で TARGETS の該当 host:port に TCP dial し、
//   両方向の bytes を stream_id 別に forward する
// - 接続断は指数バックオフで自動再接続する
//
// Phase 1: pre-shared token 認証。
// Phase 3: Ed25519 署名 (nonce ‖ spoke_id ‖ issued_at) に差し替え。
//
// Rust 版 (旧 Go 実装 main.go の直接移植)。
// ワイヤプロトコル・環境変数・ログ形式は Go 版と同一。

use std::collections::HashMap;
use std::env;
use std::error::Error;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, Mutex, RwLock};
use tokio::time::{sleep, timeout};
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{ClientTlsConfig, Endpoint};

pub mod tunnelpb {
    tonic::include_proto!("openspoke.tunnel.v1");
}

use tunnelpb::{
    client_frame, server_frame, tunnel_client::TunnelClient, ClientFrame, CloseStream, Data,
    HandshakeResponse, HttpRequest as PbHttpRequest, HttpResponse as PbHttpResponse, Pong,
};

const CLIENT_VERSION: &str = "tc-rust/0.1.0";

// hub.example.com は Cloudflare を経由しており、 gRPC ストリーム上にデータが
// 流れないと接続から約 125 秒で切られる (2026-10-02 実測: 14 回連続で 125 秒)。
// HTTP/2 の PING (keep_alive) は Cloudflare の手前で折り返されるので効かない。
// そこでアプリ層の Pong (stream_id 0) をこの間隔で送る。 tunnel-server は
// Pong を受けても何もしない (RTT 計測は TODO) ので、 ハブ側の変更は要らない。
const APP_KEEPALIVE: Duration = Duration::from_secs(30);

/// セッションが終わったら keepalive の送信タスクを止める。
struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// ---------------------------------------------------------------------------
// config
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ClientConfig {
    hub_url: String,
    spoke_id: String,
    token: String,
    targets: HashMap<String, String>,
    insecure: bool,
    backoff_min: Duration,
    backoff_max: Duration,
    // KERNEL_PROXY_LISTEN が指定されたときのみ Some。 例: "0.0.0.0:8080"。
    // Phase 2 (アプリケーションスポーク) の HTTP proxy モードで使う。
    kernel_proxy_listen: Option<String>,
}

// HTTP proxy モードの共有状態。
//   - hub_tx: 現行 session の送信口。 session 中は Some、 切断中は None。
//   - pending: 発番済で応答待ちの HttpRequest。 stream_id -> oneshot::Sender。
//   - stream_id_counter: 2^63 以上の空間から順に採番。 hub 側 TCP 由来の
//     低位側 stream_id (1 から順) と衝突しないようにするため。
type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<PbHttpResponse>>>>;

struct SharedProxyState {
    hub_tx: RwLock<Option<mpsc::Sender<ClientFrame>>>,
    pending: PendingMap,
    stream_id_counter: AtomicU64,
}

impl SharedProxyState {
    fn new() -> Self {
        Self {
            hub_tx: RwLock::new(None),
            pending: Arc::new(Mutex::new(HashMap::new())),
            // 2^63 = 9223372036854775808。 ここから順に採番して u64::MAX まで使う。
            stream_id_counter: AtomicU64::new(1u64 << 63),
        }
    }

    fn next_stream_id(&self) -> u64 {
        self.stream_id_counter.fetch_add(1, Ordering::SeqCst)
    }

    // session 開始時に呼ぶ。 新しい hub_tx を書き込む。
    async fn attach_hub(&self, tx: mpsc::Sender<ClientFrame>) {
        *self.hub_tx.write().await = Some(tx);
    }

    // session 終了時に呼ぶ。 hub_tx を落とし、 pending を全件 503 で解放する。
    // これで HTTP request 側は待たされずに 503 を得て終わる (30 秒 backoff の間
    // まで無駄に oneshot を保持しない)。
    async fn detach_hub_and_flush(&self) {
        *self.hub_tx.write().await = None;
        let mut map = self.pending.lock().await;
        let drained: Vec<(u64, oneshot::Sender<PbHttpResponse>)> = map.drain().collect();
        drop(map);
        for (_sid, tx) in drained {
            let _ = tx.send(PbHttpResponse {
                status: 503,
                headers: HashMap::new(),
                body: b"tunnel session ended".to_vec(),
            });
        }
    }
}

fn load_config() -> Result<ClientConfig, String> {
    let hub_url = env::var("HUB_URL").unwrap_or_default();
    let spoke_id = env::var("SPOKE_ID").unwrap_or_default();
    let token = env::var("TUNNEL_TOKEN").unwrap_or_default();
    let target_single = env::var("TARGET").unwrap_or_default();
    let targets_raw = env::var("TARGETS").unwrap_or_default();
    let insecure = env::var("TUNNEL_INSECURE")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let kernel_proxy_listen = env::var("KERNEL_PROXY_LISTEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut targets: HashMap<String, String> = HashMap::new();
    // TARGETS 形式:
    //   "default=mcp-company1.rag-spoke.svc.cluster.local:8000,\
    //    apiserver=kubernetes.default.svc:443"
    // 空文字も許容 (旧 TARGET のみでも動く)。
    let raw = targets_raw.trim();
    if !raw.is_empty() {
        for entry in raw.split(',') {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let eq = match entry.find('=') {
                Some(i) => i,
                None => {
                    return Err(format!(
                        "bad TARGETS entry (expected name=host:port): {:?}",
                        entry
                    ))
                }
            };
            let name = entry[..eq].trim().to_string();
            let host_port = entry[eq + 1..].trim().to_string();
            if name.is_empty() || host_port.is_empty() {
                return Err(format!(
                    "empty name or host:port in TARGETS entry: {:?}",
                    entry
                ));
            }
            targets.insert(name, host_port);
        }
    }
    // 旧 TARGET env を "default" にマップ (TARGETS で default が指定されて
    // いれば TARGETS が優先)。
    if !target_single.is_empty() {
        targets
            .entry("default".to_string())
            .or_insert(target_single);
    }

    if hub_url.is_empty() || spoke_id.is_empty() || token.is_empty() {
        return Err("HUB_URL / SPOKE_ID / TUNNEL_TOKEN are required".to_string());
    }
    // SPOKE_ID が "app-" 接頭辞のアプリケーションスポーク (Phase 1) は
    // TCP tunnel を張らないので TARGET / TARGETS 不要。
    // それ以外のクラスタスポークは従来通り 1 個以上必須。
    if targets.is_empty() && !spoke_id.starts_with("app-") {
        return Err("TARGET or TARGETS is required".to_string());
    }

    Ok(ClientConfig {
        hub_url,
        spoke_id,
        token,
        targets,
        insecure,
        backoff_min: Duration::from_secs(1),
        backoff_max: Duration::from_secs(30),
        kernel_proxy_listen,
    })
}

fn client_http_request(sid: u64, req: PbHttpRequest) -> ClientFrame {
    ClientFrame {
        stream_id: sid,
        kind: Some(client_frame::Kind::HttpRequest(req)),
    }
}

// ---------------------------------------------------------------------------
// フレーム構築ヘルパー
// ---------------------------------------------------------------------------

type StreamMap = Arc<Mutex<HashMap<u64, mpsc::Sender<Vec<u8>>>>>;

fn client_close(sid: u64, half: bool, reason: impl Into<String>) -> ClientFrame {
    ClientFrame {
        stream_id: sid,
        kind: Some(client_frame::Kind::Close(CloseStream {
            half,
            reason: reason.into(),
        })),
    }
}

fn client_data(sid: u64, payload: Vec<u8>) -> ClientFrame {
    ClientFrame {
        stream_id: sid,
        kind: Some(client_frame::Kind::Data(Data { payload })),
    }
}

fn client_handshake(spoke_id: &str, token: &str) -> ClientFrame {
    ClientFrame {
        stream_id: 0,
        kind: Some(client_frame::Kind::Handshake(HandshakeResponse {
            spoke_id: spoke_id.to_string(),
            // Phase 1: signature = pre-shared token bytes
            // Phase 3: signature = Ed25519(nonce || spoke_id || issued_at)
            signature: token.as_bytes().to_vec(),
            tunnel_client_ver: CLIENT_VERSION.to_string(),
        })),
    }
}

fn client_pong(sent_at: i64) -> ClientFrame {
    ClientFrame {
        stream_id: 0,
        kind: Some(client_frame::Kind::Pong(Pong { sent_at })),
    }
}

// ---------------------------------------------------------------------------
// per-stream pump: hub <-> target TCP の両方向転送
// ---------------------------------------------------------------------------

async fn run_stream(
    sid: u64,
    target_name: String,
    target: String,
    hub_tx: mpsc::Sender<ClientFrame>,
    mut inbound: mpsc::Receiver<Vec<u8>>,
    streams: StreamMap,
) {
    tracing::info!(sid, target_name = %target_name, target = %target, "open dial start");
    let conn = match timeout(Duration::from_secs(5), TcpStream::connect(&target)).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => {
            tracing::warn!(sid, target = %target, err = %e, "dial target failed");
            let _ = hub_tx.send(client_close(sid, false, e.to_string())).await;
            streams.lock().await.remove(&sid);
            return;
        }
        Err(_) => {
            tracing::warn!(sid, target = %target, "dial target failed (timeout)");
            let _ = hub_tx
                .send(client_close(sid, false, "dial timeout"))
                .await;
            streams.lock().await.remove(&sid);
            return;
        }
    };
    let local = conn
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| "?".to_string());
    tracing::info!(sid, local = %local, "open dial ok");

    let (mut rd, mut wr) = conn.into_split();
    let mut buf = vec![0u8; 32 * 1024];

    loop {
        tokio::select! {
            // TCP -> hub
            n = rd.read(&mut buf) => {
                match n {
                    Ok(0) => {
                        tracing::info!(sid, "pump read err: eof");
                        let _ = hub_tx.send(client_close(sid, true, "eof")).await;
                        break;
                    }
                    Ok(n) => {
                        tracing::info!(sid, n, "pump read");
                        let payload = buf[..n].to_vec();
                        if hub_tx.send(client_data(sid, payload)).await.is_err() {
                            tracing::warn!(sid, "send data failed (hub_tx closed)");
                            break;
                        }
                    }
                    Err(e) => {
                        tracing::info!(sid, err = %e, "pump read err");
                        let _ = hub_tx.send(client_close(sid, true, "eof")).await;
                        break;
                    }
                }
            }
            // hub -> TCP
            payload = inbound.recv() => {
                match payload {
                    Some(p) => {
                        if let Err(e) = wr.write_all(&p).await {
                            tracing::warn!(sid, err = %e, "write to target failed");
                            break;
                        }
                    }
                    None => {
                        // hub から close を受けて map から削除された。
                        // 静かに TCP を落として終わる (Go 版と同じ)。
                        break;
                    }
                }
            }
        }
    }

    tracing::info!(sid, "pump end");
    streams.lock().await.remove(&sid);
    // rd / wr はここで drop され、 TCP FIN が送られる。
}

// ---------------------------------------------------------------------------
// HTTP proxy モード (Phase 2、 KERNEL_PROXY_LISTEN が指定されたときのみ起動)
// ---------------------------------------------------------------------------

async fn handle_http_proxy(
    axum::extract::State(shared): axum::extract::State<Arc<SharedProxyState>>,
    req: axum::extract::Request,
) -> axum::response::Response {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    let method = req.method().to_string();
    let path_and_query = req
        .uri()
        .path_and_query()
        .map(|pq| pq.to_string())
        .unwrap_or_else(|| req.uri().path().to_string());

    // ヘッダーの写し: proto の map<string,string> に入るのは UTF-8 のみ。
    // 非 ASCII value はスキップ (実用上は Content-Type / Accept 等だけで充分)。
    let mut headers: HashMap<String, String> = HashMap::new();
    for (name, value) in req.headers().iter() {
        if let Ok(v) = value.to_str() {
            headers.insert(name.to_string(), v.to_string());
        }
    }

    // body は 32 MiB 上限 (アプリケーションのファイルアップロードは自分の S3 直接で
    // ここを通さないので、 orchestrator/triage 等の JSON ペイロードに十分)。
    let body_bytes = match axum::body::to_bytes(req.into_body(), 32 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(err = %e, "failed to read request body");
            return (StatusCode::BAD_REQUEST, format!("body read failed: {e}")).into_response();
        }
    };
    let body = body_bytes.to_vec();

    // 現在有効な hub_tx を取得。 session 切断中なら 503 。
    let hub_tx_opt = shared.hub_tx.read().await.clone();
    let hub_tx = match hub_tx_opt {
        Some(t) => t,
        None => {
            return (StatusCode::SERVICE_UNAVAILABLE, "tunnel not connected").into_response();
        }
    };

    // stream_id を 2^63 以上で採番。 hub 側 TCP の sid (1 から順) と衝突しない。
    let sid = shared.next_stream_id();

    // oneshot channel を pending map に登録してから送信する。
    let (resp_tx, resp_rx) = oneshot::channel::<PbHttpResponse>();
    shared.pending.lock().await.insert(sid, resp_tx);

    let http_req = PbHttpRequest {
        method: method.clone(),
        path: path_and_query.clone(),
        headers,
        body,
    };
    tracing::info!(sid, method = %method, path = %path_and_query, "send http_request");

    if hub_tx.send(client_http_request(sid, http_req)).await.is_err() {
        shared.pending.lock().await.remove(&sid);
        return (StatusCode::SERVICE_UNAVAILABLE, "tunnel send failed").into_response();
    }

    // 応答待ち。 60 秒 timeout は tunnel-server 側の reqwest client (300 秒) より短いが、
    // 実用上の orchestrator/triage は数秒、 embedding も 30 秒以内なので十分。
    let pb_resp = match timeout(Duration::from_secs(60), resp_rx).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => {
            // detach_hub_and_flush で sender が使われた後、 ここには来ないはず。
            // 一応の safety net。
            return (StatusCode::BAD_GATEWAY, "response channel closed").into_response();
        }
        Err(_) => {
            shared.pending.lock().await.remove(&sid);
            return (StatusCode::GATEWAY_TIMEOUT, "hub response timeout").into_response();
        }
    };

    let status = axum::http::StatusCode::from_u16(pb_resp.status as u16)
        .unwrap_or(StatusCode::BAD_GATEWAY);
    let mut builder = axum::http::Response::builder().status(status);
    for (name, value) in &pb_resp.headers {
        if let (Ok(n), Ok(v)) = (
            axum::http::HeaderName::try_from(name.as_str()),
            axum::http::HeaderValue::try_from(value.as_str()),
        ) {
            builder = builder.header(n, v);
        }
    }
    builder
        .body(axum::body::Body::from(pb_resp.body))
        .unwrap_or_else(|e| {
            tracing::warn!(err = %e, "failed to build response");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("build failed: {e}"),
            )
                .into_response()
        })
}

async fn run_http_proxy(
    listen: String,
    shared: Arc<SharedProxyState>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    use axum::routing::any;
    use axum::Router;

    let app: Router = Router::new()
        .fallback(any(handle_http_proxy))
        .with_state(shared);

    let listener = tokio::net::TcpListener::bind(&listen).await?;
    tracing::info!(listen = %listen, "kernel-proxy HTTP server listening");
    axum::serve(listener, app).await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// session (1 gRPC ストリーム分)
// ---------------------------------------------------------------------------

async fn run_session(
    cfg: &ClientConfig,
    shared: &Arc<SharedProxyState>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    // session の実体は run_session_impl。 wrapper 側で detach_hub_and_flush を
    // 必ず呼ぶことで、 ? で早期 return しても pending マップが残らない。
    let result = run_session_impl(cfg, shared).await;
    shared.detach_hub_and_flush().await;
    result
}

async fn run_session_impl(
    cfg: &ClientConfig,
    shared: &Arc<SharedProxyState>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let scheme = if cfg.insecure { "http" } else { "https" };
    let uri_string = format!("{}://{}", scheme, cfg.hub_url);

    // Go 版と同じ設定:
    //   InitialWindowSize     = 4 MiB (stream)
    //   InitialConnWindowSize = 16 MiB (connection)
    //   Keepalive: Time=30s, Timeout=20s, PermitWithoutStream=true
    let mut endpoint = Endpoint::from_shared(uri_string.clone())?
        .initial_stream_window_size(4 * 1024 * 1024)
        .initial_connection_window_size(16 * 1024 * 1024)
        .keep_alive_while_idle(true)
        .http2_keep_alive_interval(Duration::from_secs(30))
        .keep_alive_timeout(Duration::from_secs(20));

    if !cfg.insecure {
        // hub.example.com:443 の TLS は Cloudflare Edge が終端する。
        // 標準的な TLS (rustls + webpki-roots) で接続すればよい。
        let host = cfg
            .hub_url
            .rsplit_once(':')
            .map(|(h, _)| h.to_string())
            .unwrap_or_else(|| cfg.hub_url.clone());
        let tls = ClientTlsConfig::new()
            .with_webpki_roots()
            .domain_name(host);
        endpoint = endpoint.tls_config(tls)?;
    }

    let channel = endpoint.connect().await?;
    let mut client = TunnelClient::new(channel);

    // outbound: mpsc::Receiver を Stream に変換して gRPC 送信に渡す。
    // すべての送信タスクは hub_tx.send(frame).await を経由するため、
    // Go 版の sendMu 相当の排他は不要。
    let (hub_tx, hub_rx) = mpsc::channel::<ClientFrame>(256);
    let outbound = ReceiverStream::new(hub_rx);

    let mut inbound = client.connect(outbound).await?.into_inner();

    // HTTP proxy モードに hub_tx を提供する。 handshake は challenge 受信後に
    // 内部で送るので、 attach タイミングはここで問題ない。 必ず対になる
    // detach_hub_and_flush() は wrapper の run_session 側で実行される。
    shared.attach_hub(hub_tx.clone()).await;

    let target_names: Vec<&String> = cfg.targets.keys().collect();
    tracing::info!(
        hub = %cfg.hub_url,
        spoke_id = %cfg.spoke_id,
        targets = ?target_names,
        ver = CLIENT_VERSION,
        "tunnel-client connected"
    );

    let streams: StreamMap = Arc::new(Mutex::new(HashMap::new()));
    let mut keepalive: Option<AbortOnDrop> = None;

    while let Some(frame) = inbound.message().await? {
        let sid = frame.stream_id;
        match frame.kind {
            Some(server_frame::Kind::Challenge(_)) => {
                tracing::info!(sid, "recv challenge");
                if hub_tx
                    .send(client_handshake(&cfg.spoke_id, &cfg.token))
                    .await
                    .is_err()
                {
                    return Err("failed to send handshake (hub_tx closed)".into());
                }
                if keepalive.is_none() {
                    let ka_tx = hub_tx.clone();
                    keepalive = Some(AbortOnDrop(tokio::spawn(async move {
                        let mut tick = tokio::time::interval(APP_KEEPALIVE);
                        tick.tick().await; // 最初の 1 回は即時に返るので捨てる
                        loop {
                            tick.tick().await;
                            let now = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_millis() as i64)
                                .unwrap_or(0);
                            if ka_tx.send(client_pong(now)).await.is_err() {
                                break;
                            }
                        }
                    })));
                    tracing::info!(interval_sec = APP_KEEPALIVE.as_secs(), "app keepalive started");
                }
            }
            Some(server_frame::Kind::Open(open)) => {
                tracing::info!(sid, target = %open.target, "recv open");
                let name = if open.target.is_empty() {
                    "default".to_string()
                } else {
                    open.target.clone()
                };
                let target = match cfg.targets.get(&name) {
                    Some(t) => t.clone(),
                    None => {
                        let available: Vec<&String> = cfg.targets.keys().collect();
                        tracing::warn!(
                            sid,
                            target_name = %name,
                            available = ?available,
                            "unknown target from hub"
                        );
                        let _ = hub_tx
                            .send(client_close(
                                sid,
                                false,
                                format!("unknown target {:?}", name),
                            ))
                            .await;
                        continue;
                    }
                };

                // synchronous に streams[sid] を登録してから spawn する。
                // Go 版のコメント通り、 直後の Data frame より先に map に
                // 入れないと 「unknown stream」 で捨てる race がある。
                let (tx, rx) = mpsc::channel::<Vec<u8>>(64);
                streams.lock().await.insert(sid, tx);
                let hub_tx_c = hub_tx.clone();
                let streams_c = streams.clone();
                tokio::spawn(async move {
                    run_stream(sid, name, target, hub_tx_c, rx, streams_c).await;
                });
            }
            Some(server_frame::Kind::Data(d)) => {
                let n = d.payload.len();
                let tx_opt = {
                    let map = streams.lock().await;
                    map.get(&sid).cloned()
                };
                if let Some(tx) = tx_opt {
                    tracing::info!(sid, n, "recv data");
                    if tx.send(d.payload).await.is_err() {
                        tracing::warn!(sid, "deliver to stream failed");
                    }
                } else {
                    tracing::warn!(sid, n, "recv data for unknown stream");
                }
            }
            Some(server_frame::Kind::Close(_)) => {
                tracing::info!(sid, "recv close");
                // map から抜くと per-stream pump の inbound.recv() が None
                // を返し、 pump は自身の後片付けをして終わる。
                streams.lock().await.remove(&sid);
            }
            Some(server_frame::Kind::Ping(p)) => {
                let _ = hub_tx.send(client_pong(p.sent_at)).await;
            }
            Some(server_frame::Kind::HttpResponse(r)) => {
                // Phase 2: pending map から oneshot::Sender を取り出して応答を配信。
                let tx_opt = shared.pending.lock().await.remove(&sid);
                if let Some(tx) = tx_opt {
                    let n = r.body.len();
                    tracing::info!(sid, status = r.status, n, "recv http_response");
                    // receiver が既に drop (timeout など) している場合 send は Err になるが
                    // pending map からは既に取り出しているので追加の後片付けは不要。
                    let _ = tx.send(r);
                } else {
                    tracing::warn!(sid, status = r.status, "recv http_response for unknown stream_id");
                }
            }
            None => {
                tracing::warn!(sid, "recv frame with no kind");
            }
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// main: 指数バックオフつきの再接続ループ
// ---------------------------------------------------------------------------

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .json()
        .with_current_span(false)
        .with_span_list(false)
        .init();
}

#[tokio::main]
async fn main() {
    init_tracing();

    let cfg = match load_config() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(err = %e, "config");
            std::process::exit(1);
        }
    };

    let shared = Arc::new(SharedProxyState::new());

    // KERNEL_PROXY_LISTEN が指定されていれば HTTP server をバックグラウンドで起動。
    // 未指定なら従来通り接続維持のみ (Phase 1 動作と同じ)。
    if let Some(listen) = cfg.kernel_proxy_listen.clone() {
        let shared_c = shared.clone();
        let listen_c = listen.clone();
        tokio::spawn(async move {
            if let Err(e) = run_http_proxy(listen_c.clone(), shared_c).await {
                tracing::error!(err = %e, listen = %listen_c, "kernel-proxy HTTP server exited");
            }
        });
        tracing::info!(listen = %listen, "kernel-proxy mode enabled");
    }

    let mut backoff = cfg.backoff_min;
    loop {
        let session_started = std::time::Instant::now();
        match run_session(&cfg, &shared).await {
            Ok(()) => {
                tracing::info!("session ended cleanly");
                backoff = cfg.backoff_min;
            }
            Err(e) => {
                // 接続できてしばらく動いたあとの切断 (Cloudflare Tunnel の無通信切断など、
                // 約 2 分ごとに起きる) では待ち時間を最小に戻す。 以前は一度 30 秒に達すると
                // 戻らず、 切断のたびに 30 秒間 "tunnel not connected" (503) になっていた。
                // 待ち時間を倍々に伸ばすのは、 接続直後の失敗が続くときだけにする。
                if session_started.elapsed() >= Duration::from_secs(10) {
                    backoff = cfg.backoff_min;
                }
                tracing::warn!(err = %e, backoff_sec = backoff.as_secs(), "session error");
                sleep(backoff).await;
                backoff = std::cmp::min(cfg.backoff_max, backoff * 2);
            }
        }
    }
}
