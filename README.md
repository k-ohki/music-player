# Music Player

ローカルのMP3を再生する軽量なプレイヤーです（Tauri v2 / Windows・macOS 対応）。

| ライブラリ（高密度・既定） | プレイリスト | プレイリストに追加 |
|:-:|:-:|:-:|
| <img src="docs/screenshots/library.png" width="250" alt="高密度表示のライブラリ。上部にビットレート・サンプリング周波数を表示"> | <img src="docs/screenshots/playlist.png" width="250" alt="プレイリスト表示（複数選択中、シャッフル・リピートON）"> | <img src="docs/screenshots/add-to-playlist.png" width="250" alt="選択した曲をプレイリストに追加するダイアログ"> |

<img src="docs/screenshots/library-amber.png" width="340" alt="配色アンバー、アルバム列を表示した例"> <img src="docs/screenshots/album-edit.png" width="250" alt="アルバム編集：ジャケットの貼り付けとトリミング、タグ・ファイル名・フォルダ名の一括編集">

<sub>※ 曲名・アーティスト名はすべて架空のサンプルです。</sub>

- 再生：WebView の `<audio>` 要素（asset プロトコル経由）を使います。追加の音声ライブラリは使っていません
- ライブラリ：SQLite（`rusqlite`）に保存します。保存場所はアプリデータフォルダの `library.db` です
- タグの読み込み：`lofty`（ID3 のタイトル・アーティスト・アルバム・曲番号・再生時間）
- 差分スキャン：更新日時が変わったファイルだけタグを読み直します。消えたファイルは自動でDBから削除します
- プレイリスト：SQLite に保存（作成・名前変更・削除・曲の追加・ドラッグでの並べ替え）。ファイルが消えた曲は再スキャン時にプレイリストからも外れます
- 続き再生：最後に聴いていた曲・位置・再生リストを覚えていて、起動時にそこから再開できます（一時停止状態で復元）
- 表示：高密度（既定）／標準／ゆったりの3段階、配色4種、一覧の列（番号・アルバム・再生時間）を ⚙ から切り替え。時間表示はクリックで残り時間に切り替え
- アルバム：一覧の切り替えで「アルバム」表示。✎♫ でアルバム編集（ジャケットの貼り付け・トリミング、アルバム共通のタグ、曲名・番号・ファイル名・フォルダ名）。適用前に確認し、直前の変更は元に戻せます
- アルバム情報は JSON でも編集できます（編集画面の「{ } JSON で編集」）。「AI 用の指示つきでコピー」で AI チャットに貼り付けて依頼し、返ってきた JSON を貼って「フォームに反映」→「適用」。曲ごとに違う値（アーティストなど）も書けます
- ジャケットはアプリのデータフォルダ（`covers/`）に保存します。音楽フォルダや mp3 には書き込みません
- AI 整理（「整理」ボタン）：ルートフォルダ（アルバムのフォルダが 1〜2 階層下）を指定し、整理ルールを自然言語で書くと Claude が機械的なルール（JSON）に変換して保存。プレビューで確認してから実行し、直前の変更は元に戻せます
  - ルールで直せない誤字・表記ゆれは「AI で点検」で提案を受け、選んだものだけ反映。採用した誤字の修正は置き換え辞書としてルールに追加され、次回から AI なしで直せます
  - トークン節約：手元で異常を見つけたアルバムだけ送る／点検済みで変化のないアルバムは再送しない／共通の値は 1 回だけの表形式／ルール作成は Sonnet、点検は Haiku／1 回の送信アルバム数に上限（⚙ で設定）
  - API キーは ⚙ から設定し、OS の安全な保管場所（キーチェーン・資格情報マネージャー）に保存します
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

## CI ビルド

`main` への push と PR ごとに GitHub Actions で macOS（Universal：Apple Silicon/Intel）と Windows（MSI・NSIS インストーラ）をビルドし、成果物を Artifacts に保存します。
`v` で始まるタグ（例：`v0.2.0`）を push すると、インストーラを [Releases](https://github.com/k-ohki/music-player/releases) に自動で置きます。タグは `src-tauri/tauri.conf.json` の `version` と一致させてください（ずれているとビルドを止めます）。

```sh
git tag v0.2.0 && git push origin v0.2.0
```

コード署名はしていないため、macOS では初回起動時に「右クリック → 開く」が必要です。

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
