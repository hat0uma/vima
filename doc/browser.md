# 内蔵ブラウザ（WebView2）

Vima は Microsoft Edge WebView2 を DirectComposition 上に合成し、Neovim の分割ペイン、フロート、または独立した OS ウィンドウとして Web ページを表示できます。ブラウザ機能を呼び出すまで WebView2 は初期化されないため、未使用時の起動コストやメモリ消費は発生しません。

## コマンド

| コマンド | 説明 |
| :--- | :--- |
| `:VimaBrowserOpen [--window\|--vsplit\|--split\|--pane\|--tab\|--float] <url>` | 指定 URL を開く（既定: `--window`） |
| `:VimaBrowserClose [id]` | 現在ウィンドウ（または指定 `id` / 直近）のブラウザを閉じる |
| `:VimaBrowserDetach [id]` | 埋め込みブラウザを独立 OS ウィンドウへ分離 |
| `:VimaBrowserAttach [--pane\|--vsplit\|--split\|--tab\|--float] [id]` | 独立・非表示のブラウザを Neovim 内へ戻す |
| `:VimaBrowserFocus [id]` | ブラウザへキーボードフォーカスを移す |
| `:VimaBrowserList` | 開いているブラウザ一覧を表示 |

- `--vsplit` / `--split` / `--pane` / `--tab` で開いたブラウザは専用バッファ（`vima://browser/<id>`、`filetype = "vima-browser"`）と連動します。別バッファへ切り替えると自動非表示になり、再表示で復活し、`:bd` で閉じられます。
- WebView にフォーカスしている状態から Neovim へ戻すには `Ctrl+\` を押します。
- `:VimaBrowserDetach` で分離したウィンドウや `--window` で開いた独立ウィンドウは、フォーカス中に `Ctrl+W` で閉じられます（埋め込みペイン・フロートには適用されません）。

## Lua API (`require("vima.browser")`)

```lua
local browser = require("vima.browser")

-- ライフサイクル
local id, err = browser.open({
  url = "https://example.org", -- または html = "<h1>Hello</h1>", base_url = "..."
  mode = "window",             -- "window" | "pane" | "float" | "hidden"
  -- layout = "vsplit",        -- "window" | "vsplit" | "split" | "pane" | "tab" | "float"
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
local items = browser.list()              -- アクティブなブラウザ一覧
local cur_id = browser.get_by_win(0)      -- 現在ウィンドウのブラウザ ID
local info = browser.get(id)              -- { id, mode, winid, bufnr, url, title, focused, can_go_back, can_go_forward, zoom } / nil

-- フォーカス状態
local focused_id = browser.focused()      -- WebView がフォーカスを持つブラウザ ID / nil
browser.is_focused()                      -- いずれかのブラウザがフォーカス中か
browser.is_focused(id)                    -- 指定ブラウザがフォーカス中か
browser.blur()                            -- フォーカスを Neovim へ戻す（Ctrl+\ と同等）
-- プロキシバッファでは vim.b.vima_browser_focused も同期されます（statusline 用）

-- コンテンツ操作
browser.navigate(id, "https://neovim.io")
browser.set_html(id, "<h1>Local</h1>", "https://example.local")
browser.reload(id)
browser.go_back(id)
browser.go_forward(id)

-- スクロール・リンクヒント・ズーム
browser.scroll(id, { dy = 3 })            -- dy > 0 下 / dy < 0 上、dx > 0 右 / dx < 0 左
browser.scroll(id, { to = "top" })        -- ページ先頭へジャンプ（"bottom" で末尾）
browser.hints(id)                         -- Vimium 風リンクヒント（allow_js = false でも動作）
browser.hints(id, { only_links = true, action = function(target) ... end })
browser.set_zoom(id, 1.5)                 -- 0.25〜5.0 にクランプ
browser.zoom(id, 0.1)                     -- 現在値からの相対変更
browser.reset_zoom(id)                    -- 1.0 に戻す

-- JS 連携・イベント購読
browser.eval_js(id, "document.title", function(result, err) end)
browser.post_message(id, { type = "ping" })
local listener_id = browser.on(id, "*", function(ev) end)
```

### イベント (`User` autocmd)

ブラウザの状態変化は以下の `User` autocmd としても発火します。フォーカス・URL・タイトル・履歴の変化時は statusline も自動で再描画されます。

- `VimaBrowserNavigationStarting`
- `VimaBrowserNavigationCompleted`
- `VimaBrowserUrlChanged`
- `VimaBrowserTitleChanged`
- `VimaBrowserWebMessage`
- `VimaBrowserClosed`
- `VimaBrowserFocusChanged`
- `VimaBrowserHistoryChanged`（`can_go_back` / `can_go_forward` 更新）
- `VimaBrowserError`

## `:restart` 時の挙動

`:restart` / `:restart!` で新しい Neovim に切り替わると、埋め込みのペイン・フロートおよび非表示のブラウザバッファは閉じます。閲覧中のページを残したい場合は再起動前に `:VimaBrowserDetach` で独立ウィンドウへ切り離してください（再起動をキャンセルした場合はそのまま残ります）。

独立ウィンドウは閲覧状態を維持しますが、以前の Neovim との紐づけと Lua コールバックは失効します。再起動後の Neovim から `:VimaBrowserClose` では操作できないため、閉じる場合はそのウィンドウで `Ctrl+W` を押してください。

## キーマップ設定例

プロキシバッファ（`filetype = "vima-browser"`）には既定キーマップを設定していないため、必要に応じて `FileType` autocmd で定義します。`FileType` 発火時まで `require("vima.browser")` を遅延できるため、起動時間にも影響しません。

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

    -- リンクヒント・履歴・リロード・URL 操作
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

## EmmyLua / LuaLS 補完

`runtime-lua/lua/vima/*.lua` には EmmyLua 型注釈（`vima`, `vima.browser`, `vima.browser.OpenOpts`, `vima.browser.Info` 等）を付与しています。`lazydev.nvim` を使っている環境では `runtimepath` 上の `runtime-lua` が自動解決されます（`emmylua_ls` の場合は `settings.emmylua = vim.NIL` にして `settings.Lua` 側を使うと `lazydev.nvim` の動的 `Lua.workspace.library` が効きます）。`lazydev.nvim` を使わない場合のみ `workspace.library` に `runtime-lua` を追加してください。
