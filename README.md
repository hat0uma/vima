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

## 文字幅とフォントの扱い

日本語環境で Neovim を使う際、記号や丸数字などの East Asian Ambiguous 文字（`※`、`①`、`Ⅰ`、`℃`、`≒`、`─` など）には次のトレードオフがあります。

- 既定の 1 セル幅（`ambiwidth=single`）のままだと、日本語フォントで 2 セル幅に描かれる文字が隣の文字と重なったり、カーソル位置がズレたりする。
- `ambiwidth=double` や `setcellwidths()` で 2 セル幅にすると、今度は `:terminal` 内の TUI アプリ（標準幅前提で描画するツール）の罫線やレイアウトが崩れる。また、どの文字が広く描かれるかはフォントによって異なるため、手作業で維持するのが難しい。

Vima はこの問題を次の仕組みで解決しています。

### 1. エディタと `:terminal` の幅計算を分離（パッチ版 Neovim）

同梱のパッチ版 Neovim（`tools/neovim/terminal-width.patch` / `has('term_ignore_cellwidths') == 1`）では、通常バッファ・UI と `:terminal` バッファで文字幅の計算を分けています。

- **通常バッファ・UI**: `setcellwidths()` の設定に従って 2 セル幅でレイアウト・カーソル移動を行います。
- **`:terminal` バッファ（および内蔵端末エミュレータ）**: `setcellwidths()` と `ambiwidth=double` を無視し、Unicode 標準幅のまま処理するため TUI のレイアウトが崩れません。

描画フォント自体も `[font.editor]` と `[font.terminal]` で個別に設定できます。

### 2. 実フォント計測による自動 `setcellwidths()`

パッチ版 Neovim への接続時、Vima は現在使っている `[font.editor]`（フォールバックチェーン含む）でグリフの実際の送り幅を DirectWrite で計測し、Neovim に自動で `setcellwidths()` を適用します。

- **計測対象**: Unicode East Asian Ambiguous 文字のうち `U+0100` 以降（Latin-1、結合文字、制御・書式文字、Nerd Font などの私用領域は除外）に `[cellwidths].include` を加え、`[cellwidths].exclude` を除いた文字。
- **2 セル判定**: グリフの送り幅が **1.5 セルを超える**文字を 2 セル幅として登録します。
- **起動性能とキャッシュ**: 初回計測は別スレッドで実行して起動描画を待たせず、結果はフォント（ファミリ・フォールバック・サイズ・候補範囲）ごとに `%LOCALAPPDATA%\vima\cellwidths-cache.txt` へキャッシュします。`'guifont'` による動的なフォント変更にも追従します。
- **既存設定との共存**: 適用は `VimEnter` 後に行い、ユーザー自身が設定した `setcellwidths()` を常に優先します。`'listchars'` や `'fillchars'` に使われている文字はエラー（`E834` / `E835`）を避けるため自動で対象外にします。

### 3. はみ出しグリフと適用されない環境

- **セル幅は常に Neovim が決定**: GUI 側で勝手に可変幅にせず、Neovim のセル幅どおりに等幅配置します。Nerd Font アイコンなどの私用領域は 1 セルのままですが、セル幅を超えるグリフも切り詰めずにセル原点から描画します。
- **適用されない環境**: `:terminal` 側を保護できないため、標準（無改造）の Neovim や WSL / SSH 先のリモート Neovim では自動 `setcellwidths()` を適用しません。

### 4. カスタマイズ

`config.toml` の `[cellwidths]` で動作を調整できます（`U+0080` 以降を指定可能。単一文字・`U+XXXX`・`..` による範囲指定に対応）。

- `auto = false`: 自動計測・自動適用を無効化します。
- `include = [...]`: Ambiguous 以外の文字も**計測対象に追加**します（エディタフォントで 1.5 セルを超える場合のみ 2 セル化されます）。
- `exclude = [...]`: エディタフォントが広く描いても 2 セル化しない文字を指定します。

フォントの実測にかかわらず特定の文字幅を強制したい場合は、Neovim 側で直接 `vim.fn.setcellwidths(...)` を設定してください（ユーザー設定が自動計測より優先されます）。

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
