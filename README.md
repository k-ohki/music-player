# Music Player

ローカルのMP3を再生する軽量なプレイヤーです（Tauri v2 / Windows・macOS 対応）。

- 再生：WebView の `<audio>` 要素（asset プロトコル経由）を使います。追加の音声ライブラリは使っていません
- ライブラリ：SQLite（`rusqlite`）に保存します。保存場所はアプリデータフォルダの `library.db` です
- タグの読み込み：`lofty`（ID3 のタイトル・アーティスト・アルバム・曲番号・再生時間）
- 差分スキャン：更新日時が変わったファイルだけタグを読み直します。消えたファイルは自動でDBから削除します
- プレイリスト：SQLite に保存（作成・名前変更・削除・曲の追加・ドラッグでの並べ替え）。ファイルが消えた曲は再スキャン時にプレイリストからも外れます
- 機能：検索、シャッフル、リピート（全曲/1曲）、シーク、音量、OS のメディアキー、キーボード操作（Space / ← → / ↑ ↓）

## 事前準備（初回のみ）

Rust のビルドキャッシュを全アプリで共有するため、`~/.cargo/config.toml`（Windows の場合は `%USERPROFILE%\.cargo\config.toml`）に以下を書きます。

```toml
[build]
rustc-wrapper = "sccache"
target-dir = "/Users/<you>/.cargo-target"   # Windows の例: "C:/cargo-target"
```

```sh
cargo install sccache --locked
```

- macOS：Xcode Command Line Tools が必要です
- Windows：MSVC Build Tools と WebView2 が必要です（WebView2 は Windows 11 なら標準で入っています）

## 開発・ビルド

```sh
pnpm install
pnpm tauri dev
pnpm tauri build   # 出来上がったものは <target-dir>/release/bundle/ に出力されます
```

## 構成

```
src/            フロントエンド（Vanilla TS + Vite）
src-tauri/src/
  lib.rs        Tauri コマンド（add_folder / rescan_all / list_tracks / mark_played …）
  db.rs         SQLite のスキーマ、スキャン、検索
```

アイコンを差し替えるときは `pnpm tauri icon app-icon.png` を実行します。

## 操作

| 操作 | 方法 |
|---|---|
| 曲の選択 | クリック／Ctrl・⌘＋クリックで追加選択／Shift＋クリックで範囲選択／Ctrl・⌘＋A で全選択 |
| 再生 | ダブルクリック、または Enter |
| プレイリストの作成 | 「新規」（曲を選択していれば、その曲を入れて作成） |
| プレイリストへの追加 | ライブラリで曲を選択して「→♫」 |
| 並べ替え | プレイリスト表示中にドラッグ（検索で絞り込んでいる間はできません） |
| プレイリストから外す | 曲を選択して「−」、または Delete |

再生キューは「再生を始めたときに表示していたリスト」です。
