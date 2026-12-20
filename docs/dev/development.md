# 開発とメンテナンス

Aoi のソースコードからビルド・検査を行う手順と、フィクスチャ・生徒データ・Rust ツールチェインの更新方法を説明します。

## ビルドと検査

[Rust](https://www.rust-lang.org/ja/tools/install)（`rustup`）を導入した環境でビルドできます。使用するツールチェインのバージョンは `rust-toolchain.toml` で指定しており、初回実行時に自動導入される仕組みです。ウィンドウ描画には [GPUI](https://www.gpui.rs/)（`Cargo.toml` で `gpui-pre` のバージョンを固定）を使用し、UI の設計規則は [DESIGN.md](../../DESIGN.md) にまとめています。

```powershell
cargo run                         # アプリの起動
cargo build --release             # リリースビルド（target\release\bluearchive-aoi.exe）
```

コミット前の一括検査は `sh tools/checks.sh` で実行します。内部では次のコマンドが走ります。

```sh
bash tools/rust/follow.test.sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

クローン後に 1 回 `git config core.hooksPath .githooks` を実行しておくと、`main` ブランチやタグへの push 前に同じ検査が自動で動きます。

GPUI ウィンドウの UI テスト（`src/ui/tests/`）は debug ビルドでのみ記録される `debug_selector` を使って要素を検証するため、`--release` を付けない `cargo test --locked` で実行します。ウィンドウシステムを起動せずにヘッドレスで走るため、WSL や Linux 上でも追加パッケージなしで通過します。

## 画面フィクスチャと字形バンクの生成

画面認識の回帰テストは `tests/fixtures/` 配下のマスク済みスクリーンショットに対して実行します。

| コマンド | 用途 |
| --- | --- |
| `cargo run --release --example mask_fixture -- <元画像.png> <出力先.png> [種別]` | スクリーンショットから読み取り対象領域だけを残してマスクする（省略時は生徒基本情報、`level` / `credit` / `shop` / `list` / `name` / `title` / `place` / `location` / `room` / `scrimmage` / `commission` / `mission` / `bounty` / `schedule` / `schedule-chosen` / `schedule-rooms` を指定可能） |
| `cargo run --release --example build_glyphs -- <フォントフォルダ>` | フィクスチャと [Noto Sans JP](https://github.com/notofonts/noto-cjk/tree/main/Sans/SubsetOTF/JP)（`NotoSansJP-Regular.otf`・`Medium.otf`・`Bold.otf`）から全解像度の字形バンク（`data/glyphs-<width>.*`）を再生成する |
| `cargo run --release --example build_glyphs -- titles` | `tests/fixtures/titles.json` に追加した画面題字だけを既存の字形バンクへ追記する（`schedule` 指定時は `schedule.json` のロケーション名・部屋名、`bounties` 指定時は指名手配カード題字を追記） |
| `cargo run --release --example build_counts -- <収集フォルダ>` | 一覧画面の個数読み取り用バンク（`data/counts.*`）を再生成する |
| `cargo run --release --example build_strip` | ショップの購入回数・価格・所持コインとクレジット用のグレースケールのテンプレート（`data/strip.*`）を `tune` フィクスチャから再生成する |
| `cargo run --release --example watch -- 60` | 起動中のゲームを 60 秒間キャプチャして実効フレームレートとドロップ数を計測する（末尾に `wait` を付けると RTMP 配信待ち受けを計測） |
| `cargo run --release --example send_stream -- <rtmp_url> <png>...` | 静止画を RTMP で送信し、スマホ配信の受け取りテストを行う |

## 生徒・アイテムデータの更新

アイテム・装備・生徒名・アイコン・スキル素材・ステージドロップ・選択ボックスのデータは、[SchaleDB](https://schaledb.com/) のスナップショット（`data/schaledb/`）とレベル経験値テーブル（`data/schaledb/growth.json`、[electricgoat/ba-data](https://github.com/electricgoat/ba-data) 由来）、およびショップ価格定義（`data/shops.yaml`）としてバイナリに組み込まれます。SchaleDB 未収録の直近実装データは `data/extra/` で補完できます。

手動で SchaleDB スナップショットを更新するときは `powershell -File tools/schaledb/update.ps1` を実行します。GitHub Actions の日次ワークフロー（`.github/workflows/schaledb.yml`）も毎日同スクリプトを実行しており、新生徒が追加された日は字形バンクを更新したうえで自動でパッチリリースを作成します。

## Rust バージョンの追従とリリース

このリポジトリの Rust バージョンは固定し続けず、GitHub Actions ランナーが搭載する最新の安定版へ追従します。バージョン番号の記載箇所は `rust-toolchain.toml` の 1 か所だけです。

| 目的 | コマンド | 動作 |
| --- | --- | --- |
| 差分確認 | `bash tools/rust/follow.sh` | リポジトリと GitHub ランナーの Rust バージョンを比較し、遅れていれば終了コード 10 を返す |
| 自動追従 | `bash tools/rust/follow.sh --apply` | `rust-toolchain.toml` を更新し、全検査を通過したらコミットする（失敗時は変更を戻す） |
| 修正込みで追従 | `bash tools/rust/follow.sh --mend` | `rust-toolchain.toml` のみ書き換える。新しい clippy 指摘などを修正してから `--apply` で 1 コミットにまとめる |
| バージョン上げ | `powershell -File tools/release/bump-patch.ps1` | `Cargo.toml` と `Cargo.lock` のパッチバージョンを 1 つ上げて新しいバージョンを出力する |
| ローカル配備 | `powershell -File tools/release/deploy-local.ps1` | 稼働中の `%LOCALAPPDATA%\Programs\bluearchive-aoi\bluearchive-aoi.exe` を安全に差し替えて常駐再起動し、SHA-256 と `:4731/mcp` のバージョンを確認する |

`.githooks/pre-push` は `main` への push 時にランナーのバージョン（[actions/runner-images](https://github.com/actions/runner-images)）を確認し、遅れている場合は追従コミットを作成して一旦 push を止めます。再度 push すると追従コミットが送信され、GitHub Actions（`.github/workflows/release.yml`）が公開を行わずにビルドだけを実行して新しいツールチェインのキャッシュを温める仕組みです。`gh` コマンドが無い環境やオフライン時、または `FOLLOW_RUST=off` を指定したときはこの確認をスキップします。

本番のリリースは `main` ブランチ先端の `release: vX.Y.Z` コミットと同一 SHA を指す `vX.Y.Z` タグが push されたときにビルド・公開されます。Windows 版（`bluearchive-aoi-x86_64-pc-windows-msvc.exe` と `.exe.sha256`）および macOS Universal 版（`bluearchive-aoi-universal-apple-darwin.dmg` と `.dmg.sha256`）が GitHub Releases（`https://github.com/miyabisun/bluearchive-aoi/releases`）に添付されます。自己更新の接続先は既定で `https://github.com/miyabisun/bluearchive-aoi` ですが、環境変数 `BLUEARCHIVE_AOI_UPDATE_URL` で上書きできます。

ダウンロードしたバイナリの SHA-256 ハッシュを手元で照合する場合は次のコマンドを実行します。

```powershell
Get-FileHash .\bluearchive-aoi-x86_64-pc-windows-msvc.exe -Algorithm SHA256
```
