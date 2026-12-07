# 保存データ・YAML出力・MCP連携

Aoi がローカルに保存するデータファイル・YAML 出力の構造と、組み込みのローカル HTTP MCP（Model Context Protocol）サーバーの仕様を説明します。

## 保存先と関連ファイル

内部状態と設定の既定保存先は、Windows が `%APPDATA%\io.github.miyabisun.bluearchive-aoi`、macOS が `~/Library/Application Support/io.github.miyabisun.bluearchive-aoi` です。環境変数 `AOI_DATA_DIR` にフォルダパスを指定して起動すると、既存のユーザーデータを触らずに指定フォルダ内で読み書きします（エクスポート先は `<AOI_DATA_DIR>/Aoi` になります）。

| ファイル | 役割 |
| --- | --- |
| `state.json` | 次回起動へ引き継ぐ読み取り済みデータ、各一覧の最終読み取り日時、育成対象と目標値、月末ショップ・任務 Hard の予約状態（破損時は上書きせず `state.broken-<日時>.json` として退避） |
| `settings.json` | テーマ、配信方法、お仕事の自動開閉、ゲーム画面オーバーレイ表示、マウスカーソル色、前回のモニターとウィンドウ位置・サイズ |
| `adbkey.pem` / `android.json` | Android デバッグ接続用の RSA 鍵とペアリング済み端末情報（Android 接続利用時のみ生成） |
| `ドキュメント\Aoi\aoi.yaml` | 読み取り結果が更新されるたびに自動出力される最新データの YAML ファイル（macOS では `~/Documents/Aoi/aoi.yaml`）。姉妹アプリ [Rio](https://github.com/miyabisun/bluearchive-rio) が所持生徒データとして読み取り専用で参照します |
| `ドキュメント\Aoi\aoi-<日付>-<時刻>.yaml` | 設定の「データを保存」で書き出すバックアップ用 YAML ファイル。末尾に復元用の `aoi_state` 行を含み、「データを復元」から状態を丸ごと戻せます |

## `aoi.yaml` のスキーマ

`aoi.yaml` は人間や外部スクリプト、AI エージェントがそのまま読めるプレーンな YAML 形式です。`null` は未読の項目（`credits`・生徒の各欄・コイン所持数・未定義ショップ品の価格条件など）を表し、SchaleDB 未収録の直近実装生徒で `data/extra` に名前だけ登録されている場合は `id: null` になります。`weapon` は未解放が `locked`、解放済みが `{stars, level}`、未読が `null` で、`gear` は愛用品ティア（なし・未装備は `0`）です。`skills` は `[EX, ノーマル, パッシブ, サブ]`、`ability` は `[HP, 攻撃力, 治癒力]` の能力解放レベルを格納します。`equipment` のうちティア付きの装備品（T1〜T10）と設計図（T2〜T10）には `tier` が付き、万能設計図には付きません。`count` は 10,000 個以上でゲーム画面と同じ千単位表記（`51K` は 50,500〜51,499）になり、使い切りが確認された品は `0` で残ります。

```yaml
credits: 244213276
students:
  - id: 10059
    name: "ミカ"
    level: 90
    rarity: 5
    bond: 43
    skills: [5, 10, 10, 10]
    weapon: {stars: 3, level: 50}
    equipment: [{tier: 10}, {tier: 10}, null]
    gear: 0
    ability: [25, 25, 0]
items:
  - id: 9999
    name: "秘伝ノート"
    count: 19
equipment:
  - id: 1
    name: "初級強化珠"
    count: 1383
  - id: 101009
    name: "ゲーミングヘルメットの設計図"
    tier: 10
    count: 142
  - id: 501000
    name: "帽子の万能設計図"
    count: 51K
shops:
  - name: "総力戦"
    read_at: "2026-10-12 22:10:00"
    held: {"総力戦コイン": 1925, "レアコイン": 2283}
    offers:
      - id: 9999
        name: "秘伝ノート"
        coin: "総力戦コイン"
        left: 0
        price: 500
        amount: 1
        limit: 3
reserved:
  - shop: "総力戦"
    id: 9999
    name: "秘伝ノート"
    coin: "総力戦コイン"
  - shop: "任務 Hard"
    id: 10005
    name: "ホシノの神名文字"
    coin: "AP"
```

## ローカル HTTP MCP サーバー連携

Aoi の起動中はローカルループバック限定の Streamable HTTP MCP エンドポイント（既定: `http://127.0.0.1:4731/mcp`、`POST /mcp`、JSON-RPC 2.0）が自動で立ち上がります。環境変数 `AOI_MCP_PORT` にポート番号を指定すると変更でき、`off`（または `false` / `none` / `disabled`）を指定すると無効化されます。ソケットは `127.0.0.1` にのみバインドし、`Host` および `Origin` ヘッダーが `127.0.0.1` / `localhost` 以外のリクエストは `403 Forbidden` で拒否する設計です。

MCP クライアント（Claude Desktop・Codex・各種エージェント）からは Streamable HTTP エンドポイントとしてそのまま接続できます。

```json
{
  "mcpServers": {
    "aoi": {
      "url": "http://127.0.0.1:4731/mcp"
    }
  }
}
```

### 提供ツール一覧

| ツール | 動作 |
| --- | --- |
| `get_game_state` | 取り込み元、ゲームウィンドウの座標・サイズ・捕捉方式、読み取り状態（`Status`）、現在画面（`Place`）、蓄積件数、認識診断情報を JSON で返す |
| `capture_screenshot` | ゲーム生画面（`target: "game"`）、オーバーレイ合成画面（`"overlay"`）、または Aoi 本体ウィンドウ（`"window"`）のスクリーンショットを Base64 画像（`"inline"`）または一時ファイルパス（`"file"`）で取得する |
| `get_app_state` | Aoi ウィンドウの現在のタブ・サブタブ・設定開閉、展開中のアコーディオン、検索語、生徒ソート順、設定値、実行可能な操作一覧を返す |
| `get_data` | 集計・計算データをセクション単位（`summary` / `items` / `equipment` / `students` / `shops` / `plan` / `work`）で取得する。名前検索・不足のみ・予約のみ・件数上限で絞り込み可能 |
| `navigate` | タブ・サブタブ・設定画面の開閉・検索語・生徒ソート順・アコーディオン開閉を実行中ウィンドウへ即時反映する |
| `set_paused` | 画面読み取りの一時中断（`true`）と再開（`false`）を切り替える |
| `set_target` | 生徒（SchaleDB ID または生徒名）の育成対象追加・目標変更（Lv・星・スキル・装備ティア）・解除を行い、育成計画を再計算して保存する |
| `reload_plan` | 最新の生徒読み取り結果で育成計画の基準（`ground`）を更新し、必要素材を再計算する |
| `set_reserved` | 月末ショップまたは任務 Hard のカード予約 ON/OFF を切り替え、残りコインや消費 AP を再計算して保存する |
| `set_setting` | テーマ・お仕事の自動開閉・ゲーム画面オーバーレイ・マウスカーソル色・配信方法を変更して保存する |
| `export` | 現在の状態をタイムスタンプ付き YAML ファイル（`aoi-<日付>-<時刻>.yaml`）へ書き出し、保存先パスを返す |
| `list_saved` | 保存済みのバックアップ YAML ファイル一覧を新しい順で返す |
