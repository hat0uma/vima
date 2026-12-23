# AGENTS.md

Vima の開発・変更時に維持すべき設計上の不変条件と検証手順です。

## 起動性能・低レイテンシ（最優先）

- **非常駐コールドスタートを最優先する**: 既定（`use_daemon = false`）で `vima.exe <file>` を起動し、本文が表示されて最初のキー入力が反映されるまでのレイテンシを最重要指標とする。
- **起動クリティカルパスを直列化しない**: `nvim --embed` の起動および `nvim_ui_attach` の送信を、D3D11 / Direct2D / DirectComposition の初期化、DirectWrite メトリクス計測、`ShowWindow` 完了でブロックしない。GPU 準備が完了したら次の更新を待たずに受信済みの最新 `flush` 状態を描画する。
- **WebView2 の完全遅延初期化**: 許可済みの初回ブラウザ要求があるまで WebView2 の Environment / Controller を生成せず、WebView2 プロセス数を 0 に保つ。起動後のアイドル先読みもしない。ローカル起動時に GUI 本体が外部ネットワーク通信を開始しない。
- **`runtime-lua/plugin/vima.lua` をゼロコストに保つ**: このファイルは起動時に読み込まれるため、`require("vima")`、RPC 送信、WebView2 初期化を行わない（ユーザーコマンド登録のみ）。
- **イベント駆動描画**: Neovim の `flush`・IME・点滅・リサイズ・DPI 変更など必要な更新時のみ描画する。入力も更新もないアイドル状態では不要な `Present` を出さない。
- **起動時優先度昇格の復元**: 起動時の一時的な優先度昇格（`ABOVE_NORMAL_PRIORITY_CLASS` + EcoQoS 無効）は初回描画 / 初回 `flush` で必ず元に戻し、`:terminal` や LSP に引き継がせない。

## セル幅・描画の不変条件

- **セル幅は Neovim が決める**: グリッドは常に等幅（`col * cell_w`、逆変換は整数除算の O(1)）とし、GUI 側で端末エミュレータ的な幅再計算や行ごとの座標表・行高変更を導入しない。
- **自動 `setcellwidths()` の適用境界**: パッチ版 Neovim（`has('term_ignore_cellwidths')`）でのみ適用し、標準 Neovim や WSL / SSH 先では変更しない。ユーザー自身の `setcellwidths()` を優先し、`'listchars'` / `'fillchars'` に使われている文字は対象外とする。初回計測は別スレッドで行い初回描画を待たせない。
- **はみ出しグリフ**: セル幅を超える 1 セルグリフ（Nerd Font アイコン等）は切り詰めずにセル原点から描画する。

## アーキテクチャと接続境界

- **クレート分離**: OS 非依存ロジックは `crates/gui-core`、抽象トレイトは `crates/gui-platform`、Windows 固有実装（Win32 / DirectComposition / D3D11 / Direct2D / DirectWrite / WebView2 / IMM32）は `crates/gui-win32` に保つ。
- **スレッド分離**: Win32 UI スレッド（STA）を RPC I/O や描画待ちでブロックしない。Neovim との msgpack-RPC とグリッド状態更新は専用スレッドで処理し、UI スレッドへ通知する。
- **`:restart` の整合性**: GUI プロセス・メイン HWND・GPU デバイスを維持したまま、旧チャネル終了 → `listen_addr` のローカル検証 → `nvim_chan_set` → `nvim_ui_attach` の順で再接続する。接続世代を更新し、旧入力・旧 Lua コールバック・埋め込み/非表示ブラウザを確実に失効・終了させる。

## 検証コマンド

```powershell
# Rust ユニットテスト
cargo test --workspace

# パッチ版 Neovim を使った結合テスト（未設定時は PATH の nvim）
$env:VIMA_TEST_NVIM = "C:\path\to\nvim.exe"
cargo test -p gui-core --test grid_live_integration

# Lua SDK ヘッドレステスト
nvim --headless --clean -u NONE -l runtime-lua/tests/run_tests.lua
```

起動処理・描画・入力経路・`runtime-lua/plugin/vima.lua` を変更した場合は、起動時間とキー入力遅延の退行を確認する。

```powershell
pwsh -File tools/bench_compare.ps1 -Head target/release/vima.exe -Scenario config
pwsh -File tools/bench_compare.ps1 -Base path\to\base\vima.exe -Head target/release/vima.exe
```
