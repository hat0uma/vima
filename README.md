# Vima

Windows 向けのネイティブ Neovim GUI です。DirectComposition / Direct3D 11 / DirectWrite と WebView2 を基盤に、高速な起動、日本語入力と文字幅の自然な扱い、内蔵ブラウザ、マルチ OS ウィンドウ分離を 1 つのセッションで統合します。

## 主な特徴

- **エディタとターミナルのフォント・文字幅分離**
  エディタと `:terminal` で個別のフォントとフォールバックを設定できます。同梱のパッチ版 Neovim では、エディタフォントで広く描かれる記号（`※`、`Ⅰ`、`℃`、`≒` など）を自動で 2 セル幅に調整しつつ、`:terminal` 内の TUI レイアウトを崩しません。セル幅を超える Nerd Font アイコン等も切り詰めずに描画します。
- **WebView2 内蔵ブラウザ**
  Neovim の分割ペイン、フロート、独立 OS ウィンドウの間で Web ページを自在に切り替えられます。Neovim のフロートや補完ポップアップをブラウザの上に重ねて表示でき、ブラウザを使うまで WebView2 は初期化しません。
- **マルチ OS ウィンドウ分離**
  分割ウィンドウやフロートを独立した OS ウィンドウへ切り離し（`:VimaDetachWindow`）、元のレイアウトへ再統合（`:VimaReattachWindow`）できます。未保存バッファや実行中のターミナルジョブも維持されます。
- **日本語 IME 統合**
  未確定文字列（プリエディット、文節下線、カーソル）を現在のフォントとセル幅に合わせて直接描画し、変換候補ウィンドウをカーソル位置へ追従させます。
- **GUI を維持した `:restart`**
  ローカルの Neovim での `:restart` / `:restart!` / `ZR` に対応し、ウィンドウ位置・サイズや描画状態を保ったまま再接続します。
- **高速起動と柔軟な接続先**
  ウィンドウ表示・Neovim 起動・GPU 初期化を並列化しています。ローカルのほか WSL・SSH・既存 RPC サーバーへの接続、シングルインスタンス再利用、オプションの常駐ホストモード（`--daemon`）に対応します。
- **マルチカーソル表示（試験機能）**
  Neovim 0.13 のマルチカーソル（`Q`）を `guicursor` の形状と点滅に合わせて描画し、右端にカーソル数と上下の画面外件数（例: `=3× ↑1 ↓1`）を表示します（`vim.g.vima_multicursor = false` で無効化できます）。

## 動作環境

- Windows 10 (Build 19041) 以降 / Windows 11 (x64)
- 内蔵ブラウザを使う場合は Microsoft Edge WebView2 Runtime（Windows 11 には標準搭載）

## インストール

[GitHub Releases](https://github.com/hat0uma/vima/releases) から以下のいずれかをダウンロードしてください。どちらもパッチ版 Neovim と Lua SDK を同梱しています。

### インストーラー版（推奨）

`vima-win64-setup.exe` を実行すると、現在のユーザー向けに `%LOCALAPPDATA%\Programs\Vima` へインストールされます。

- スタートメニューへの追加、ユーザー `PATH` への登録（既定オン）、右クリックメニュー「Vima で開く」の登録（任意）を選択できます。
- `.txt`、`.md`、`.json`、`.lua`、`.rs` などのファイルでは、右クリックの「プログラムから開く」から Vima を選べるように登録できます（既定オン・既定のアプリは変更されません）。
- 更新時は Vima を終了してから新しいインストーラーを実行してください。アンインストールは Windows の「インストールされているアプリ」から行えます。

### ポータブル版

`vima-win64.zip` をフォルダ構成を保ったまま展開し、`bin\vima.exe` を起動します。

エクスプローラーの右クリックメニューに「Vima で開く」を追加したい場合は、展開先で PowerShell から以下を実行します（Windows 11 で開発者モードが有効な場合は新しいメニュー、それ以外は従来のメニューに登録されます）。

```powershell
./context-menu.ps1

# 移動・削除前に登録を解除する場合
./context-menu.ps1 -Remove
```

> ローカル起動時の Neovim は `--nvim` → `[connection.local].nvim_bin` → 同梱版 → `PATH` の順で探索します。

## 使い方

```powershell
# ローカルの Neovim でファイルを開く
vima README.md

# Neovim のオプションを渡す（未定義のフラグは Neovim へ転送されます）
vima --clean README.md

# WSL 上の Neovim に接続（既定ディストロ / ディストロ指定）
vima --wsl -- README.md
vima --wsl Ubuntu README.md

# SSH 経由でリモートの Neovim に接続
vima --ssh user@editor

# 既存の Neovim RPC サーバーへアタッチ
vima --server 127.0.0.1:7777
vima --server \\.\pipe\vima

# 既存ウィンドウを再利用してファイルを開く
vima --single-instance README.md

# 常駐ホストモード（オプション）
vima --daemon
vima --use-daemon README.md
```

### 主なコマンドラインオプション

| オプション | 説明 |
| :--- | :--- |
| `--config <path>` | 設定ファイルのパスを明示指定 |
| `--nvim <bin>` | 使用する Neovim 実行ファイルを指定 |
| `--cwd <dir>` | ローカル Neovim の作業ディレクトリを指定（既存ウィンドウを再利用しない） |
| `--wsl [distro]` | WSL 上の Neovim に接続 |
| `--ssh <host>` | SSH 経由でリモートの Neovim に接続 |
| `--server <addr>` | 既存の Neovim RPC サーバー（TCP / 名前付きパイプ）へ接続 |
| `--single-instance` | 既存のローカルウィンドウがあれば前面に表示し、指定ファイルを同じセッションで開く |
| `--new-window` | `single_instance = true` の設定時に新規ウィンドウで開く |
| `--gpu <auto\|warp\|hardware>` | GPU バックエンドを選択（既定: `auto`） |
| `--daemon` | 常駐ホスト（Resident Host）として起動 |
| `--use-daemon` | 起動中の常駐ホスト経由で新規セッションを開く（未起動なら通常起動） |
| `--wait` | `--use-daemon` 併用時、セッション終了まで待機 |
| `--daemon-status` / `--daemon-stop` | 起動中の常駐ホストの状態確認 / 終了 |
| `--daemon-pipe <name>` | 常駐ホストやシングルインスタンスで使う名前付きパイプ名を指定 |
| `--` | 以降の引数をすべて Neovim へ渡す |

## 設定

`%APPDATA%\vima\config.toml` に設定を記述します。ファイルが存在しない場合は既定値で動作し、変更したい項目のみ書けます。

```toml
[font.editor]
family = "Cascadia Mono"
size_pt = 12.0
fallbacks = ["Consolas", "BIZ UDGothic", "Yu Gothic UI", "Meiryo", "Segoe UI Emoji"]

[font.terminal]
family = "Cascadia Mono"
size_pt = 12.0
fallbacks = ["Consolas", "MS Gothic"]

# 省略時は [font.editor] を使用
# [font.ui]
# family = "Segoe UI"
# size_pt = 10.0

# 同梱のパッチ版 Neovim (has('term_ignore_cellwidths')) で、
# エディタフォントが広く描く文字を自動で 2 セル幅にします。
# include / exclude には "※"、"U+203B"、"①..⑳"、"U+2460..U+2473" の形式で指定できます。
[cellwidths]
auto = true
include = []
exclude = []

[connection.local]
# nvim_bin = "C:\\path\\to\\nvim.exe"
extra_args = []

# WSL / SSH / 既存サーバーを既定にする例:
# [connection.wsl]
# distro = "Ubuntu"
# nvim_bin = "nvim"
# extra_args = []
#
# [connection.ssh]
# host = "user@editor"
# port = 22
# nvim_bin = "nvim"
# extra_args = []
#
# connection = { address = "127.0.0.1:7777" }

[browser]
allow_local = true
allowed_remote_targets = []
allowed_script_origins = []

[startup]
cols = 100
rows = 35
width = 1280
height = 800
gpu = "auto"
single_instance = false
use_daemon = false
```

- Neovim 側からは `vim.g.vima` で Vima 上での起動を判別できます。`'guifont'`（例: `UDEV Gothic,Symbols Nerd Font Mono:h14`）による動的なフォント変更にも対応しています。
- 自動セル幅はユーザー自身の `setcellwidths()` 設定を優先し、`'listchars'` / `'fillchars'` に使われている文字は対象外とします。計測結果はフォントごとに `%LOCALAPPDATA%\vima\cellwidths-cache.txt` へキャッシュされ、標準 Neovim や WSL / SSH 先の Neovim には適用されません。

## Neovim コマンドと内蔵ブラウザ

起動時は同梱の Lua SDK（`runtime-lua`）が自動的に読み込まれます。

| コマンド | 説明 |
| :--- | :--- |
| `:VimaDetachWindow [winid]` | カレント（または指定 `winid`）ウィンドウを独立 OS ウィンドウへ分離 |
| `:VimaReattachWindow [winid]` | 分離したウィンドウを元の Neovim へ再統合 |
| `:VimaBrowserOpen [--window\|--vsplit\|--split\|--pane\|--tab\|--float] <url>` | 内蔵ブラウザで URL を開く（既定: `--window`） |
| `:VimaBrowserClose [id]` | ブラウザを閉じる |
| `:VimaBrowserDetach [id]` | 埋め込みブラウザを独立 OS ウィンドウへ分離 |
| `:VimaBrowserAttach [--pane\|--vsplit\|--split\|--tab\|--float] [id]` | 独立・非表示のブラウザを Neovim 内へ戻す |
| `:VimaBrowserFocus [id]` | ブラウザへフォーカスを移す |
| `:VimaBrowserList` | 開いているブラウザ一覧を表示 |

- ブラウザにフォーカス中から Neovim へ戻るには `Ctrl+\` を押します。
- 独立ウィンドウのブラウザはフォーカス中に `Ctrl+W` で閉じられます。
- ペインで開いたブラウザは専用バッファ（`filetype = "vima-browser"`）として扱われ、別バッファへの切替で自動非表示、再表示で復活、`:bd` で終了します。

`require("vima.browser")` の Lua API、`User` autocmd イベント、`:restart` 時の挙動、キーマップ設定例、LuaLS / EmmyLua 補完については [doc/browser.md](doc/browser.md) を参照してください。

## ソースからビルド

### 前提環境

- Windows 10 (Build 19041) 以降 / Windows 11 (`x86_64-pc-windows-msvc`)
- Rust (edition 2024)
- Neovim（`:restart` 等の動作確認には `0.13-dev` 以降）

### ビルドとテスト

```powershell
# リリースビルド (target\release\vima.exe)
cargo build --release --bin vima

# ユニットテスト
cargo test --workspace

# パッチ版 Neovim を使った自動セル幅の結合テスト
$env:VIMA_TEST_NVIM = "C:\path\to\nvim.exe"
cargo test -p gui-core --test grid_live_integration

# Lua SDK のヘッドレステスト
nvim --headless --clean -u NONE -l runtime-lua/tests/run_tests.lua
```

### ワークスペース構成

- `crates/gui-platform` — OS 非依存の抽象トレイト（フォント、合成、WebView、ウィンドウ管理、IME）
- `crates/gui-core` — msgpack-RPC、`ext_multigrid` 状態管理、自動セル幅、入力正規化、設定、ブラウザ論理モデル
- `crates/gui-win32` — Windows 実装（Win32 / DirectComposition / D3D11 / DirectWrite / WebView2 / IMM32）
- `runtime-lua/` — Neovim 用 Lua SDK（`vima`, `vima.browser`, `vima.cellwidths`, `vima.mcursor`）

パッケージング、ベンチマーク、リリース手順などのメンテナ向け情報は [.github/MAINTAINERS.md](.github/MAINTAINERS.md) を参照してください。

## ライセンス

Vima は [MIT ライセンス](LICENSE) のもとで配布しています。同梱のパッチ版 Neovim、Unicode データ、各種依存ライブラリのライセンス表示および Neovim の再ビルド手順については [THIRD-PARTY.md](THIRD-PARTY.md) を参照してください。
