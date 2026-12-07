# silo-rust

MinIO 互換の S3 オブジェクトストレージサーバー、 Rust による独立実装。

## 位置づけ

本リポジトリは `your-org-name/silo` (pgsty/silo の Go 実装ミラー) の
仕様と挙動を参考にしながら、 Rust で 1 から書き直す再実装プロジェクト。
オリジナルの Go コードは仕様と実装参考として保管されているだけで、
本リポジトリのソースには一切コピー流用しない (クリーンルーム方式)。
この独立性により、 上流 (minio/minio および pgsty/silo) の AGPLv3 に
依存物として感染しないことを企図している。

同じ目的のクライアント側は `your-org-name/mc-rust`。

## 目標

- S3 API 互換のオブジェクトストレージサーバー
- 現行 OpenSpoke インフラ (rag クラスタ、 `milvus/minio` Deployment) で
  稼働している silo (Go 版、 `registry.example.com/silo:20260915`) と
  差し替えて動くこと
- Milvus のバックエンド + 汎用オブジェクトストレージ用途で必要な範囲の
  S3 API を実装 (詳細は今後 spec を切る)

## 未決

- 互換範囲の最終仕様 (S3 API のみ、 madmin まで、 のどちらに寄せるか)
- 依存クレートの選定 (axum vs actix-web vs hyper 直、 s3s の採否など)
- オンディスクレイアウトを minio と揃えるかどうか (揃えれば既存 /data
  をそのまま読める、 揃えなければ設計が自由)

## ビルドと実行

まだ骨格のみ。 本格的な build 手順は追って追記する。

```sh
cargo build --release
./target/release/silo --help
```

## ライセンス

未確定 (プライベートリポジトリのため当面ライセンス未指定)。
