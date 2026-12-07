// tunnel-server: OpenSpoke の spoke -> hub reverse tunnel の hub 側実装 (Rust)。
//
// 動作:
// - 各 spoke は Tunnel.Connect(stream) で gRPC bidi を張る
// - hub 内から `tunnel-server.mcp.svc.cluster.local:<PORT>` に TCP dial すると、
//   その TCP は既存 gRPC bidi を逆流して spoke 側 mcp-company1:8000 に届く
// - Phase 1 は pre-shared token 認証、 per-spoke port は環境変数で静的にマッピング
// - Phase 3 で Ed25519 認証と spoke_clusters lookup に差し替える

use std::collections::HashMap;
use std::env;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::{routing::get, Router};
use prometheus::{
    register_counter_vec_with_registry, register_gauge_vec_with_registry,
    register_gauge_with_registry, CounterVec, Encoder, Gauge, GaugeVec, Registry, TextEncoder,
};
use rand::RngCore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Mutex};
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tonic::transport::Server;
use tonic::{Request, Response, Status, Streaming};

pub mod tunnelpb {
    tonic::include_proto!("openspoke.tunnel.v1");
}

use tunnelpb::{
    client_frame, server_frame,
    tunnel_server::{Tunnel, TunnelServer},
    ClientFrame, CloseStream, Data, HandshakeChallenge, HttpRequest, HttpResponse,
    OpenStream, ServerFrame,
};

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct SpokePortBinding {
    port: u16,
    target: String,
}

/// スポーク種別。 SPOKE_ID の "app-" 接頭辞で自動判定する。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpokeKind {
    /// 既存の Kubernetes クラスタスポーク (spoke-9001 等)。 TCP tunnel。
    Cluster,
    /// アプリケーションスポーク (app-example 等)。 hub kernel への HTTP proxy のみ。
    Application,
}

#[derive(Clone, Debug)]
struct SpokeConfig {
    spoke_id: String,
    kind: SpokeKind,
    ports: Vec<SpokePortBinding>,
    token: String,
}

#[derive(Debug)]
struct ServerConfig {
    grpc_listen: SocketAddr,
    metrics_listen: SocketAddr,
    spokes: HashMap<String, SpokeConfig>,
    /// Phase 1 アプリケーションスポーク用: hub kernel の base URL。
    /// 既定は cluster 内の rag-backend-kernel。
    kernel_url: String,
    /// アプリケーションスポーク HttpRequest の path 許可一覧 (完全一致)。
    /// これ以外の path は 403 で拒否する。
    allowed_paths: std::collections::HashSet<String>,
}

fn env_default(k: &str, d: &str) -> String {
    env::var(k)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| d.to_string())
}

fn parse_listen(s: &str) -> Result<SocketAddr, String> {
    let s = if s.starts_with(':') {
        format!("0.0.0.0{}", s)
    } else {
        s.to_string()
    };
    s.parse()
        .map_err(|e: std::net::AddrParseError| format!("bad listen {}: {}", s, e))
}

fn load_config() -> Result<ServerConfig, String> {
    let grpc_listen = parse_listen(&env_default("TUNNEL_GRPC_LISTEN", ":8080"))?;
    let metrics_listen = parse_listen(&env_default("TUNNEL_METRICS_LISTEN", ":9090"))?;

    // TUNNEL_SPOKES の形式:
    //   旧 (1 spoke = 1 port): "spoke-9002:10001:tokenA"
    //   新 (1 spoke = 複数 port): "spoke-9002:10001@default;10011@apiserver:tokenA"
    //     - `;` で複数 port を区切る
    //     - `port@target` の target は省略可、 省略時は "default"
    //   複数 spoke は `,` で区切る (両形式共通)。
    let raw = env::var("TUNNEL_SPOKES").unwrap_or_default();
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(
            "TUNNEL_SPOKES env is required (format: spoke-id:port[@target][;port[@target]...]:token,...)"
                .to_string(),
        );
    }

    let mut spokes: HashMap<String, SpokeConfig> = HashMap::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        // spoke-id:<port-spec>:token を splitn(3) で分ける
        let parts: Vec<&str> = entry.splitn(3, ':').collect();
        if parts.len() != 3 {
            return Err(format!("bad TUNNEL_SPOKES entry: {}", entry));
        }
        let spoke_id = parts[0].to_string();
        let port_spec = parts[1];
        let token = parts[2].to_string();

        // アプリケーションスポークは SPOKE_ID の "app-" 接頭辞で判定する。
        // 差分 3 で棚上げしていた OpenSearch 接続なしで済ませるための設計。
        let kind = if spoke_id.starts_with("app-") {
            SpokeKind::Application
        } else {
            SpokeKind::Cluster
        };

        let mut bindings: Vec<SpokePortBinding> = Vec::new();
        for pb in port_spec.split(';') {
            let pb = pb.trim();
            if pb.is_empty() {
                continue;
            }
            let (port_str, target) = if let Some(at) = pb.find('@') {
                let t = pb[at + 1..].trim();
                if t.is_empty() {
                    return Err(format!("empty target after '@' in {}", entry));
                }
                (&pb[..at], t)
            } else {
                (pb, "default")
            };
            let port: u16 = port_str
                .parse()
                .map_err(|e| format!("bad port {} in {}: {}", port_str, entry, e))?;
            bindings.push(SpokePortBinding {
                port,
                target: target.to_string(),
            });
        }
        // アプリケーションスポーク (kind=Application) は port 0 個許容。
        // クラスタスポーク (kind=Cluster) は少なくとも 1 個必須。
        if kind == SpokeKind::Cluster && bindings.is_empty() {
            return Err(format!("no ports in {}", entry));
        }

        spokes.insert(
            spoke_id.clone(),
            SpokeConfig {
                spoke_id,
                kind,
                ports: bindings,
                token,
            },
        );
    }

    // Phase 1 アプリケーションスポーク用の hub kernel URL と許可経路一覧。
    let kernel_url = env_default(
        "KERNEL_URL",
        "http://rag-backend-kernel.rag-company1.svc.cluster.local:8000",
    );

    // Phase 1 の許可経路 (7 経路、 完全一致判定)。
    // vectorstore / graph/run / handoff / stream-with-mcp / select-tools は
    // 名前空間分離まで保留。 逐次応答系は Phase 1 対象外。
    let mut allowed_paths: std::collections::HashSet<String> = std::collections::HashSet::new();
    for p in [
        "/core/orchestrator/triage",
        "/core/orchestrator/answer",
        "/core/claude/generate-text",
        "/core/swallow/generate-text",
        "/core/jev/decide",
        "/core/embedding/single",
        "/core/embedding/batch",
        // Phase 3-A: アプリスポーク専用の使い方案内経路。 名前空間は kernel が
        // x-openspoke-spoke-id ヘッダー (tunnel-server が付与) から決める。
        "/core/appspoke/usage-chat",
    ] {
        allowed_paths.insert(p.to_string());
    }
    // 環境変数 TUNNEL_ALLOWED_PATHS でカンマ区切りで上書き可能 (運用調整用)。
    if let Ok(raw) = env::var("TUNNEL_ALLOWED_PATHS") {
        let raw = raw.trim();
        if !raw.is_empty() {
            allowed_paths.clear();
            for p in raw.split(',') {
                let p = p.trim();
                if !p.is_empty() {
                    allowed_paths.insert(p.to_string());
                }
            }
        }
    }

    Ok(ServerConfig {
        grpc_listen,
        metrics_listen,
        spokes,
        kernel_url,
        allowed_paths,
    })
}

// ---------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------

struct Metrics {
    registry: Registry,
    connected: Gauge,
    streams_open: GaugeVec,
    bytes_sent: CounterVec,
    bytes_recv: CounterVec,
    handshake_fail: CounterVec,
    /// Phase 1 アプリケーションスポーク: hub kernel への HTTP proxy 件数
    /// (labels: spoke_id, result = ok / rejected_path / rejected_kind / upstream_err)
    http_requests: CounterVec,
}

impl Metrics {
    fn new() -> Self {
        let registry = Registry::new();
        let connected = register_gauge_with_registry!(
            "openspoke_tunnel_connected_spokes",
            "Number of currently connected spokes.",
            registry
        )
        .expect("register connected");
        let streams_open = register_gauge_vec_with_registry!(
            "openspoke_tunnel_streams_open",
            "Open virtual TCP streams per spoke.",
            &["spoke_id"],
            registry
        )
        .expect("register streams_open");
        let bytes_sent = register_counter_vec_with_registry!(
            "openspoke_tunnel_bytes_sent_total",
            "Bytes sent hub->spoke via tunnel.",
            &["spoke_id"],
            registry
        )
        .expect("register bytes_sent");
        let bytes_recv = register_counter_vec_with_registry!(
            "openspoke_tunnel_bytes_recv_total",
            "Bytes received spoke->hub via tunnel.",
            &["spoke_id"],
            registry
        )
        .expect("register bytes_recv");
        let handshake_fail = register_counter_vec_with_registry!(
            "openspoke_tunnel_handshake_failures_total",
            "Handshake failures.",
            &["reason"],
            registry
        )
        .expect("register handshake_fail");
        let http_requests = register_counter_vec_with_registry!(
            "openspoke_tunnel_http_requests_total",
            "Application spoke HTTP requests proxied to hub kernel (labels: spoke_id, result).",
            &["spoke_id", "result"],
            registry
        )
        .expect("register http_requests");
        Self {
            registry,
            connected,
            streams_open,
            bytes_sent,
            bytes_recv,
            handshake_fail,
            http_requests,
        }
    }

    fn encode(&self) -> String {
        let mut buf = Vec::new();
        let encoder = TextEncoder::new();
        let mf = self.registry.gather();
        encoder.encode(&mf, &mut buf).ok();
        String::from_utf8(buf).unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// Session state
// ---------------------------------------------------------------------------

/// 各 spoke の active tunnel。
struct SpokeSession {
    spoke_id: String,
    /// このセッションから spoke へフレームを送る sender。
    server_tx: mpsc::Sender<Result<ServerFrame, Status>>,
    /// per-stream_id 仮想 TCP 接続。 sid -> writer half の tx
    streams: Mutex<HashMap<u64, mpsc::Sender<Vec<u8>>>>,
    /// このセッション寿命に紐付く TCP listener の停止フラグ
    closed: AtomicBool,
}

impl SpokeSession {
    async fn send(&self, f: ServerFrame) -> Result<(), ()> {
        self.server_tx.send(Ok(f)).await.map_err(|_| ())
    }

    async fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        // streams への writer chan を全部 drop 相当にする
        let mut streams = self.streams.lock().await;
        streams.clear();
    }
}

// ---------------------------------------------------------------------------
// gRPC service
// ---------------------------------------------------------------------------

struct TunnelSvc {
    cfg: Arc<ServerConfig>,
    sessions: Arc<Mutex<HashMap<String, Arc<SpokeSession>>>>,
    next_sid: Arc<AtomicU64>,
    metrics: Arc<Metrics>,
    /// Phase 1 アプリケーションスポーク用の hub kernel HTTP client (reqwest)。
    http_client: reqwest::Client,
}

#[tonic::async_trait]
impl Tunnel for TunnelSvc {
    type ConnectStream = ReceiverStream<Result<ServerFrame, Status>>;

    async fn connect(
        &self,
        request: Request<Streaming<ClientFrame>>,
    ) -> Result<Response<Self::ConnectStream>, Status> {
        // channel は少し多め: accept burst で 32KB フレームが並列に積まれる
        let (server_tx, server_rx) = mpsc::channel::<Result<ServerFrame, Status>>(256);
        let client_stream = request.into_inner();

        // Challenge を送る
        let mut nonce = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut nonce);
        let issued_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        if server_tx
            .send(Ok(ServerFrame {
                stream_id: 0,
                kind: Some(server_frame::Kind::Challenge(HandshakeChallenge {
                    nonce: nonce.to_vec(),
                    issued_at,
                })),
            }))
            .await
            .is_err()
        {
            self.metrics
                .handshake_fail
                .with_label_values(&["send_challenge"])
                .inc();
            return Err(Status::internal("send challenge failed"));
        }

        // ハンドシェイクと以降の受信処理は task で並行実行する。
        // Challenge が response stream に積まれた時点で、 tonic は
        // ReceiverStream を client 側に届け始めるので、
        // client からの HandshakeResponse も直後に届く。
        let cfg = self.cfg.clone();
        let sessions = self.sessions.clone();
        let next_sid = self.next_sid.clone();
        let metrics = self.metrics.clone();
        let http_client = self.http_client.clone();

        tokio::spawn(async move {
            if let Err(e) = handle_connection(
                cfg,
                sessions,
                next_sid,
                metrics,
                http_client,
                server_tx,
                client_stream,
            )
            .await
            {
                tracing::info!(err = %e, "recv end");
            }
        });

        Ok(Response::new(ReceiverStream::new(server_rx)))
    }
}

async fn handle_connection(
    cfg: Arc<ServerConfig>,
    sessions: Arc<Mutex<HashMap<String, Arc<SpokeSession>>>>,
    next_sid: Arc<AtomicU64>,
    metrics: Arc<Metrics>,
    http_client: reqwest::Client,
    server_tx: mpsc::Sender<Result<ServerFrame, Status>>,
    mut client_stream: Streaming<ClientFrame>,
) -> Result<(), String> {
    // 1. HandshakeResponse を待つ (最初の client frame)
    let first = match client_stream.next().await {
        Some(Ok(f)) => f,
        Some(Err(e)) => {
            metrics
                .handshake_fail
                .with_label_values(&["recv_first"])
                .inc();
            return Err(format!("recv first: {}", e));
        }
        None => {
            metrics
                .handshake_fail
                .with_label_values(&["recv_first"])
                .inc();
            return Err("recv first: stream closed".to_string());
        }
    };
    let hs = match first.kind {
        Some(client_frame::Kind::Handshake(hs)) => hs,
        _ => {
            metrics
                .handshake_fail
                .with_label_values(&["no_handshake"])
                .inc();
            return Err("expected HandshakeResponse".to_string());
        }
    };

    // 2. spoke_id ルックアップと token 検証 (Phase 1)
    let sc = match cfg.spokes.get(&hs.spoke_id) {
        Some(sc) => sc.clone(),
        None => {
            metrics
                .handshake_fail
                .with_label_values(&["unknown_spoke"])
                .inc();
            return Err(format!("unknown spoke_id: {}", hs.spoke_id));
        }
    };
    // signature は Phase 1 では pre-shared token bytes。
    if hs.signature != sc.token.as_bytes() {
        metrics
            .handshake_fail
            .with_label_values(&["bad_token"])
            .inc();
        return Err(format!("bad token for {}", hs.spoke_id));
    }
    // Phase 3 で nonce replay check と issued_at 差分検証を追加する。

    // 3. session 登録 (重複接続は古い方を切る)
    let session = Arc::new(SpokeSession {
        spoke_id: hs.spoke_id.clone(),
        server_tx: server_tx.clone(),
        streams: Mutex::new(HashMap::new()),
        closed: AtomicBool::new(false),
    });
    {
        let mut map = sessions.lock().await;
        if let Some(old) = map.get(&hs.spoke_id) {
            tracing::warn!(spoke_id = %hs.spoke_id, "displacing existing session");
            let old_clone = old.clone();
            drop(map);
            old_clone.close().await;
            let mut map = sessions.lock().await;
            map.insert(hs.spoke_id.clone(), session.clone());
        } else {
            map.insert(hs.spoke_id.clone(), session.clone());
        }
    }
    metrics.connected.inc();

    // 4. per-spoke ports で TCP listen 開始 (このセッションの寿命に紐付く)
    let mut listener_handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    let mut listen_error: Option<String> = None;
    for binding in &sc.ports {
        let addr: SocketAddr = format!("0.0.0.0:{}", binding.port)
            .parse()
            .map_err(|e| format!("bad port {}: {}", binding.port, e))?;
        match TcpListener::bind(addr).await {
            Ok(ln) => {
                tracing::info!(
                    spoke_id = %hs.spoke_id,
                    port = binding.port,
                    target = %binding.target,
                    "spoke port listen"
                );
                let session_clone = session.clone();
                let target = binding.target.clone();
                let next_sid_clone = next_sid.clone();
                let metrics_clone = metrics.clone();
                let handle = tokio::spawn(accept_loop(
                    session_clone,
                    ln,
                    target,
                    next_sid_clone,
                    metrics_clone,
                ));
                listener_handles.push(handle);
            }
            Err(e) => {
                listen_error = Some(format!("listen {}: {}", binding.port, e));
                break;
            }
        }
    }

    if let Some(e) = listen_error {
        // 開いた listener は accept_loop 側が session.closed で自然終了する
        session.close().await;
        cleanup_session(&sessions, &hs.spoke_id, &metrics).await;
        return Err(e);
    }

    tracing::info!(
        spoke_id = %hs.spoke_id,
        port_count = sc.ports.len(),
        ver = %hs.tunnel_client_ver,
        "spoke connected"
    );

    // 5. spoke からのフレームを受信し続ける (これがこのハンドラの終端)
    let ret = recv_loop(
        session.clone(),
        &sc,
        &cfg,
        &http_client,
        &mut client_stream,
        &metrics,
    )
    .await;

    // cleanup
    session.close().await;
    cleanup_session(&sessions, &hs.spoke_id, &metrics).await;
    // listener の accept_loop は session.closed を見て自然終了するので join は待たない
    for h in listener_handles {
        h.abort();
    }
    ret
}

async fn cleanup_session(
    sessions: &Arc<Mutex<HashMap<String, Arc<SpokeSession>>>>,
    spoke_id: &str,
    metrics: &Arc<Metrics>,
) {
    let mut map = sessions.lock().await;
    if let Some(cur) = map.get(spoke_id) {
        // 現在登録されているのが自分自身の場合のみ削除 (displacing で置き換えられている
        // 可能性を考慮)
        if cur.closed.load(Ordering::SeqCst) {
            map.remove(spoke_id);
            metrics.connected.dec();
        }
    }
}

async fn accept_loop(
    session: Arc<SpokeSession>,
    ln: TcpListener,
    target: String,
    next_sid: Arc<AtomicU64>,
    metrics: Arc<Metrics>,
) {
    loop {
        if session.closed.load(Ordering::SeqCst) {
            return;
        }
        let (conn, peer) = match ln.accept().await {
            Ok(v) => v,
            Err(e) => {
                if session.closed.load(Ordering::SeqCst) {
                    return;
                }
                tracing::warn!(
                    spoke_id = %session.spoke_id,
                    target = %target,
                    err = %e,
                    "accept failed"
                );
                return;
            }
        };
        let sid = next_sid.fetch_add(1, Ordering::SeqCst) + 1;
        tracing::info!(
            spoke_id = %session.spoke_id,
            target = %target,
            sid,
            remote = %peer,
            "accept new conn"
        );

        // per-stream の writer chan を作って登録
        let (write_tx, write_rx) = mpsc::channel::<Vec<u8>>(64);
        {
            let mut streams = session.streams.lock().await;
            streams.insert(sid, write_tx);
        }
        metrics
            .streams_open
            .with_label_values(&[&session.spoke_id])
            .inc();

        // Open frame を送る
        if session
            .send(ServerFrame {
                stream_id: sid,
                kind: Some(server_frame::Kind::Open(OpenStream {
                    protocol: "tcp".to_string(),
                    target: target.clone(),
                })),
            })
            .await
            .is_err()
        {
            tracing::warn!(sid, "send open failed");
            // ロールバック
            let mut streams = session.streams.lock().await;
            streams.remove(&sid);
            metrics
                .streams_open
                .with_label_values(&[&session.spoke_id])
                .dec();
            continue;
        }
        tracing::info!(
            spoke_id = %session.spoke_id,
            sid,
            target = %target,
            "open frame sent"
        );

        // TCP を read/write 2 方向に分ける。
        let (mut r, mut w) = conn.into_split();

        // upstream (TCP -> spoke Data frame)
        let session_up = session.clone();
        let metrics_up = metrics.clone();
        tokio::spawn(async move {
            let mut buf = vec![0u8; 32 * 1024];
            loop {
                let n = match r.read(&mut buf).await {
                    Ok(0) => 0,
                    Ok(n) => n,
                    Err(e) => {
                        tracing::debug!(err = %e, "tcp read err");
                        break;
                    }
                };
                if n == 0 {
                    // EOF: half-close 通知
                    let _ = session_up
                        .send(ServerFrame {
                            stream_id: sid,
                            kind: Some(server_frame::Kind::Close(CloseStream {
                                half: true,
                                reason: "eof".to_string(),
                            })),
                        })
                        .await;
                    break;
                }
                metrics_up
                    .bytes_sent
                    .with_label_values(&[&session_up.spoke_id])
                    .inc_by(n as f64);
                if session_up
                    .send(ServerFrame {
                        stream_id: sid,
                        kind: Some(server_frame::Kind::Data(Data {
                            payload: buf[..n].to_vec(),
                        })),
                    })
                    .await
                    .is_err()
                {
                    tracing::warn!(sid, "send data failed");
                    break;
                }
            }
            // upstream 終了。 downstream 側の writer chan を落とす。
            let mut streams = session_up.streams.lock().await;
            if streams.remove(&sid).is_some() {
                metrics_up
                    .streams_open
                    .with_label_values(&[&session_up.spoke_id])
                    .dec();
            }
        });

        // downstream (spoke Data -> TCP)
        let session_dn = session.clone();
        tokio::spawn(async move {
            let mut write_rx = write_rx;
            while let Some(payload) = write_rx.recv().await {
                if w.write_all(&payload).await.is_err() {
                    break;
                }
            }
            // recv 側の close は recv_loop から chan drop で伝わってきているので
            // ここで tcp writer は自然終了する。
            let _ = w.shutdown().await;
            // stream 登録は upstream 側または recv_loop 側で削除される
            let _ = session_dn;
        });
    }
}

async fn recv_loop(
    session: Arc<SpokeSession>,
    sc: &SpokeConfig,
    cfg: &Arc<ServerConfig>,
    http_client: &reqwest::Client,
    client_stream: &mut Streaming<ClientFrame>,
    metrics: &Arc<Metrics>,
) -> Result<(), String> {
    loop {
        let f = match client_stream.next().await {
            Some(Ok(f)) => f,
            Some(Err(e)) => {
                tracing::info!(spoke_id = %session.spoke_id, err = %e, "recv end");
                return Ok(());
            }
            None => {
                tracing::info!(spoke_id = %session.spoke_id, "recv end (stream closed)");
                return Ok(());
            }
        };
        let sid = f.stream_id;
        match f.kind {
            Some(client_frame::Kind::Data(d)) => {
                let payload = d.payload;
                let writer = {
                    let streams = session.streams.lock().await;
                    streams.get(&sid).cloned()
                };
                match writer {
                    Some(w) => {
                        tracing::info!(
                            spoke_id = %session.spoke_id,
                            sid,
                            n = payload.len(),
                            "recv data from spoke"
                        );
                        metrics
                            .bytes_recv
                            .with_label_values(&[&session.spoke_id])
                            .inc_by(payload.len() as f64);
                        if w.send(payload).await.is_err() {
                            tracing::warn!(sid, "tcp write chan closed");
                            let mut streams = session.streams.lock().await;
                            if streams.remove(&sid).is_some() {
                                metrics
                                    .streams_open
                                    .with_label_values(&[&session.spoke_id])
                                    .dec();
                            }
                        }
                    }
                    None => {
                        tracing::warn!(
                            spoke_id = %session.spoke_id,
                            sid,
                            n = payload.len(),
                            "data for unknown stream"
                        );
                    }
                }
            }
            Some(client_frame::Kind::Close(_)) => {
                tracing::info!(
                    spoke_id = %session.spoke_id,
                    sid,
                    "recv close from spoke"
                );
                let mut streams = session.streams.lock().await;
                if streams.remove(&sid).is_some() {
                    metrics
                        .streams_open
                        .with_label_values(&[&session.spoke_id])
                        .dec();
                }
            }
            Some(client_frame::Kind::Pong(_)) => {
                // TODO: RTT metric
            }
            Some(client_frame::Kind::HttpRequest(req)) => {
                // Phase 1 アプリケーションスポーク: hub kernel への HTTP proxy。
                // 判定は 3 段 (kind=Application / path 許可一覧 / hub kernel 転送)。
                if sc.kind != SpokeKind::Application {
                    tracing::warn!(
                        spoke_id = %session.spoke_id,
                        sid,
                        path = %req.path,
                        "http_request from non-application spoke; rejecting"
                    );
                    metrics
                        .http_requests
                        .with_label_values(&[&session.spoke_id, "rejected_kind"])
                        .inc();
                    let _ = session
                        .send(ServerFrame {
                            stream_id: sid,
                            kind: Some(server_frame::Kind::HttpResponse(HttpResponse {
                                status: 403,
                                headers: Default::default(),
                                body: b"application spoke required".to_vec(),
                            })),
                        })
                        .await;
                    continue;
                }
                let session_c = session.clone();
                let cfg_c = cfg.clone();
                let client_c = http_client.clone();
                let metrics_c = metrics.clone();
                tokio::spawn(async move {
                    handle_http_request(sid, req, session_c, cfg_c, client_c, metrics_c).await;
                });
            }
            Some(client_frame::Kind::Handshake(_)) => {
                // 2 回目の Handshake は無視 (protocol violation だが緩く扱う)
                tracing::warn!(spoke_id = %session.spoke_id, "unexpected handshake mid-stream");
            }
            None => {
                // 空フレーム
            }
        }
    }
}

// ---------------------------------------------------------------------------
// アプリケーションスポーク HttpRequest 処理 (Phase 1)
// ---------------------------------------------------------------------------

async fn handle_http_request(
    sid: u64,
    req: HttpRequest,
    session: Arc<SpokeSession>,
    cfg: Arc<ServerConfig>,
    http_client: reqwest::Client,
    metrics: Arc<Metrics>,
) {
    // 1. path 許可一覧 (完全一致) チェック。
    if !cfg.allowed_paths.contains(&req.path) {
        tracing::warn!(
            spoke_id = %session.spoke_id,
            sid,
            path = %req.path,
            "path not in allowed list; rejecting"
        );
        metrics
            .http_requests
            .with_label_values(&[&session.spoke_id, "rejected_path"])
            .inc();
        let _ = session
            .send(ServerFrame {
                stream_id: sid,
                kind: Some(server_frame::Kind::HttpResponse(HttpResponse {
                    status: 403,
                    headers: Default::default(),
                    body: format!("path not allowed: {}", req.path).into_bytes(),
                })),
            })
            .await;
        return;
    }

    // 2. hub kernel に転送。 URL は tunnel-server 側で固定 (host/scheme は spoke に渡さない)。
    let url = format!("{}{}", cfg.kernel_url, req.path);
    let method = reqwest::Method::from_bytes(req.method.as_bytes())
        .unwrap_or(reqwest::Method::GET);
    let mut builder = http_client.request(method, &url);
    for (k, v) in req.headers.iter() {
        // hop-by-hop な "host" は上書きされ得るので付けない (reqwest が URL から自動設定)。
        if k.eq_ignore_ascii_case("host") {
            continue;
        }
        // x-openspoke-* は hub 側が付与する予約ヘッダー。 spoke からの偽装を防ぐため除去する。
        if k.to_ascii_lowercase().starts_with("x-openspoke-") {
            tracing::warn!(
                spoke_id = %session.spoke_id,
                sid,
                header = %k,
                "reserved header from spoke dropped"
            );
            continue;
        }
        builder = builder.header(k, v);
    }
    // Phase 3-A: 認証済み spoke 識別子を kernel に伝える (kernel はこれで名前空間を決める)。
    builder = builder.header("x-openspoke-spoke-id", session.spoke_id.as_str());
    let builder = builder.body(req.body);

    tracing::info!(
        spoke_id = %session.spoke_id,
        sid,
        path = %req.path,
        url = %url,
        "forwarding to hub kernel"
    );

    let resp = match builder.send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                spoke_id = %session.spoke_id,
                sid,
                err = %e,
                "upstream error"
            );
            metrics
                .http_requests
                .with_label_values(&[&session.spoke_id, "upstream_err"])
                .inc();
            let _ = session
                .send(ServerFrame {
                    stream_id: sid,
                    kind: Some(server_frame::Kind::HttpResponse(HttpResponse {
                        status: 502,
                        headers: Default::default(),
                        body: format!("upstream error: {}", e).into_bytes(),
                    })),
                })
                .await;
            return;
        }
    };

    let status = resp.status().as_u16() as u32;
    let mut headers: HashMap<String, String> = HashMap::new();
    for (k, v) in resp.headers().iter() {
        if let Ok(s) = v.to_str() {
            headers.insert(k.as_str().to_string(), s.to_string());
        }
    }
    let body = match resp.bytes().await {
        Ok(b) => b.to_vec(),
        Err(e) => {
            tracing::warn!(
                spoke_id = %session.spoke_id,
                sid,
                err = %e,
                "upstream body read error"
            );
            metrics
                .http_requests
                .with_label_values(&[&session.spoke_id, "upstream_err"])
                .inc();
            let _ = session
                .send(ServerFrame {
                    stream_id: sid,
                    kind: Some(server_frame::Kind::HttpResponse(HttpResponse {
                        status: 502,
                        headers: Default::default(),
                        body: format!("upstream body error: {}", e).into_bytes(),
                    })),
                })
                .await;
            return;
        }
    };

    metrics
        .http_requests
        .with_label_values(&[&session.spoke_id, "ok"])
        .inc();

    let _ = session
        .send(ServerFrame {
            stream_id: sid,
            kind: Some(server_frame::Kind::HttpResponse(HttpResponse {
                status,
                headers,
                body,
            })),
        })
        .await;
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Go 版 slog と揃うよう JSON 形式で stdout に出す
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cfg = Arc::new(load_config().map_err(|e| {
        tracing::error!(err = %e, "config");
        e
    })?);
    let metrics = Arc::new(Metrics::new());

    // /metrics + /healthz endpoint
    let metrics_for_axum = metrics.clone();
    let metrics_listen = cfg.metrics_listen;
    tokio::spawn(async move {
        let app = Router::new()
            .route(
                "/metrics",
                get({
                    let m = metrics_for_axum.clone();
                    move || {
                        let m = m.clone();
                        async move { m.encode() }
                    }
                }),
            )
            .route("/healthz", get(|| async { "ok" }));
        tracing::info!(addr = %metrics_listen, "metrics listening");
        match tokio::net::TcpListener::bind(metrics_listen).await {
            Ok(l) => {
                if let Err(e) = axum::serve(l, app.into_make_service()).await {
                    tracing::error!(err = %e, "metrics server");
                }
            }
            Err(e) => {
                tracing::error!(err = %e, "metrics bind");
            }
        }
    });

    tracing::info!(
        grpc = %cfg.grpc_listen,
        spokes = cfg.spokes.len(),
        "tunnel-server ready"
    );

    // Phase 1 アプリケーションスポーク用の hub kernel HTTP client。
    // タイムアウトは kernel の /core/claude/generate-text で最大 5 分程度を想定。
    let http_client = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| {
            tracing::error!(err = %e, "build http client");
            e
        })?;

    let svc = TunnelSvc {
        cfg: cfg.clone(),
        sessions: Arc::new(Mutex::new(HashMap::new())),
        next_sid: Arc::new(AtomicU64::new(0)),
        metrics: metrics.clone(),
        http_client,
    };

    Server::builder()
        .initial_stream_window_size(Some(4 * 1024 * 1024))
        .initial_connection_window_size(Some(16 * 1024 * 1024))
        .http2_keepalive_interval(Some(Duration::from_secs(30)))
        .http2_keepalive_timeout(Some(Duration::from_secs(20)))
        .add_service(TunnelServer::new(svc))
        .serve(cfg.grpc_listen)
        .await?;

    Ok(())
}
