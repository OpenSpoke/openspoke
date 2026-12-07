// tonic-build で proto/tunnel.proto から Rust コードを生成する。
//
// 生成物は $OUT_DIR/openspoke.tunnel.v1.rs に出るので、
// src/main.rs 側で `tonic::include_proto!("openspoke.tunnel.v1")`
// して取り込む。 リポジトリにはチェックインしない (Go 側と同じ扱い)。
//
// tunnel-server は別バイナリなので、 サーバ側コードは生成不要。
//
// build_transport(false):
//   RPC 名が `Connect` のとき、 tonic-build が既定で吐く
//   TunnelClient::connect(dst) (URI から channel を作る factory) と、
//   proto の rpc Connect から生えるメソッド connect() が同名で衝突する。
//   factory は使わず、 自前で Endpoint::from_shared → Channel →
//   TunnelClient::new(channel) と組み立てるので transport factory は不要。

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_build::configure()
        .build_server(false)
        .build_client(true)
        .build_transport(false)
        .compile_protos(&["proto/tunnel.proto"], &["proto"])?;
    println!("cargo:rerun-if-changed=proto/tunnel.proto");
    Ok(())
}
