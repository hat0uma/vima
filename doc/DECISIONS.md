# Phase 0 技術決定事項・実機検証結果（DECISIONS）

- **作成日**: 2026-12-15
- **対象**: [REQUIREMENTS.md](file:///C:/Users/hat0uma/Documents/vima/doc/REQUIREMENTS.md) 第 8 節「実装前に確定する事項と参照資料」の正式確定版

本文書は、Phase 0 で実機環境に対して検証した前提条件・クレート固定・Neovim プロトコル挙動の確定事項を記録する。

---

## 1. ターゲット OS ベースライン

- **対応下限 OS**: Windows 10 Version 2004 (Build 19041) 以降 / Windows 11
- **ターゲットトリプル**: `x86_64-pc-windows-msvc`
- **検証済み環境**: Windows 11 26H2 (Build 26300)

---

## 2. WebView2 Runtime ベースライン

- **ランタイム種別**: Evergreen WebView2 Runtime
- **検証済みバージョン**: `158.0.4370.61`
- **ローダー**: `webview2-com = "=0.39.1"` による `WebView2Loader` 静的リンク
- **遅延初期化方針**: NFR-4 / T10 に従い、許可済みの初回ブラウザ要求までは WebView2 Environment / Controller を生成せず、ブラウザ未使用時の WebView2 プロセス生成数を `0` に保つ。

---

## 3. Rust ツールチェーン・クレート固定

- **Rust バージョン**: `1.100.1`
- **主要クレート固定バージョン**:
  - `windows = "=0.62.2"`
  - `windows-core = "=0.62.2"`
  - `windows-numerics = "=0.3.1"`
  - `webview2-com = "=0.39.1"`
  - `rmpv = "=1.3.1"`
  - `serde = "=1.0.230"`
  - `toml = "=1.2.3"`
  - `log = "=0.4.35"`
- **検証済み事項**:
  - 依存ツリー全体で `windows-core` が単一バージョン（`0.62.2`）に解決されること。
  - ハードウェア D3D11 + DirectComposition + Waitable SwapChain（`DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT`）+ DirectWrite + WebView2 `ICoreWebView2CompositionController` の組み合わせが動作すること。
  - 静的 CRT（static CRT）オプションビルドが成立すること。

---

## 4. ターゲット Neovim ベースラインと互換境界

- **検証済みターゲット版**: `NVIM v0.13.0-dev-2206+gffbd283ed5`（API level 15）
  - FR-5（`:restart`、API level 14 以降の `restart` UI イベント、API level 15 以降の `nvim_chan_set`、Windows 名前付きパイプ `//./pipe/nvim.<pid>.0`）の完全動作を検証済み。
- **旧版との互換境界**:
  - Neovim 0.11+ のうち `:restart` や `nvim_chan_set` を持たない版では、GUI 側で `:restart` コマンドの上書きや独自の強制再起動代替を行わない（FR-5 準拠）。

---

## 5. 実機検証済みプロトコル挙動（Ground Truth）

### 5.1 FR-5 `:restart` の挙動と再接続シーケンス

1. **名前付きパイプのパス形式とビジー待機**:
   - `restart` UI イベントの `listen_addr` はスラッシュ区切り（`//./pipe/nvim.<pid>.0`）で通知される。
   - GUI 側は `//./pipe/` または `\\.\pipe\` プレフィックスを検証してローカルパイプであることを確認し、`CreateFileW` で `ERROR_PIPE_BUSY`（231）が返った場合は `WaitNamedPipeW` で待機する。
2. **重要事項（イベント発火タイミングと確認プロンプト）**:
   - Neovim は未保存バッファの確認（`:qall`）を完了する**前**に新サーバーを起動し、`["restart", listen_addr, chan_config]` を送信する。
   - `E37` で `:qall` が中断された場合や、`set confirm` により確認プロンプトが開いた場合、旧チャネルは開いたままとなりユーザーからのキー入力を引き続き必要とする。なお、Neovim 0.13-dev の実機検証では、確認プロンプト中の UI モードは `mode_change` で `"r?"` ではなく `"cmdline_normal"` として通知される。
   - ユーザーが確認プロンプトでキャンセルした場合（または `E37` 等で中断された場合）、旧サーバーは起動済みの新サーバーを終了し、`v:exitreason` を `""` にリセットする。`mode_change` だけではキャンセルを判別できないため、`gui-core` は `restart`・エラー・`mode_change` イベント後にバックグラウンドで `v:exitreason` を確認してキャンセルを検知する。
   - したがって GUI は、`restart` イベント受信時点で即座に再接続へ移らず、**保留中の再起動情報として記録して確認プロンプトへの入力が可能な状態を維持し、旧チャネルが閉じて再接続を開始した時点でのみ入力を停止して、受信済み UI イベントをすべて処理し終えた後に新サーバーへ再接続する**。
3. **設定復元とチャネル ID**:
   - `nvim_chan_set(0, chan_config)` は `nvim_ui_attach` の前に呼び出し可能であり、`detach=false` の復元に必須である。
   - `nvim_set_client_info` の内容は再起動を跨いで引き継がれないため、再接続後に再送する。
   - 再起動後はチャネル ID が変わるため、`nvim_exec_lua` 経由で Lua SDK へ新しいチャネル ID を明示的に渡す。

### 5.2 FR-3 `ext_multigrid` ウィンドウ外部化・復帰の挙動

- Neovim 0.13-dev において、`nvim_win_set_config(winid, {external=true, width, height})` は**フロートウィンドウと通常分割ウィンドウの両方**で成功し、`winid`、`grid`、未保存バッファ、実行中の端末ジョブがそのまま維持される。
- 分割ウィンドウへの復帰は `nvim_win_set_config(winid, {split=..., win=<non-float winid>})` で成功する。この際、`Cannot split a floating window` エラーを避けるため、非フロートウィンドウの `win` ハンドルを明示的に渡すことが必須である。
- フロートウィンドウへの復帰は `nvim_win_set_config(winid, {relative=..., row, col, width, height})` で成功する。
- 最後の通常ウィンドウの外部化は `Cannot change last window into float` で失敗する（仕様どおり拒否として扱う）。
- `nvim_win_set_config` による外部化に対応しない旧版向けには、`nvim_open_win` によるフォールバック経路を必要に応じて維持する。

### 5.3 FR-1 セル幅・UI イベントの挙動

- UI イベント内の `win` ハンドルは msgpack `Ext(1, encoded_int)` としてエンコードされる。
- `msg_set_pos` はアタッチ時に一度だけ `grid=0` を送信する（描画対象外として無視する）。
- `setcellwidths()` の変更は `option_set` UI イベントを発火しないため、Lua SDK 側で `vim.fn.getcellwidths()` を確認して前提崩れを検知する。
- Neovim 0.13 は `grid_line` の末尾に繰り返し回数 0 のセル（`[" ", 0, 0]`）を送る。列を占有しないが行全体は有効なので、拒否せず受理する（拒否すると statusline・コマンドライン行が更新されない）。
- **後続空白へのはみ出し（FR-1 の補足）**: 1 セル文字の `advance` が `cell_w` を超えても、直後のセルが空白 `" "` なら超過分（最大 1 セル）をその空白へはみ出して描き、後続セルを右へ送らない。行番号・サイン・折りたたみ列（`statuscolumn`）の Nerd Font アイコン（Symbols Nerd Font Mono は送り幅 1em = 半角 2 セル）は必ず空白が続くため、送ると「アイコンのある行だけ本文が 1 セルずれる」状態になり、上下の行と縦が揃わなかった。端末と同じ描き方で、直後が空白でない場合（例 `A①あB`）は従来どおり拡張する。gutter 範囲（`textoff`）を Lua から同期する案は、`signcolumn=auto` 等の幅変化にイベントがなく取りこぼすため採らない。
- **行末の塗りつぶし帯のクリップ（FR-1 幅の決定 3 の補足）**: 拡張で右端からはみ出す末尾セルは「既定背景の未使用空白」に加え、行末まで続く同一ハイライトの空白帯（`cursorline` など）で、その帯がクリップ後も左側に残る場合もクリップできる。既定背景に限ると `cursorline` が行末まで塗るため、カーソル行だけ常に厳密等幅に戻り、見ている行で `①`・`※` が後続文字に重なっていた。帯がクリップで消える場合（末尾 1 セルだけの色付きセル等）や、帯と異なる色の空白（`colorcolumn` 等）が含まれる場合は従来どおり厳密等幅に戻す。

---

## 6. ターゲット IME ベースライン

- **検証対象 IME**: Microsoft Japanese IME（MS-IME）
- **MVP 実装方式**: IMM32 を用いたプリエディット自前描画および `ImmSetCandidateWindow`（`CFS_EXCLUDE`）による候補ウィンドウ追従。
- **抽象化境界**: `gui-platform::PreeditState` 越しに描画層・入力層を分離し、将来の TSF（`ITextStoreACP`）への差し替えを可能にする。

---

## 7. 命名・構成・設定ファイルの確定事項

- **実行バイナリ名**: `vima.exe`
- **ワークスペースクレート構成**:
  - `gui-core`: OS 非依存ロジック（msgpack-RPC、`ext_multigrid` 状態、Hybrid Elastic `col_x`、`PreeditState`、入力正規化、ブラウザ論理モデル）
  - `gui-platform`: 抽象トレイト群（`FontMetrics`、`SurfaceCompositor`、`WebViewHost`、`WindowManager`、`PreeditState` 等）
  - `gui-win32`: Windows 実装（Win32、DirectComposition、D3D11/D2D/DirectWrite、WebView2、IMM32）
- **Lua SDK モジュール名**: `require('vima')`
- **設定解決経路**: `%APPDATA%\vima\config.toml`（TOML 設定）+ CLI フラグ + Neovim `guifont`

---

## 8. Phase 3 以降: 起動並列化・GPU アダプタ選定・Resident Host モード

- **GPU アダプタ選定（`startup.gpu` / `--gpu`）**:
  - 実機検証において、RTX 5070 Ti と Intel iGPU の混在環境で Intel iGPU 上の `CreateSwapChainForComposition` が約 582 ms を要することが確認された。
  - この composition swapchain 遅延による回帰を防ぐため、アダプタの明示的な自動切り替えは行わず、既定ハードウェアアダプタ + WARP フォールバック（`GpuPreference::Auto`）を維持し、必要時のみ `--gpu warp`（`GpuPreference::Warp`）を選択できる構成とした。
  - **WARP → ハードウェア ホットスワップ（`--gpu auto` 既定、非常駐モード）**: `IDCompositionDevice` を D3D デバイス非依存（`DCompositionCreateDevice2(NULL)`）で作成し、初回描画は作成の速い WARP デバイスで行う。初回 Present 後に `THREAD_PRIORITY_BELOW_NORMAL` のワーカーで既定ハードウェアアダプタのデバイスを作成し、UI スレッドで各ウィンドウのスワップチェーンだけを新デバイス上に作り直す。DirectComposition ターゲット・ビジュアルツリー（WebView2 の埋め込みビジュアルを含む）は維持し、新スワップチェーンに現在のフレームを描画・Present してから `SetContent` + `Commit` で一括で切り替えるため、ちらつきはなく `idle_presents` にも数えない。完了時刻は `hw_gpu_ready_ms` として記録する。既定アダプタが Intel の場合は上記遅延を避けるため WARP のまま移行しない。`--gpu hardware` は従来どおり最初からハードウェア（WARP フォールバック）、`--gpu warp` は WARP 固定、Resident Host は常に最初からハードウェア（WARP フォールバック）とする。
- **投機的 `nvim_ui_attach` とグリッドサイズキャッシュ**: 前回起動時の (ウィンドウサイズ, システム DPI, エディタフォント) → (cols, rows) を `%LOCALAPPDATA%\vima\grid-cache.txt` にベストエフォートで保存し、Neovim 起動直後（フォント読み込み・ウィンドウ作成前）にその値で `nvim_ui_attach` を送る。実測値と異なる場合のみ `nvim_ui_try_resize` を送り、キャッシュを更新する。Resident Host では常駐中の DirectWrite で事前に実測する。
- **Windows 上の `LC_ALL=C` 注入**: ローカル Neovim 起動時、ユーザーが `LC_ALL` を設定していない場合のみ `LC_ALL=C` と `VIMA_LC_ALL_INJECTED=1` を与えて起動を短縮し、Lua SDK の `vima._attach` で両方を削除して端末・`:!`・`:restart` へ元の環境を引き継ぐ。
- **起動中のみの優先度ブースト（P コア優先・EcoQoS 無効）**: ハイブリッド CPU で起動クリティカルなスレッドが E コアや EcoQoS に回されるのを避けるため、起動中だけプロセスを昇格し、完了時に必ず戻す。
  - `vima.exe`（非常駐モードのみ）: `run_normal()` の先頭、`SessionHandle` と GPU 初期化ワーカーの生成前に RAII ガード `StartupBoost`（`crates/gui-win32/src/startup_boost.rs`）を取得する。起動時の優先度クラスが `NORMAL` / `BELOW_NORMAL` / `IDLE` の場合のみ `ABOVE_NORMAL_PRIORITY_CLASS` へ上げ（`HIGH` / `REALTIME` は変更しない）、`SetProcessInformation(ProcessPowerThrottling, {ControlMask: EXECUTION_SPEED, StateMask: 0})` で EcoQoS をベストエフォートで無効化する。初回描画（いずれかのセッションの `first_drawn`）で `release()` し、GPU 昇格ワーカー開始前に元の優先度クラスと `{ControlMask: 0, StateMask: 0}`（システム判断）へ戻す。描画前の終了・エラー時は `Drop` で同じ復元を行う。
  - ローカル `nvim --embed`（`ConnectionTarget::Local` のみ。WSL / SSH の中継プロセスや既存サーバー接続は対象外）: `CREATE_NO_WINDOW | ABOVE_NORMAL_PRIORITY_CLASS` で生成し、子プロセスハンドルに同じ EcoQoS 無効化を適用する。`Session::on_flush()` が `RpcClient::restore_normal_priority()` を呼び、`NORMAL_PRIORITY_CLASS` とシステム判断の EcoQoS へ戻す。復元は `ChildGuard` 内の `AtomicBool` で冪等とし、ハンドルは `Child` を所有する `ChildGuard` が保持するため、閉じたハンドルに触れることはない。毎 `flush` で呼ぶため `:restart` 後の新しい Neovim も最初の `flush` で復元される。以降 Neovim が生成する `:terminal` / LSP 等は通常優先度で動作する（`ABOVE_NORMAL` は子プロセスへ継承されない）。
  - Resident Host（`--daemon`）プロセスは常駐するため昇格しない。各セッションの `nvim --embed` のみ最初の `flush` までブーストされる。
- **MSVC `/DELAYLOAD`**: `vima.exe` が直接インポートする重い DLL（`d3d11`/`d2d1`/`dcomp`/`dwrite`/`ole32`/`oleaut32`/`imm32`/`ws2_32`）を遅延ロードし、`main` 以前のローダー処理を削減する（`crates/gui-win32/build.rs`）。
- **非常駐起動の並列化（T9 互換維持）**:
  - `nvim --embed` の起動および `D3D11CreateDevice` バックグラウンドワーカーを先行させ、初期 DirectWrite メトリクス計測や `ShowWindow` 完了を待たずに並列進行させることで、T9（`vima.exe` 単独・非遅延起動）互換のまま起動時間を短縮した。
  - 計測テレメトリには `first_present_ms`（Neovim コンテンツを含む初回 `Present`）を追加している。
- **オプションの Resident Host モード（`--daemon` / `--use-daemon`）**:
  - [REQUIREMENTS.md](file:///C:/Users/hat0uma/Documents/vima/doc/REQUIREMENTS.md) §4.5 に従い、`startup.use_daemon` は既定 `false`（非常駐起動が既定）とする。
  - ホストはユーザーごとのローカル名前付きパイプ `\\.\pipe\vima-host-<USERNAME>`（`FILE_FLAG_FIRST_PIPE_INSTANCE` により単一ホストを保証、`--daemon-pipe` / `startup.daemon_pipe` で変更可能）で待機し、4 バイト little-endian 長プレフィックス付き msgpack フレーム（最大 16 MiB）で `launch` / `status` / `stop` を処理する。
  - WebView2 は Resident Host 内でも引き続き完全遅延初期化とし、ブラウザ未使用セッションでは生成しない。
  - 各起動は独立した新規 `nvim --embed` セッションとして生成し、クライアントの作業ディレクトリ（`cwd`）継承およびセッション単位の `FontConfig` / `guifont` 状態分離を維持する。
  - `--use-daemon` 時の起動計測値（`launcher_ipc_ms` を含む）は、非常駐 NFR-4 の計測値とは分離して評価する。
