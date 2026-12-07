// tonic-build で proto/tunnel.proto から Rust コードを生成する。
//
// 生成物は $OUT_DIR/openspoke.tunnel.v1.rs に出るので、
// src/main.rs 側で `tonic::include_proto!("openspoke.tunnel.v1")`
// して取り込む。 リポジトリにはチェックインしない。
//
// tunnel-client と違ってサーバ側なので:
//   build_server(true)  - Tunnel トレイト実装が必要
//   build_client(false) - クライアント factory は要らない
//   build_transport(true) - Server::builder().add_service(...) を使うため

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_build::configure()
        .build_server(true)
        .build_client(false)
        .compile_protos(&["proto/tunnel.proto"], &["proto"])?;
    println!("cargo:rerun-if-changed=proto/tunnel.proto");
    Ok(())
}
