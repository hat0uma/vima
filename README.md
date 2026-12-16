# Vima

Windows 向けにネイティブ最適化された高速 Neovim GUI ホスト。Neovim（`ambiwidth = "single"`）をコアに据え、DirectComposition / D3D11 / DirectWrite と WebView2 を組み合わせて、コード編集・日本語文書執筆・ターミナル操作・Web 閲覧を 1 つのセッションで統合します。セル幅はすべて Neovim が決め、vima は等幅グリッドを描きます。`:terminal` を `setcellwidths()` の対象外にするパッチ版 Neovim（`has('term_ignore_cellwidths')`）では、エディタフォントが広く描く文字を自動で 2 セルにします。

---

## 主な機能

- **FR-1: エディタ／ターミナルのフォント分離と自動セル幅**
  - グリッドは常に等幅です。列 `c` の X 座標は `c * cell_w`、クリック位置の列は整数除算で求め、Neovim が 2 セルとした文字（`["あ", ""]`）の右半分は先頭列に対応させます。
  - エディタでは East Asian Ambiguous 文字（U+0100 以上。私用領域・結合文字・書式文字を除く）をエディタフォントとフォールバックで実測し、送り幅が 1.5 セルを超える文字（例: `※`、`Ⅰ`、`℃`、`≒`）を `setcellwidths()` で 2 セルにします。ユーザー自身の `setcellwidths()` 設定が優先され、`'listchars'` / `'fillchars'` に使われている文字は対象外です。適用は `VimEnter` 後、`guifont` 変更時は再計測します。
  - 計測結果はフォントごとに `%LOCALAPPDATA%\vima\cellwidths-cache.txt` に保存され、2 回目以降の起動では計測しません（初回も別スレッドで計測し、初回描画を待たせません）。
  - 適用はパッチ版 Neovim（`has('term_ignore_cellwidths')`）だけです。`:terminal` は Neovim 本来の幅のままなので、Claude Code 等の TUI レイアウトは崩れません。標準 Neovim や WSL / SSH 先の Neovim では何も変更しません。
  - セルより広いグリフ（1 セルの Nerd Font アイコン等）はセル原点から切らずに描き、隣のセルへはみ出させます。
- **FR-2: WebView2 Composition 内蔵ブラウザ & Lua SDK**
  - `ICoreWebView2CompositionController` により DirectComposition Visual Tree へ合成し、Neovim のフロートや補完ポップアップをブラウザの上に重ねて表示できます。
  - ブラウザは `window`（独立 OS ウィンドウ）/ `pane`（Neovim ウィンドウ追従ペイン）/ `float`（オーバーレイ）間で `attach` / `detach` 可能。未使用時は WebView2 を一切初期化しません（遅延初期化）。
- **FR-3: `ext_multigrid` マルチ OS ウィンドウ分離・再統合**
  - 通常分割ウィンドウやフロートウィンドウを独立した OS ウィンドウへ切り離し（`:VimaDetachWindow`）、元のレイアウトへ再統合（`:VimaReattachWindow`）できます。未保存バッファや実行中のターミナルジョブも維持されます。
- **FR-4: 日本語 IME 自前プリエディット描画 & 候補ウィンドウ追従**
  - OS 標準のコンポジション枠を抑制し、Overlay Layer 上に現在フォント・幅規則でプリエディット（文節下線・カーソル含む）を自前描画。`ImmSetCandidateWindow`（`CFS_EXCLUDE`）で変換候補ウィンドウをカーソル位置へ追従させます。
- **FR-5: GUI / HWND / GPU を維持した `:restart`**
  - Windows 上のローカル Neovim での `:restart` / `:restart!` / `ZR` に対応。ウィンドウ位置・サイズ・D3D11 デバイス・フォントキャッシュを保持したまま、新しい Neovim サーバーの名前付きパイプへ `nvim_chan_set` + `nvim_ui_attach` で再接続します。
- **NFR-4: Windows 高速起動**
  - 初期 DirectWrite メトリクス計測や `ShowWindow` 完了を待たずに Neovim（`nvim --embed`）を起動し、`D3D11CreateDevice` も非ブロッキングのバックグラウンドワーカーで並列初期化します。ブラウザ未使用時は WebView2 プロセスを生成しません。
  - 起動中だけ一時的に優先度を上げ、ハイブリッド CPU で P コアに載りやすくします。`vima.exe`（非常駐モード）は `ABOVE_NORMAL_PRIORITY_CLASS` + EcoQoS 無効で起動し、初回描画（`first_drawn`）で元の優先度クラスへ戻します（`HIGH` / `REALTIME` で起動された場合は下げません）。ローカルの `nvim --embed` も同様に起動し、最初の `flush` で `NORMAL_PRIORITY_CLASS` + EcoQoS をシステム判断に戻すため、その後の `:terminal` や LSP は通常優先度で動きます。WSL / SSH / 既存サーバー接続と Resident Host（`--daemon`）プロセス自体は昇格しません。
  - `--log-startup-timings` により起動計測 JSON（`hwnd_shown_ms`, `attach_sent_ms`, `first_flush_ms`, `idle_presents`, `gpu_ready_ms`, `nvim_spawned_ms`, `first_present_ms`、および `--use-daemon` 時の `launcher_ipc_ms`、`--gpu auto` で WARP からハードウェアへ移行した時の `hw_gpu_ready_ms`）を出力できます。
  - 既定は非常駐起動（`use_daemon = false`）であり、オプションとして Resident Host モード（`--daemon` / `--use-daemon`）も備えます。

---

## アーキテクチャ

| クレート / ディレクトリ | 役割 |
| :--- | :--- |
| `crates/gui-platform` | OS 非依存の抽象トレイト群（`FontMetrics`, `SurfaceCompositor`, `WebViewHost`, `WindowManager`, `PreeditState` 等） |
| `crates/gui-core` | OS 非依存ロジック（msgpack-RPC、`ext_multigrid` 状態、自動セル幅の計測・キャッシュ・適用、入力正規化、設定読み込み、ブラウザ論理モデル） |
| `crates/gui-win32` | Windows 実装（`vima.exe` エントリポイント、Win32、DirectComposition、D3D11/D2D/DirectWrite、WebView2、IMM32） |
| `runtime-lua/` | Neovim 用 Lua SDK（`require('vima')`, `require('vima.browser')`, `require('vima.cellwidths')`, ユーザーコマンド、ヘッドレス Lua テスト） |
| `tools/` | 起動ベンチマーク、East Asian Ambiguous 表の生成スクリプト（`gen_ambiguous_widths.lua`、Unicode 18.0.0） |

詳細な要件・技術決定事項は [doc/REQUIREMENTS.md](doc/REQUIREMENTS.md) および [doc/DECISIONS.md](doc/DECISIONS.md) を参照してください。

---

## ビルドとテスト

前提環境: Windows 10 (Build 19041) 以降 / Windows 11、`x86_64-pc-windows-msvc`、Rust (`1.100.1`)、Neovim（ローカル確認時は `0.13-dev` 以降で `:restart` / `nvim_chan_set` 対応）。

```powershell
# リリースビルド (target\release\vima.exe)
cargo build --release --bin vima

# Rust ワークスペース全体のユニットテスト
cargo test --workspace

# 自動セル幅の結合テストをパッチ版 Neovim で実行 (未設定時は PATH の nvim)
$env:VIMA_TEST_NVIM = "C:\path\to\neovim\build\bin\nvim.exe"
cargo test -p gui-core --test grid_live_integration

# Neovim Lua SDK ヘッドレステスト
nvim --headless --clean -u NONE -l runtime-lua/tests/run_tests.lua

# East Asian Ambiguous 表の再生成 (Unicode を更新するとき)
curl -o EastAsianWidth.txt https://www.unicode.org/Public/18.0.0/ucd/EastAsianWidth.txt
nvim -l tools/gen_ambiguous_widths.lua EastAsianWidth.txt crates/gui-core/src/cellwidths/ambiguous.rs

# 起動時間ベンチマーク (30 回計測)
pwsh -File tools/bench_startup.ps1 -Clean -Runs 30

# 最初の描画と、起動直後・待機中のキー入力が画面に出るまで（自分の設定で計測。前面のターミナルから実行）
pwsh -File tools/bench_compare.ps1 -Head target/release/vima.exe -Scenario config
# 2 つのビルドを交互に起動して比較（PR では CI が base ブランチとの比較をコメントする。遅くなっても失敗にはしない）
pwsh -File tools/bench_compare.ps1 -Base path\to\old\vima.exe -Head target/release/vima.exe
```

### ライセンス

Vima は [MIT ライセンス](LICENSE) で配布します。パッチ版 Neovim、Unicode データ、その他の同梱物には各提供元のライセンスが適用されます。[第三者の権利表示と再ビルド手順](THIRD-PARTY.md)を参照してください。

### Windows x64 版の配布とリリース

[Releases](https://github.com/hat0uma/vima/releases) または [GitHub Actions](https://github.com/hat0uma/vima/actions/workflows/neovim.yml) から配布形式を選びます。

- **インストーラー** `vima-win64-setup.exe` を実行すると、現在のユーザー向けに `%LOCALAPPDATA%\Programs\Vima` にインストールし、スタートメニューに追加します。右クリックメニューの登録はセットアップ時に選べます。更新時は Vima を終了して新しいインストーラーを実行します。削除は Windows の「インストールされているアプリ」から行います。
- **ポータブル版** `vima-win64.zip` をフォルダー構成を保ったまま展開して `bin\vima.exe` を起動します。

インストーラーでは、既定でユーザーの PATH の末尾に `bin` を追加します。新しく開いたターミナルから `vima` を実行でき、同梱の `nvim` も検索対象になります。セットアップでチェックを外すかアンインストールすると、このインストーラーが追加した項目だけを削除します。

どちらも `bin\nvim.exe`、`lib`、`share`、`runtime-lua` を同梱しています。ローカル起動では `--nvim`、`[connection.local].nvim_bin`、同梱版、PATH の順で Neovim を選びます。

[Vima Windows](.github/workflows/neovim.yml) は通常 PR ではテスト（`test`）のみを実行し、リリース PR マージ時と手動実行時に Vima と[パッチ版 Neovim](tools/neovim/terminal-width.patch) のフルビルド・パッケージ作成・起動検証を行います。

ローカルで配布物を作る場合は、x64 の MSVC 開発環境で PowerShell 7 から `./tools/package-win64.ps1` を実行します。続いて Inno Setup の `ISCC.exe` を PATH に追加し、`./tools/build-installer.ps1` を実行すると、同じ ZIP からインストーラーを生成します。

### 「プログラムから開く」で Vima を選ぶ

インストーラー版では、`.txt`、`.md`、`.json`、`.lua`、`.rs` などのファイルを右クリックして「プログラムから開く」から Vima を選べます。候補に表示されないときは「別のアプリを選択」を開いてください。登録は現在のユーザーだけに適用され、既定のアプリは変わりません。開発者モードは不要です。

### エクスプローラーの「Vima で開く」

ポータブル版では、展開先で PowerShell から `./context-menu.ps1` を実行します。現在のユーザーに登録され、既定のアプリは変わりません。

Windows 11 で開発者モードが有効なら、右クリック直後のメニューに「Vima で開く」が表示されます。ZIP に同梱した未署名の拡張を登録できない場合は、従来のメニュー（「その他のオプションを確認」）に登録します。スクリプトは開発者モードの設定を変更しません。

- ファイルを右クリックすると、そのファイルを開きます。
- フォルダーまたはその背景を右クリックすると、その場所を作業ディレクトリにした新しいウィンドウを開きます。

ポータブル版は移動や削除の前に `./context-menu.ps1 -Remove` で登録を解除してください。移動後は新しい場所で再登録します。

### Release Please

`main` へ push されると、[Release Please](release-please-config.json) が Conventional Commits を集計してリリース PR を作成・更新します。機能追加には `feat:`、修正には `fix:`、破壊的変更には `feat!:` などを使います。初回は `v0.1.0` です。

リリース PR で `CHANGELOG.md` とバージョンを確認し、マージします。マージ後はドラフト状態の GitHub Release を作成したうえで `build` / `test` / パッケージ作成（ZIP・インストーラー）と起動検証を実行し、すべて通過してから成果物を添付してリリースを公開します。手動でタグを作成する必要はありません。

既定の `GITHUB_TOKEN` を使う場合は、リポジトリの Settings → Actions → General → Workflow permissions で `Allow GitHub Actions to create and approve pull requests` を有効にします。ワークフローは PR を自動承認・自動マージしません。専用のトークンを使う場合は、Contents、Pull requests、Issues に書き込み権限を持つ `RELEASE_PLEASE_TOKEN` を Actions のシークレットに設定します。

上流を更新するときはワークフローの `neovim/neovim` の `ref` を新しいコミット SHA に変更します。適用に失敗した場合は、その SHA のクリーンな作業ツリーで差分を調整し、`git -c diff.suppressBlankEmpty=true diff HEAD --output=terminal-width.patch -- src/nvim` でパッチを再生成します。回帰テストは [terminal_width_spec.lua](tools/neovim/terminal_width_spec.lua) で管理します。

---

## 使い方

```powershell
# ローカルの Neovim でファイルを開く
vima.exe README.md

# Neovim 設定を読み込まずに起動 (--clean 等の不明なオプションは Neovim へ転送)
vima.exe --clean README.md

# WSL 上の Neovim に接続 (ディストロ指定 / 既定ディストロ)
vima.exe --wsl Ubuntu README.md
vima.exe --wsl -- README.md

# SSH 経由でリモートの Neovim に接続
vima.exe --ssh user@editor

# 既存の Neovim RPC サーバーへアタッチ
vima.exe --server 127.0.0.1:7777
vima.exe --server \\.\pipe\vima

# 起動タイミング計測ログを出力 / GPU 初期化遅延をテスト / GPU バックエンド指定
vima.exe --log-startup-timings README.md
vima.exe --delay-gpu-init-ms 200 README.md
vima.exe --gpu warp README.md

# オプション: Resident Host モード (既定では無効)
vima.exe --daemon
vima.exe --use-daemon README.md
vima.exe --use-daemon --wait README.md
vima.exe --daemon-status
vima.exe --daemon-stop

# 設定ファイルを明示指定
vima.exe --config path\to\config.toml README.md
```

その他の GUI フラグ:
- `--nvim <bin>`: Neovim 実行ファイルを指定
- `--cwd <dir>`: ローカル Neovim の作業ディレクトリを指定し、既存ウィンドウを再利用せずに起動
- `--runtime-lua <dir>`: Lua SDK パスを上書き
- `--gpu <auto|warp|hardware>`: GPU バックエンドを選択（既定 `auto` は WARP で初回描画した後、低優先度ワーカーで作成した既定ハードウェアアダプタへスワップチェーンをちらつきなく移行。既定アダプタが Intel GPU の場合は WARP のまま。`warp` は WARP のみ、`hardware` は最初から既定ハードウェアアダプタ + WARP フォールバック。`--daemon` では `auto` も `hardware` と同様に最初からハードウェア。他アダプタの自動選択は行わない）
- `--log-startup-timings`: 起動タイミング計測 JSON を出力（`first_present_ms`、`--use-daemon` 時は `launcher_ipc_ms`、WARP からハードウェアへ移行した場合は `hw_gpu_ready_ms` 等を含む）
- `--delay-gpu-init-ms <ms>`: GPU 初期化遅延をテスト（既定 `0`）
- `--bench-auto-exit-ms <ms>`: ベンチマーク用の自動終了時間（ms）を指定
- `--bench-keys`: `--bench-auto-exit-ms` と併用し、最初の描画時と、その 1 秒後に `j` を押して、カーソル移動が画面に出るまでを計測 JSON に追加（`first_key_shown_ms` は起動から、`idle_key_latency_ms` は押してから。`keys_foreground` はウィンドウが前面だったか）
- `--single-instance` で起動すると、以後同じオプションで起動したときに既存のローカルウィンドウを復元して前面に表示します。例えば `vima.exe --single-instance a.txt` に続けて `vima.exe --single-instance b.txt c.txt` を実行すると、同じ Neovim で `b.txt` を表示し、`c.txt` もバッファ一覧に追加します。引数なしなら前面表示のみです。
- 毎回使う場合は `[startup]` に `single_instance = true` を設定します。`--new-window` でその回だけ別ウィンドウを開けます。相対パスは呼び出し元で解決し、既存セッションの作業ディレクトリは維持します。
- `--use-daemon`、`--wait`、リモート接続、起動計測、Neovim の起動オプション（`-` や `+` で始まる引数）を指定した場合は再利用しません。`--daemon-pipe` で再利用先を分けられます。
- `--daemon`: Resident Host として起動（既定無効）
- `--use-daemon`: 起動中の Resident Host があれば新規セッションを開き、なければ通常起動へフォールバック
- `--daemon-status` / `--daemon-stop`: 起動中の Resident Host の状態確認 / 終了
- `--daemon-pipe <name>`: Resident Host の名前付きパイプ名を指定（既定 `\\.\pipe\vima-host-<USERNAME>`）
- `--wait`: `--use-daemon` と併用し、起動したセッションが終了するまで待機
- `--`: 以降をすべて Neovim 引数として渡す

---

## Neovim 0.13 のマルチカーソル（試験機能）

`Q` で追加したカーソルを `guicursor` の形に合わせて表示します。メインと追加カーソルは同じタイミングで点滅します。`guicursor` の `blinkwait`、`blinkon`、`blinkoff` のいずれかが 0 のモードでは点滅しません。ブロックには細い枠を付け、通常のウィンドウでは全モードで Neovim 側の `MCursor` の塗りを一時的に消し、消灯中に追加カーソルの色が残るのを防ぎます。独自のハイライト名前空間や `winhighlight` がある場合、または複数の UI が接続中の場合は元の塗りを残します。`MCursorVisual` とキー操作は Neovim のままです。

右端の `=3× ↑1 ↓1` は、追従あり、追加カーソル 3 個、表示範囲の上と下に各 1 個を示します。左右の見切れや折りたたみ内は上下の件数に含めません。最初の位置通知が届くまで表示は開始しません。`Ctrl-L` で解除できます。Vima の補助表示を無効にするには起動時の Lua 設定に `vim.g.vima_multicursor = false` を追加します。

## 設定ファイル (`%APPDATA%\vima\config.toml`)

存在しない場合は以下の既定値で動作します。必要な項目のみ記述できます。

```toml
[font.editor]
family = "Cascadia Mono"
size_pt = 12.0
fallbacks = ["Consolas", "BIZ UDGothic", "Yu Gothic UI", "Meiryo", "Segoe UI Emoji"]

[font.terminal]
family = "Cascadia Mono"
size_pt = 12.0
fallbacks = ["Consolas", "MS Gothic"]

# 省略時はエディタ設定を使用
# [font.ui]
# family = "Segoe UI"
# size_pt = 10.0

# エディタフォントが広く描く文字を setcellwidths() で 2 セルにする
# (has('term_ignore_cellwidths') のパッチ版 Neovim のみ)。
# include / exclude は 1 文字 "※"、コードポイント "U+203B"、範囲 "①..⑳" / "U+2460..U+2473"
[cellwidths]
auto = true
include = []   # East Asian Ambiguous に加えて計測する文字
exclude = []   # フォントに関係なく 2 セルにしない文字

[connection.local]
# nvim_bin = "C:\\path\\to\\nvim.exe"  # 省略時は同梱版を優先
extra_args = []

# WSL / SSH / 既存サーバーを使う場合の例:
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
log_startup_timings = false
delay_gpu_init_ms = 0
gpu = "auto"
use_daemon = false
single_instance = false
# daemon_pipe = "\\\\.\\pipe\\vima-host-<USERNAME>"
# bench_auto_exit_ms = 1500
# runtime_lua_dir = "runtime-lua"
```

---

## Lua SDK クイックリファレンス

### ユーザーコマンド

| コマンド | 説明 |
| :--- | :--- |
| `:VimaDetachWindow [winid]` | カレント（または指定 `winid`）ウィンドウを別 OS ウィンドウへ分離 |
| `:VimaReattachWindow [winid]` | 分離したウィンドウを Neovim へ再統合 |
| `:VimaBrowserOpen [--window\|--vsplit\|--split\|--pane\|--tab\|--float] <url>` | 内蔵ブラウザで指定 URL を開く（既定 `--window`。`--vsplit` / `--split` / `--pane` / `--tab` は専用バッファ `vima://browser/<id>` として開き、別バッファへの切替で自動非表示、再表示で復活、`:bd` で終了。WebView フォーカス中は `Ctrl+\` で Neovim へフォーカスを戻せる） |
| `:VimaBrowserClose [id]` | 現在ウィンドウ（または指定 `id` / 直近）のブラウザを閉じる |
| `:VimaBrowserDetach [id]` | 埋め込みブラウザを独立 OS ウィンドウへ分離 |
| `:VimaBrowserAttach [--pane\|--vsplit\|--split\|--tab\|--float] [id]` | 独立ウィンドウ・非表示ブラウザを同一ウィンドウ内へ戻す |
| `:VimaBrowserFocus [id]` | ブラウザへフォーカスを移す（プロキシバッファに既定キーマップは無いので、必要なら `require('vima.browser').focus()` を自分でマップする） |
| `:VimaBrowserList` | 開いているブラウザ一覧を表示 |

### `require('vima.browser')` API

```lua
local browser = require("vima.browser")

-- ライフサイクル
local id, err = browser.open({
  url = "https://example.org", -- または html = "<h1>Hello</h1>", base_url = "..."
  mode = "window",             -- "window" | "pane" | "float" | "hidden"
  -- layout = "vsplit",        -- "window" | "vsplit" | "split" | "pane" | "tab" | "float"（ペイン系は専用バッファと連動）
  -- winid = 1000, bounds = { row = 1, col = 1, width = 80, height = 24 },
  -- on_anchor_lost = "hide",  -- "detach" (既定) | "hide"
  -- allow_js = false, allow_web_message = false, allowed_origins = {},
  -- on_event = function(ev) ... end,
})
browser.focus(id)
browser.hide(id)
browser.attach(id, { layout = "vsplit" }) -- または { mode = "pane", winid = vim.api.nvim_get_current_win() }
browser.detach(id)
browser.close(id)
local items = browser.list()              -- アクティブなブラウザ一覧（各要素は get() と同じフィールド）
local cur_id = browser.get_by_win(0)      -- 現在ウィンドウのブラウザ ID
local info = browser.get(id)              -- { id, mode, winid, bufnr, url, title, focused, can_go_back, can_go_forward, zoom } のコピー / nil

-- フォーカス状態
local focused_id = browser.focused()      -- WebView がキーボードフォーカスを持つブラウザ ID / nil
browser.is_focused()                      -- いずれかのブラウザがフォーカス中か
browser.is_focused(id)                    -- 指定ブラウザがフォーカス中か
browser.blur()                            -- フォーカスを Neovim へ戻す（Ctrl+\ と同等）
-- プロキシバッファでは vim.b.vima_browser_focused も同期される（statusline 用）

-- コンテンツ操作
browser.navigate(id, "https://neovim.io")
browser.set_html(id, "<h1>Local</h1>", "https://example.local")
browser.reload(id)
browser.go_back(id)
browser.go_forward(id)

-- スクロール・リンクヒント・ズーム（既定キーマップは提供しないので、必要に応じて自分でマップする）
browser.scroll(id, { dy = 3 })            -- dy > 0 下 / dy < 0 上、dx > 0 右 / dx < 0 左
browser.scroll(id, { to = "top" })        -- ページ先頭へジャンプ（"bottom" で末尾）
browser.hints(id)                         -- Vimium 風リンクヒント（Overlay Layer 描画・allow_js=false でも動作）
browser.hints(id, { only_links = true, action = function(t) ... end }) -- カスタムアクション（別分割で開く / ヤンク等）
browser.set_zoom(id, 1.5)                 -- 0.25〜5.0 にクランプ
browser.zoom(id, 0.1)                     -- 現在値からの相対変更
browser.reset_zoom(id)                    -- 1.0 に戻す

-- JS 連携・イベント購読
browser.eval_js(id, "document.title", function(result, err) end)
browser.post_message(id, { type = "ping" })
local listener_id = browser.on(id, "*", function(ev) end)
```

イベントは `User` autocmd としても発火します: `VimaBrowserNavigationStarting`, `VimaBrowserNavigationCompleted`, `VimaBrowserUrlChanged`, `VimaBrowserTitleChanged`, `VimaBrowserWebMessage`, `VimaBrowserClosed`, `VimaBrowserFocusChanged`, `VimaBrowserHistoryChanged`（`can_go_back` / `can_go_forward` 更新）, `VimaBrowserError`。フォーカス・URL・タイトル・履歴の変化時には statusline も自動で再描画されます。

### 再起動時のブラウザ

`:restart` / `:restart!` で新しい Neovim に切り替わると、埋め込みのペインとフロートは閉じます。非表示のブラウザバッファも閉じるため、閲覧中のページを残したい場合は再起動前に `:VimaBrowserDetach` で切り離してください。再起動をキャンセルした場合はそのまま残ります。

独立ウィンドウは閲覧状態を保ちますが、以前の Neovim との紐づけと Lua コールバックは失効します。新しい Neovim の `:VimaBrowserClose` からは操作できないため、閉じるにはそのウィンドウで `Ctrl+W` を押してください。

### ブラウザバッファのキーマップ設定例

`:VimaBrowserDetach` で切り離したブラウザや、最初から独立ウィンドウで開いたブラウザは、フォーカス中に `Ctrl+W` で閉じられます。このキーは GUI 側で処理し、埋め込み中には適用しません。

プロキシバッファ（`filetype = "vima-browser"`）には既定キーマップを設定していないため、必要に応じて `FileType` autocmd で定義します（`FileType` 発火時まで `require("vima.browser")` を遅延できるため、起動コストへの影響もありません）。ブラウザにフォーカス中から Neovim へ戻す操作はホスト予約の `Ctrl+\` を使います。

```lua
vim.api.nvim_create_autocmd("FileType", {
  pattern = "vima-browser",
  callback = function(ev)
    local browser = require("vima.browser")
    local function bid()
      return browser.get_by_buf(ev.buf)
    end
    local function map(lhs, fn, desc)
      vim.keymap.set("n", lhs, function()
        local id = bid()
        if id then
          fn(id)
        end
      end, { buffer = ev.buf, silent = true, desc = desc })
    end

    -- フォーカス（戻る時は Ctrl+\）
    map("i", browser.focus, "Focus browser")
    map("<CR>", browser.focus, "Focus browser")

    -- スクロール（非フォーカス時のまま閲覧）
    map("j", function(id) browser.scroll(id, { dy = 2 }) end, "Scroll down")
    map("k", function(id) browser.scroll(id, { dy = -2 }) end, "Scroll up")
    map("<C-d>", function(id) browser.scroll(id, { dy = 8 }) end, "Scroll half page down")
    map("<C-u>", function(id) browser.scroll(id, { dy = -8 }) end, "Scroll half page up")
    map("gg", function(id) browser.scroll(id, { to = "top" }) end, "Scroll to top")
    map("G", function(id) browser.scroll(id, { to = "bottom" }) end, "Scroll to bottom")
    map("h", function(id) browser.scroll(id, { dx = -2 }) end, "Scroll left")
    map("l", function(id) browser.scroll(id, { dx = 2 }) end, "Scroll right")

    -- 履歴・リロード・URL 操作・リンクヒント
    map("f", browser.hints, "Link hints")
    map("F", function(id)
      browser.hints(id, {
        only_links = true,
        action = function(target)
          if target.href then
            browser.open({ url = target.href, layout = "vsplit" })
          end
        end,
      })
    end, "Open link hint in vsplit")
    map("yf", function(id)
      browser.hints(id, {
        only_links = true,
        action = function(target)
          if target.href then
            vim.fn.setreg("+", target.href)
            vim.fn.setreg('"', target.href)
            vim.notify("Yanked: " .. target.href)
          end
        end,
      })
    end, "Yank link hint URL")
    map("H", browser.go_back, "Browser back")
    map("L", browser.go_forward, "Browser forward")
    map("r", browser.reload, "Reload page")
    map("o", function(id)
      local info = browser.get(id)
      vim.ui.input({ prompt = "URL: ", default = info and info.url or "https://" }, function(url)
        if url and url ~= "" then
          browser.navigate(id, url)
        end
      end)
    end, "Open URL")
    map("yy", function(id)
      local info = browser.get(id)
      if info and info.url ~= "" then
        vim.fn.setreg("+", info.url)
        vim.fn.setreg('"', info.url)
        vim.notify("Yanked: " .. info.url)
      end
    end, "Yank URL")

    -- ズーム・別ウィンドウ化
    map("+", function(id) browser.zoom(id, 0.1) end, "Zoom in")
    map("-", function(id) browser.zoom(id, -0.1) end, "Zoom out")
    map("0", browser.reset_zoom, "Reset zoom")
    map("d", browser.detach, "Detach browser to OS window")
  end,
})
```

### EmmyLua / LuaLS 補完

`runtime-lua/lua/vima/*.lua` には EmmyLua 型注釈（`vima`, `vima.browser`, `vima.browser.OpenOpts`, `vima.browser.Info` 等）を付与しています。`lazydev.nvim` を使っている環境では `runtimepath` 上の `runtime-lua` が自動解決されます（`emmylua_ls` の場合は `settings.emmylua = vim.NIL` にして `settings.Lua` 側を使うと `lazydev.nvim` の動的 `Lua.workspace.library` がそのまま効きます）。`lazydev.nvim` を使わない場合のみ `workspace.library` に `runtime-lua` を追加してください。
