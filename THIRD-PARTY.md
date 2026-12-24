# Vima の配布物と第三者の権利表示

Vima の独自コードと Neovim パッチの独自の追加部分には [MIT ライセンス](LICENSE) を適用します。既存のコード、データ、ライブラリの権利表示とライセンスはそれぞれの提供元に従います。

## Windows 版の同梱物

- Rust の依存クレートと各バージョンの権利表示は [Rust.txt](licenses/Rust.txt) に収録しています。MIT と Apache-2.0 の選択が可能な場合は MIT を選択しています。
- [WebView2.txt](licenses/WebView2.txt) は Microsoft WebView2 SDK のローダーに関する表示です。ブラウザー本体は Windows 側の WebView2 Runtime を使用します。
- 文字幅テーブルは [Unicode 18.0.0 の EastAsianWidth.txt](https://www.unicode.org/Public/18.0.0/ucd/EastAsianWidth.txt) を抽出・加工して生成しています。[Unicode ライセンス](licenses/Unicode.txt)が適用されます。
- Neovim のライセンスは Windows 配布物の `Neovim-LICENSE.txt` と[上流の原文](https://github.com/neovim/neovim/blob/ffbd283ed50a733f1180eafa249f66387f8ddab8/LICENSE.txt)を参照してください。ランタイムの個別の権利表示は各ファイルに残しています。[Neovim-dependencies.txt](licenses/Neovim-dependencies.txt) にライブラリ、パーサー、付属ツールのライセンスを収録しています。

## 変更した Neovim の再ビルド

Vima は [Neovim ffbd283](https://github.com/neovim/neovim/tree/ffbd283ed50a733f1180eafa249f66387f8ddab8) に変更を加えています。端末の文字幅計算をエディターの設定から分離し、機能検出用に `has('term_ignore_cellwidths')` を追加しました。`:version` と起動画面には `Vima modified` と表示します。変更箇所は Windows 配布物の `tools/neovim/terminal-width.patch` に収録しています。

Neovim は GNU gettext の libintl、GNU libiconv、unibilium、LibXDiff を利用しています。これらのライブラリを変更して再リンクできます。[同じリリース](https://github.com/hat0uma/vima/releases) の `neovim-source.zip` に、変更前の Neovim（`src/xdiff` を含む）、パッチ、および前者 3 件のソースアーカイブを収録しています。Neovim のビルド設定と依存関係の URL・ハッシュは `neovim/cmake.deps` 内にあります。

ソース ZIP を展開した場所で、Git、CMake、Ninja を使用できる x64 MSVC 開発者用 PowerShell から以下を実行します。その他の依存関係の取得にはネットワーク接続が必要です。

```powershell
Set-Location neovim
git apply ../terminal-width.patch
New-Item -ItemType Directory -Force .deps/build | Out-Null
Copy-Item ../downloads .deps/build/ -Recurse
cmake -S cmake.deps -B .deps -G Ninja -DCMAKE_BUILD_TYPE=RelWithDebInfo
cmake --build .deps
cmake -S . -B build -G Ninja -DCMAKE_BUILD_TYPE=RelWithDebInfo "-DCMAKE_C_FLAGS=/DWIN32 /D_WINDOWS /utf-8"
cmake --build build
cmake --install build --prefix "$PWD/dist"
```

ライブラリを変更する場合は、初回の CMake 実行前に該当アーカイブを展開し、変更後に同じディレクトリ構成で再圧縮します。`cmake.deps/deps.txt` の該当する URL を変更版のローカルファイルに、SHA256 をそのファイルのハッシュに差し替えてください。再ビルドした `dist/bin/nvim.exe` は Vima の `--nvim` オプションで指定できます。
