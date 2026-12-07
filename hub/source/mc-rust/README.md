# mc-rust

silo-rust および他の S3 互換オブジェクトストレージ用のクライアント CLI、
Rust による独立実装。

## 位置づけ

本リポジトリは `your-org-name/mc` (pgsty/mc = mcli の Go 実装ミラー) の
仕様と挙動を参考にしながら、 Rust で 1 から書き直す再実装プロジェクト。
オリジナルの Go コードは仕様と実装参考として保管されているだけで、
本リポジトリのソースには一切コピー流用しない (クリーンルーム方式)。
この独立性により、 上流 (minio/mc および pgsty/mc) の AGPLv3 に
依存物として感染しないことを企図している。

同じ目的のサーバー側は `your-org-name/silo-rust`。

## 目標

- S3 API 互換オブジェクトストレージへの CLI クライアント
- 現行 OpenSpoke インフラ (rag クラスタ、 CronJob 3 個: etcd-backup / 
  memgraph-backup / minio-mirror) で稼働している mcli (Go 版、
  `registry.example.com/mcli:20260915b`) と差し替えて動くこと
- 差し替え時に既存の CronJob スクリプト (`sh -c` で `mc ls`, `mc cp`,
  `mc mirror` を組み合わせて呼ぶ) を書き換えずに動く互換性が必要

## 実装優先度 (現行 CronJob が必要とするサブコマンド)

1. `mc alias set` (host 設定)、 `MC_HOST_*` 環境変数のパース
2. `mc ls` (バケット / オブジェクト一覧)
3. `mc cp` (put / get オブジェクト)
4. `mc mirror` (ローカル ↔ S3 の再帰同期)
5. `mc rm` (削除)
6. `mc mb` (バケット作成)、 `mc cat` (標準出力へ)

`mc admin` 系は当面不要。

## 未決

- 依存クレートの選定 (aws-sdk-s3 vs rusty-s3 vs 自前 HTTP + XML パース)
- 出力フォーマット (JSON、 tree、 プログレスバー) の実装優先度

## ビルドと実行

まだ骨格のみ。

```sh
cargo build --release
./target/release/mc --help
```

## ライセンス

未確定 (プライベートリポジトリのため当面ライセンス未指定)。
