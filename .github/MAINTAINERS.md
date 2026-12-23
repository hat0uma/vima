# メンテナ向けガイド

## リリース・運用ポリシー

- **外部 PR のワークフロー承認**: 外部コントリビューターからの PR に対する GitHub Actions 実行は承認制（`all_external_contributors`）とします。承認前にワークフロー定義に加えてビルドスクリプトやテストの差分も確認してください。書き込み権限は `main` への push 後のリリース処理に限定します。
- **ライセンス・権利表示の同期**: 依存関係を更新した場合は [THIRD-PARTY.md](../THIRD-PARTY.md) と [licenses/](../licenses/) を合わせて更新してください。Rust はロック済みクレートの配布物、Neovim は固定コミットの `cmake.deps/deps.txt` と同梱ソース、WebView2 はローダーと同一バージョンの NuGet パッケージの LICENSE / NOTICE を参照します。
- **ソース同梱の整合性**: リリースには配布バイナリと同じコミットから生成した `neovim-source.zip` を添付します。

## CI と Release Please

[Vima Windows](workflows/neovim.yml) は通常 PR ではテスト（`test`）・リリースビルド（`build`）・性能比較（`perf`）を実行し、リリース PR マージ時と手動実行（`workflow_dispatch`）時にパッケージ作成（ZIP・インストーラー）と起動検証を行います。

- `main` へ push されると [Release Please](../release-please-config.json) が Conventional Commits（`feat:`、`fix:`、`feat!:` 等）を集計してリリース PR を作成・更新します。
- リリース PR で `CHANGELOG.md` とバージョンを確認してマージすると、ドラフト状態の GitHub Release を作成したうえで `build` / `test` / パッケージ作成・起動検証を実行し、すべて通過してから成果物（`vima-win64.zip`、`vima-win64-setup.exe`、`neovim-source.zip`）を添付して公開します。手動でタグを作成する必要はありません。
- 既定の `GITHUB_TOKEN` を使う場合は、リポジトリの Settings → Actions → General → Workflow permissions で `Allow GitHub Actions to create and approve pull requests` を有効にします（自動承認・自動マージは行いません）。専用トークンを使う場合は、Contents・Pull requests・Issues の書き込み権限を持つ `RELEASE_PLEASE_TOKEN` を Actions シークレットに設定します。

## ローカルパッケージング

x64 MSVC 開発者用 PowerShell 7 から実行します。

```powershell
# ポータブル ZIP の作成と起動検証 (target\vima-win64.zip)
./tools/package-win64.ps1

# 同じ ZIP からインストーラーを生成 (Inno Setup の ISCC.exe が PATH に必要)
./tools/build-installer.ps1
```

## パッチ版 Neovim の上流更新

1. [ワークフロー](workflows/neovim.yml) 内の `neovim/neovim` の `ref` を新しいコミット SHA に更新します。
2. [terminal-width.patch](../tools/neovim/terminal-width.patch) の適用に失敗した場合は、その SHA のクリーンな作業ツリーで差分を調整し、パッチを再生成します。
   ```powershell
   git -c diff.suppressBlankEmpty=true diff HEAD --output=terminal-width.patch -- src/nvim
   ```
3. 回帰テストは [terminal_width_spec.lua](../tools/neovim/terminal_width_spec.lua) で管理しています。
4. [THIRD-PARTY.md](../THIRD-PARTY.md) の上流コミット SHA や依存ライセンスも合わせて更新してください。

## East Asian Ambiguous テーブルの再生成

Unicode バージョンを更新する際は以下でテーブルを再生成します。

```powershell
curl -o EastAsianWidth.txt https://www.unicode.org/Public/18.0.0/ucd/EastAsianWidth.txt
nvim -l tools/gen_ambiguous_widths.lua EastAsianWidth.txt crates/gui-core/src/cellwidths/ambiguous.rs
```

## 起動時間・キー遅延ベンチマーク

```powershell
# 起動時間ベンチマーク (30 回計測)
pwsh -File tools/bench_startup.ps1 -Clean -Runs 30

# 初回描画と起動直後・待機中のキー入力応答を計測（前面のターミナルから実行）
pwsh -File tools/bench_compare.ps1 -Head target/release/vima.exe -Scenario config

# 2 つのビルドを交互に起動して比較（PR では CI が base ブランチとの比較をコメント）
pwsh -File tools/bench_compare.ps1 -Base path\to\old\vima.exe -Head target/release/vima.exe
```

計測・デバッグ用フラグ（`vima.exe`）:
- `--log-startup-timings`: 起動計測 JSON（`hwnd_shown_ms`, `nvim_spawned_ms`, `attach_sent_ms`, `first_flush_ms`, `gpu_ready_ms`, `first_present_ms`, `hw_gpu_ready_ms`, `launcher_ipc_ms` 等）を出力
- `--delay-gpu-init-ms <ms>`: GPU 初期化遅延を模擬（既定 `0`）
- `--bench-auto-exit-ms <ms>`: 指定ミリ秒後に自動終了
- `--bench-keys`: `--bench-auto-exit-ms` と併用し、初回描画時と 1 秒後の `j` 入力が描画されるまでの時間（`first_key_shown_ms`, `idle_key_latency_ms`, `keys_foreground`）を計測 JSON に追加
- `--runtime-lua <dir>`: Lua SDK の読み込み先ディレクトリを上書き
