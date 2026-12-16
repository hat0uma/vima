-- Automated headless test suite for Vima runtime-lua SDK.
-- Run with:
--   nvim --headless --clean -u NONE -l runtime-lua/tests/run_tests.lua

local function get_runtime_lua_root()
  local src = debug.getinfo(1, "S").source
  if src:sub(1, 1) == "@" then
    src = src:sub(2)
  end
  local full = vim.fn.fnamemodify(src, ":p")
  -- <root>/tests/run_tests.lua -> <root>
  return vim.fn.fnamemodify(full, ":h:h")
end

local root = get_runtime_lua_root()
vim.opt.runtimepath:prepend(root)

local passed = 0
local failed = 0
local failures = {}

local function assert_eq(actual, expected, msg)
  if actual ~= expected then
    error(string.format("%s: expected %s, got %s", msg or "assert_eq failed", vim.inspect(expected), vim.inspect(actual)), 2)
  end
end

local function assert_true(val, msg)
  if not val then
    error(msg or "expected truthy value", 2)
  end
end

local function assert_false(val, msg)
  if val then
    error((msg or "expected falsy value") .. " (got " .. vim.inspect(val) .. ")", 2)
  end
end

local function flush_scheduled()
  vim.wait(200, function()
    return false
  end, 10)
end

-- Mock RPC transport
local orig_rpcnotify = vim.rpcnotify
local orig_rpcrequest = vim.rpcrequest

local recorded_notifies = {}
local recorded_requests = {}
local request_handler = nil

local function reset_rpc_log()
  recorded_notifies = {}
  recorded_requests = {}
end

vim.rpcnotify = function(chan, method, ...)
  recorded_notifies[#recorded_notifies + 1] = {
    chan = chan,
    method = method,
    args = { ... },
  }
end

vim.rpcrequest = function(chan, method, ...)
  local args = { ... }
  recorded_requests[#recorded_requests + 1] = {
    chan = chan,
    method = method,
    args = args,
  }
  if request_handler then
    return request_handler(chan, method, args)
  end
  return { ok = true }
end

local function find_notifies(method)
  local out = {}
  for _, item in ipairs(recorded_notifies) do
    if item.method == method then
      out[#out + 1] = item
    end
  end
  return out
end

local function find_requests(method)
  local out = {}
  for _, item in ipairs(recorded_requests) do
    if item.method == method then
      out[#out + 1] = item
    end
  end
  return out
end

local function run_test(name, fn)
  local ok, err = pcall(fn)
  if ok then
    passed = passed + 1
    io.write(string.format("[PASS] %s\n", name))
  else
    failed = failed + 1
    failures[#failures + 1] = { name = name, err = tostring(err) }
    io.write(string.format("[FAIL] %s\n  %s\n", name, tostring(err)))
  end
end

--------------------------------------------------------------------------------
-- Test 1: Lazy plugin loading, attach snapshot/cell width support, ZERO browser calls
--------------------------------------------------------------------------------
run_test("1. plugin/vima.lua lazy load & vima._attach (NFR-4 / T10)", function()
  reset_rpc_log()

  local plugin_path = root .. "/plugin/vima.lua"
  vim.cmd.source(plugin_path)
  assert_eq(vim.g.loaded_vima_gui, 1, "loaded_vima_gui guard should be set")
  assert_eq(package.loaded["vima"], nil, "plugin/vima.lua must NOT eagerly require('vima')")
  assert_eq(#recorded_notifies, 0, "loading plugin must emit zero RPC notifications")
  assert_eq(#recorded_requests, 0, "loading plugin must emit zero RPC requests")

  -- Double-sourcing plugin/vima.lua is guarded
  vim.cmd.source(plugin_path)
  assert_eq(package.loaded["vima"], nil, "double-sourcing plugin must remain lazy")

  -- Verify user commands exist
  local cmds = vim.api.nvim_get_commands({})
  assert_true(cmds.VimaDetachWindow ~= nil, "VimaDetachWindow command registered")
  assert_true(cmds.VimaReattachWindow ~= nil, "VimaReattachWindow command registered")
  assert_true(cmds.VimaBrowserOpen ~= nil, "VimaBrowserOpen command registered")
  assert_true(cmds.VimaBrowserClose ~= nil, "VimaBrowserClose command registered")
  assert_true(cmds.VimaBrowserDetach ~= nil, "VimaBrowserDetach command registered")
  assert_true(cmds.VimaBrowserAttach ~= nil, "VimaBrowserAttach command registered")
  assert_true(cmds.VimaBrowserFocus ~= nil, "VimaBrowserFocus command registered")
  assert_true(cmds.VimaBrowserList ~= nil, "VimaBrowserList command registered")

  -- Requiring vima itself must not emit any RPC or initialize browser
  local vima = require("vima")
  assert_false(vima.is_attached(), "not attached before _attach")
  assert_eq(vima.channel_id(), nil, "channel_id nil before _attach")
  assert_eq(vima.generation(), 0, "generation 0 before _attach")
  assert_eq(#recorded_notifies, 0, "require('vima') emits zero notifications")
  assert_eq(#recorded_requests, 0, "require('vima') emits zero requests")

  -- Safe handling when detached
  local ok_n, err_n = vima._notify("test_method", {})
  assert_false(ok_n, "_notify returns false when detached")
  assert_true(type(err_n) == "string", "_notify returns error message when detached")
  local res_r, err_r = vima._request("test_method", {})
  assert_eq(res_r, nil, "_request returns nil when detached")
  assert_true(type(err_r) == "string", "_request returns error message when detached")

  -- Attach on channel 42, generation 1
  vima._attach(42, 1, { browser_allowed = true, ext_multigrid = true })
  assert_true(vima.is_attached(), "attached after _attach")
  assert_eq(vima.channel_id(), 42, "channel_id updated")
  assert_eq(vima.generation(), 1, "generation updated")
  assert_eq(vima.capabilities().browser_allowed, true, "capabilities stored")

  -- Must report cell width support, then send the snapshot, and ZERO browser commands
  local snaps = find_notifies("vima_grid_snapshot")
  local widths = find_notifies("vima_cellwidths")
  local browser_cmds = find_requests("vima_browser_cmd")
  assert_eq(#snaps, 1, "exactly one vima_grid_snapshot on attach")
  assert_eq(snaps[1].chan, 42, "snapshot sent on chan 42")
  assert_eq(snaps[1].args[1].generation, 1, "snapshot has generation 1")
  assert_true(#snaps[1].args[1].windows >= 1, "snapshot includes current window")
  assert_eq(#widths, 1, "exactly one vima_cellwidths on attach")
  assert_eq(widths[1].args[1].generation, 1, "support report has generation 1")
  assert_eq(
    widths[1].args[1].supported,
    vim.fn.has("term_ignore_cellwidths") == 1,
    "support follows has('term_ignore_cellwidths')"
  )
  assert_eq(recorded_notifies[1].method, "vima_cellwidths", "support reported before the snapshot")
  assert_eq(#browser_cmds, 0, "ZERO browser commands emitted on attach (T10)")
end)

--------------------------------------------------------------------------------
-- Test 2: Re-attaching with new chan_id & generation does NOT duplicate autocmds
--------------------------------------------------------------------------------
run_test("2. vima._attach reconnect/restart idempotency & ModeChanged (FR-4 / FR-5 / T13)", function()
  local vima = require("vima")
  local ac_gen1 = vim.api.nvim_get_autocmds({ group = "VimaGui" })
  assert_true(#ac_gen1 > 0, "VimaGui augroup should have autocmds after gen 1")

  reset_rpc_log()
  vima._attach(77, 2, { browser_allowed = true })
  local ac_gen2 = vim.api.nvim_get_autocmds({ group = "VimaGui" })
  assert_eq(#ac_gen2, #ac_gen1, "VimaGui autocmd count must not grow on re-attach")
  assert_eq(vima.channel_id(), 77, "channel updated to 77")
  assert_eq(vima.generation(), 2, "generation updated to 2")

  -- Re-attach a third time to be doubly sure
  vima._attach(88, 3, { browser_allowed = true })
  local ac_gen3 = vim.api.nvim_get_autocmds({ group = "VimaGui" })
  assert_eq(#ac_gen3, #ac_gen1, "VimaGui autocmd count stays constant across repeated restarts")

  -- ModeChanged fires once on current channel with current generation
  reset_rpc_log()
  vim.api.nvim_exec_autocmds("ModeChanged", { pattern = "i:n", modeline = false })
  local modes = find_notifies("vima_mode_changed")
  assert_eq(#modes, 1, "ModeChanged emitted exactly once")
  assert_eq(modes[1].chan, 88, "ModeChanged sent on latest channel 88")
  assert_eq(modes[1].args[1].generation, 3, "ModeChanged tagged with generation 3")
end)

--------------------------------------------------------------------------------
-- Test 3: FR-1 window metadata for each grid's font, WinClosed
--------------------------------------------------------------------------------
run_test("3. Window buftype reports & WinClosed (FR-1 / T2)", function()
  local vima = require("vima")
  vima._attach(88, 4, { browser_allowed = true })
  reset_rpc_log()

  local function metas_for(winid)
    local out = {}
    for _, m in ipairs(find_notifies("vima_win_meta")) do
      if m.args[1].winid == winid then
        out[#out + 1] = m.args[1]
      end
    end
    return out
  end

  -- A scratch buffer shown in a new split reports its buftype
  vim.cmd("vsplit")
  local split_win = vim.api.nvim_get_current_win()
  local split_buf = vim.api.nvim_create_buf(true, true)
  vim.api.nvim_win_set_buf(split_win, split_buf)
  local metas = metas_for(split_win)
  assert_true(#metas >= 1, "BufWinEnter emitted vima_win_meta")
  assert_eq(metas[#metas].buftype, "nofile", "scratch buffer reported as nofile")
  assert_eq(metas[#metas].generation, 4, "meta tagged with generation 4")
  local keys = vim.tbl_keys(metas[#metas])
  table.sort(keys)
  assert_eq(table.concat(keys, ","), "buftype,generation,winbar,winid", "only what the GUI uses")
  assert_eq(metas[#metas].winbar, false, "winbar defaults to false")

  -- Setting 'winbar' reports winbar=true so embedded browsers stay below it
  reset_rpc_log()
  vim.api.nvim_set_option_value("winbar", "test winbar", { win = split_win })
  metas = metas_for(split_win)
  assert_true(#metas >= 1 and metas[#metas].winbar == true, "OptionSet winbar reports winbar=true")
  vim.api.nvim_set_option_value("winbar", "", { win = split_win })

  -- A plugin setting 'buftype' after showing the buffer is reported too
  reset_rpc_log()
  vim.api.nvim_set_option_value("buftype", "nowrite", { buf = split_buf })
  metas = metas_for(split_win)
  assert_true(#metas >= 1, "OptionSet buftype emitted vima_win_meta")
  assert_eq(metas[#metas].buftype, "nowrite", "new buftype reported")

  -- Open a real in-process terminal channel via nvim_open_term and fire TermOpen
  reset_rpc_log()
  local term_buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_win_set_buf(split_win, term_buf)
  vim.api.nvim_open_term(term_buf, {})
  vim.api.nvim_exec_autocmds("TermOpen", { buffer = term_buf, modeline = false })
  metas = metas_for(split_win)
  assert_true(#metas >= 1 and metas[#metas].buftype == "terminal", "TermOpen emitted buftype=terminal")

  -- Float windows are reported like any other window
  local float_buf = vim.api.nvim_create_buf(false, true)
  local float_win = vim.api.nvim_open_win(float_buf, false, {
    relative = "editor",
    row = 1,
    col = 1,
    width = 10,
    height = 5,
  })
  local fmeta = vima.grid.window_meta(float_win)
  assert_true(fmeta ~= nil and fmeta.winid == float_win and fmeta.buftype == "nofile", "float meta")
  assert_eq(vima.grid.window_meta(-1), nil, "invalid window has no meta")

  -- Closing windows emits vima_win_closed with exact winid
  reset_rpc_log()
  vim.api.nvim_win_close(float_win, true)
  vim.api.nvim_win_close(split_win, true)
  local closed_events = find_notifies("vima_win_closed")
  assert_eq(#closed_events, 2, "WinClosed emitted for both closed windows")
  assert_eq(closed_events[1].args[1].winid, float_win, "first WinClosed matches float_win")
  assert_eq(closed_events[2].args[1].winid, split_win, "second WinClosed matches split_win")
end)

--------------------------------------------------------------------------------
-- Test 4: FR-2 Browser API, Events, Security, and Generation Revocation
--------------------------------------------------------------------------------
run_test("4. Browser API, events, User autocmds, security & restart revocation (FR-2 / FR-5 / T5 / T13)", function()
  local vima = require("vima")
  local browser = vima.browser

  local next_bid = 100
  request_handler = function(_chan, method, args)
    if method == "vima_browser_cmd" then
      local payload = args[1]
      if payload.op == "open" then
        next_bid = next_bid + 1
        return { ok = true, id = next_bid }
      end
      return { ok = true }
    end
    return { ok = true }
  end

  vima._attach(55, 10, { browser_allowed = true })
  reset_rpc_log()

  local per_browser_events = {}
  local bid, err = browser.open({
    url = "https://example.com",
    mode = "pane",
    winid = vim.api.nvim_get_current_win(),
    allow_js = false,
    allow_web_message = false,
    on_event = function(ev)
      per_browser_events[#per_browser_events + 1] = ev
    end,
  })
  assert_eq(err, nil, "browser.open succeeds")
  assert_eq(bid, 101, "browser.open returns browser_id")

  -- Ensure on_event function was NOT included in RPC payload
  local open_req = find_requests("vima_browser_cmd")[1].args[1]
  assert_eq(open_req.op, "open", "op == open")
  assert_eq(open_req.opts.url, "https://example.com", "url passed")
  assert_eq(open_req.opts.mode, "pane", "mode passed")
  assert_eq(open_req.opts.on_event, nil, "on_event function stripped from RPC opts")

  -- Exercise all browser commands
  assert_true(browser.navigate(bid, "https://neovim.io"))
  assert_true(browser.set_html(bid, "<h1>Hi</h1>", "https://local.test"))
  assert_true(browser.reload(bid))
  assert_true(browser.go_back(bid))
  assert_true(browser.go_forward(bid))
  assert_true(browser.focus(bid))
  assert_true(browser.attach(bid, { mode = "float", bounds = { x = 1, y = 2, w = 300, h = 200 } }))
  assert_true(browser.detach(bid))
  assert_true(browser.post_message(bid, { hello = "world" }))
  assert_true(browser.post_message(bid, '{"raw":true}'))

  local reqs = find_requests("vima_browser_cmd")
  local pm_table_req = reqs[#reqs - 1].args[1]
  local pm_str_req = reqs[#reqs].args[1]
  assert_eq(pm_table_req.op, "post_message", "post_message op")
  assert_eq(vim.json.decode(pm_table_req.opts.payload).hello, "world", "table JSON-encoded")
  assert_eq(pm_str_req.opts.payload, '{"raw":true}', "string payload preserved")

  -- eval_js + _on_eval_result
  local eval_got = nil
  local eval_req_id, eval_err = browser.eval_js(bid, "1 + 1", function(ok, result, e)
    eval_got = { ok = ok, result = result, err = e }
  end)
  assert_eq(eval_err, nil, "eval_js succeeds")
  assert_true(type(eval_req_id) == "number", "eval_req_id allocated")

  -- Stale generation eval result is ignored
  assert_false(browser._on_eval_result({
    generation = 9,
    eval_req_id = eval_req_id,
    ok = true,
    result = "WRONG",
  }), "stale generation eval result rejected")

  assert_true(browser._on_eval_result({
    generation = 10,
    eval_req_id = eval_req_id,
    ok = true,
    result = "2",
  }), "matching generation eval result accepted")
  flush_scheduled()
  assert_true(eval_got ~= nil and eval_got.ok == true and eval_got.result == "2", "eval_js callback invoked")

  -- Event listeners & User autocmds
  local autocmd_hits = {}
  local test_augroup = vim.api.nvim_create_augroup("VimaBrowserTest", { clear = true })
  vim.api.nvim_create_autocmd("User", {
    group = test_augroup,
    pattern = { "VimaBrowserEvent", "VimaBrowserUrlChanged", "VimaBrowserWebMessage", "VimaBrowserClosed" },
    callback = function(ev)
      autocmd_hits[#autocmd_hits + 1] = { match = ev.match, data = ev.data }
    end,
  })

  local url_hits = {}
  local unsub_url = browser.on(bid, "url_changed", function(ev)
    url_hits[#url_hits + 1] = ev
  end)

  -- Stale generation event is ignored
  assert_false(browser._on_event({
    generation = 9,
    seq = 1,
    browser_id = bid,
    event = "url_changed",
    data = { url = "https://stale.example" },
  }), "stale generation event dropped")

  -- Valid url_changed event
  assert_true(browser._on_event({
    generation = 10,
    seq = 1,
    browser_id = bid,
    event = "url_changed",
    data = { url = "https://neovim.io" },
  }), "valid url_changed accepted")

  -- Duplicate seq is dropped
  assert_false(browser._on_event({
    generation = 10,
    seq = 1,
    browser_id = bid,
    event = "url_changed",
    data = { url = "https://dup.example" },
  }), "duplicate seq dropped")

  -- Security check: web_message payload is NEVER executed as Lua or Ex command
  _G.__VIMA_TEST_PWNED = nil
  assert_true(browser._on_event({
    generation = 10,
    seq = 2,
    browser_id = bid,
    event = "web_message",
    data = {
      origin = "https://untrusted.example",
      doc_gen = 1,
      payload = ":lua _G.__VIMA_TEST_PWNED = true",
    },
  }), "web_message accepted as plain data")

  flush_scheduled()
  assert_eq(_G.__VIMA_TEST_PWNED, nil, "web_message MUST NEVER execute as Lua/Ex")
  assert_eq(#url_hits, 1, "url_changed listener called once")
  assert_eq(url_hits[1].data.url, "https://neovim.io", "url_changed payload matches")
  assert_eq(#per_browser_events, 2, "per-browser on_event received url_changed + web_message")

  local saw_generic = false
  local saw_url_ac = false
  local saw_wm_ac = false
  for _, h in ipairs(autocmd_hits) do
    if h.match == "VimaBrowserEvent" then saw_generic = true end
    if h.match == "VimaBrowserUrlChanged" then saw_url_ac = true end
    if h.match == "VimaBrowserWebMessage" then saw_wm_ac = true end
  end
  assert_true(saw_generic and saw_url_ac and saw_wm_ac, "User autocmds fired for browser events")

  -- Unsubscribe stops further delivery
  unsub_url()

  -- closed event delivered AT MOST ONCE and cleans up per-browser listeners
  local closed_count = 0
  browser.on(bid, "closed", function()
    closed_count = closed_count + 1
  end)

  assert_true(browser._on_event({
    generation = 10,
    seq = 3,
    browser_id = bid,
    event = "closed",
  }), "first closed accepted")
  assert_false(browser._on_event({
    generation = 10,
    seq = 4,
    browser_id = bid,
    event = "closed",
  }), "duplicate closed dropped")
  assert_false(browser._on_event({
    generation = 10,
    seq = 5,
    browser_id = bid,
    event = "title_changed",
    data = { title = "late" },
  }), "event after closed dropped")
  flush_scheduled()
  assert_eq(closed_count, 1, "closed callback invoked exactly once")

  -- Generation change (:restart) revokes old callbacks & permissions (FR-5 / T13)
  local bid2 = browser.open({ url = "https://keep-open.example" })
  local old_gen_listener_fired = false
  browser.on(nil, "*", function()
    old_gen_listener_fired = true
  end)
  local restarted_eval = nil
  local pending_eval_id = browser.eval_js(bid2, "slow()", function(ok, res, e)
    restarted_eval = { ok = ok, result = res, err = e }
  end)

  reset_rpc_log()
  -- Re-attach with new generation and browser_allowed = false (e.g. unapproved remote)
  vima._attach(66, 11, { browser_allowed = false })
  flush_scheduled()

  assert_true(restarted_eval ~= nil and restarted_eval.ok == false and restarted_eval.err == "session restarted",
    "pending eval_js callback notified of session restart")

  -- Old event listener must NOT fire even for a gen 11 event
  assert_true(browser._on_event({
    generation = 11,
    seq = 1,
    browser_id = bid2,
    event = "title_changed",
    data = { title = "after restart" },
  }))
  flush_scheduled()
  assert_false(old_gen_listener_fired, "old generation listener revoked after restart")

  -- Old eval result arriving late is ignored
  assert_false(browser._on_eval_result({
    generation = 10,
    eval_req_id = pending_eval_id,
    ok = true,
    result = "late",
  }), "stale eval result ignored after restart")

  -- Disallowed browser API rejects without sending RPC
  reset_rpc_log()
  local disallowed_id, disallowed_err = browser.open({ url = "https://blocked.example" })
  assert_eq(disallowed_id, nil, "browser.open rejected when browser_allowed=false")
  assert_true(type(disallowed_err) == "string", "rejection includes error reason")
  assert_eq(#find_requests("vima_browser_cmd"), 0, "no RPC sent when capability forbids browser")

  vim.api.nvim_del_augroup_by_id(test_augroup)
  request_handler = nil
end)

--------------------------------------------------------------------------------
-- Test 5: FR-3 Window detach, capture_state, externalize/reattach & preservation
--------------------------------------------------------------------------------
run_test("5. Window can_detach, capture_state, externalize error preservation & reattach (FR-3 / T3)", function()
  local vima = require("vima")
  local win_mod = vima.window
  vima._attach(66, 12, { browser_allowed = true })

  -- Ensure we start with a single normal window
  vim.cmd("silent! only!")
  local w0 = vim.api.nvim_get_current_win()

  -- Last normal window CANNOT be detached
  local ok_can, reason = win_mod.can_detach(w0)
  assert_false(ok_can, "cannot detach last normal window")
  assert_true(type(reason) == "string" and #reason > 0, "rejection has reason")

  local ext_last, ext_err = win_mod.externalize(w0)
  assert_false(ext_last.ok, "externalize refuses last normal window")
  assert_true(type(ext_err) == "string", "externalize returns error string")
  assert_true(vim.api.nvim_win_is_valid(w0), "last normal window remains valid")

  -- Create a split with unsaved buffer content and cursor at line 2
  vim.cmd("rightbelow vsplit")
  local w1 = vim.api.nvim_get_current_win()
  local unsaved_buf = vim.api.nvim_create_buf(true, false)
  vim.api.nvim_buf_set_lines(unsaved_buf, 0, -1, false, { "unsaved line 1", "unsaved line 2", "unsaved line 3" })
  vim.api.nvim_win_set_buf(w1, unsaved_buf)
  vim.api.nvim_win_set_cursor(w1, { 2, 4 })
  assert_true(vim.bo[unsaved_buf].modified, "buffer is unsaved/modified")

  -- Now can_detach succeeds for w1
  local can_w1, reason_w1 = win_mod.can_detach(w1)
  assert_true(can_w1, "can_detach allows split window when another normal window exists")
  assert_eq(reason_w1, nil, "no error reason when detachable")

  -- capture_state captures buffer, view, neighbor, and split_dir
  local saved, cap_err = win_mod.capture_state(w1)
  assert_eq(cap_err, nil, "capture_state succeeds")
  assert_eq(saved.winid, w1, "captured winid")
  assert_eq(saved.bufnr, unsaved_buf, "captured bufnr")
  assert_eq(saved.view.lnum, 2, "captured cursor line 2")
  assert_eq(saved.is_float, false, "captured is_float=false")
  assert_eq(saved.neighbor_winid, w0, "captured neighbor_winid == w0")
  assert_eq(saved.split_dir, "right", "captured split_dir == right")

  -- In headless (no ext_multigrid UI), externalize fails cleanly and preserves window & unsaved buffer
  local res_headless = win_mod.externalize(w1)
  assert_false(res_headless.ok, "externalize reports error without ext_multigrid UI")
  assert_true(vim.api.nvim_win_is_valid(w1), "original window preserved after failed externalize")
  assert_eq(vim.api.nvim_win_get_buf(w1), unsaved_buf, "unsaved buffer still attached")
  assert_eq(vim.api.nvim_buf_get_lines(unsaved_buf, 1, 2, false)[1], "unsaved line 2", "unsaved content intact")

  -- Test externalize fallback rollback when closing original window fails
  do
    local orig_set_cfg = vim.api.nvim_win_set_config
    local orig_open_win = vim.api.nvim_open_win
    local orig_win_close = vim.api.nvim_win_close
    local rollback_closed_win = nil
    local fake_ext_win = nil

    vim.api.nvim_win_set_config = function()
      error("external unsupported on older nvim")
    end
    vim.api.nvim_open_win = function(buf, enter, _cfg)
      fake_ext_win = orig_open_win(buf, enter, {
        relative = "editor",
        row = 1,
        col = 1,
        width = 10,
        height = 5,
      })
      return fake_ext_win
    end
    vim.api.nvim_win_close = function(w, force)
      if w == w1 then
        error("cannot close original window")
      end
      rollback_closed_win = w
      return orig_win_close(w, force)
    end

    local rb_res, rb_err = win_mod.externalize(w1)
    vim.api.nvim_win_set_config = orig_set_cfg
    vim.api.nvim_open_win = orig_open_win
    vim.api.nvim_win_close = orig_win_close

    assert_false(rb_res.ok, "externalize returns ok=false when fallback close fails")
    assert_true(tostring(rb_err):find("cannot close original window") ~= nil, "rollback error reported")
    assert_eq(rollback_closed_win, fake_ext_win, "newly created fallback window was rolled back")
    assert_false(vim.api.nvim_win_is_valid(fake_ext_win), "rolled back window is closed")
    assert_true(vim.api.nvim_win_is_valid(w1), "original window preserved after rollback")
    assert_eq(vim.api.nvim_win_get_buf(w1), unsaved_buf, "unsaved buffer preserved after rollback")
  end

  -- Test reattach: convert a float (standing in for an externalized normal window) back into a split,
  -- preserving the detached window's updated cursor/scroll view instead of reverting to stale detach-time view.
  local fbuf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_buf_set_lines(fbuf, 0, -1, false, { "line 1", "line 2", "line 3" })
  local fw = vim.api.nvim_open_win(fbuf, false, {
    relative = "editor",
    row = 1,
    col = 1,
    width = 15,
    height = 5,
  })
  vim.api.nvim_win_set_cursor(fw, { 3, 0 })
  -- Pretend fw was detached from a split next to w0 when cursor was on line 1, then moved to line 3
  win_mod._set_saved_state(fw, {
    winid = fw,
    bufnr = fbuf,
    view = { lnum = 1, col = 0, topline = 1 },
    config = {},
    tabpage = vim.api.nvim_get_current_tabpage(),
    is_float = false,
    is_external = false,
    width = 15,
    height = 5,
    neighbor_winid = w0,
    split_dir = "below",
  })

  local ok_reattach, err_reattach = win_mod.reattach(fw)
  assert_true(ok_reattach, "reattach converted window back to normal split: " .. tostring(err_reattach))
  local fw_cfg = vim.api.nvim_win_get_config(fw)
  assert_true(fw_cfg.relative == "" or fw_cfg.relative == nil, "reattached window is no longer floating")
  assert_eq(vim.api.nvim_win_get_cursor(fw)[1], 3, "reattach preserved live detached cursor line")
  assert_eq(win_mod.get_saved_state(fw), nil, "saved state cleared after reattach")

  -- Test reattach when original neighbor disappeared (falls back to another valid normal window)
  local fw2 = vim.api.nvim_open_win(fbuf, false, {
    relative = "editor",
    row = 2,
    col = 2,
    width = 12,
    height = 4,
  })
  win_mod._set_saved_state(fw2, {
    winid = fw2,
    bufnr = fbuf,
    view = { lnum = 2, col = 0, topline = 1 },
    config = {},
    tabpage = vim.api.nvim_get_current_tabpage(),
    is_float = false,
    is_external = false,
    width = 12,
    height = 4,
    neighbor_winid = 999999, -- vanished neighbor
    split_dir = "right",
  })
  local ok_re2, err_re2 = win_mod.reattach(fw2)
  assert_true(ok_re2, "reattach succeeded with fallback target when neighbor vanished: " .. tostring(err_re2))
  assert_eq(vim.api.nvim_win_get_config(fw2).relative, "", "fw2 is now a normal split")

  -- Test float capture & reattach roundtrip
  local fw3 = vim.api.nvim_open_win(fbuf, false, {
    relative = "editor",
    row = 3,
    col = 4,
    width = 14,
    height = 6,
  })
  local float_saved = win_mod.capture_state(fw3)
  assert_true(float_saved.is_float, "float_saved.is_float == true")
  -- Temporarily convert fw3 to a split, then reattach back to float
  vim.api.nvim_win_set_config(fw3, { split = "right", win = w0 })
  assert_eq(vim.api.nvim_win_get_config(fw3).relative, "", "fw3 temporarily non-float")
  win_mod._set_saved_state(fw3, float_saved)
  local ok_re3, err_re3 = win_mod.reattach(fw3)
  assert_true(ok_re3, "float reattach succeeded: " .. tostring(err_re3))
  local fw3_cfg = vim.api.nvim_win_get_config(fw3)
  assert_eq(fw3_cfg.relative, "editor", "float relative restored")
  assert_eq(fw3_cfg.width, 14, "float width restored")
  assert_eq(fw3_cfg.height, 6, "float height restored")

  -- Test reattach failure leaves window and unsaved buffer untouched
  local orig_win_set_config = vim.api.nvim_win_set_config
  vim.api.nvim_win_set_config = function()
    error("simulated reattach failure")
  end
  win_mod._set_saved_state(w1, saved)
  local ok_fail, err_fail = win_mod.reattach(w1)
  vim.api.nvim_win_set_config = orig_win_set_config
  assert_false(ok_fail, "reattach returns false on error")
  assert_true(tostring(err_fail):find("simulated reattach failure") ~= nil, "error message propagated")
  assert_true(vim.api.nvim_win_is_valid(w1), "window untouched on reattach failure")
  assert_eq(vim.api.nvim_win_get_buf(w1), unsaved_buf, "unsaved buffer untouched on reattach failure")

  -- Test :VimaDetachWindow and :VimaReattachWindow user commands
  reset_rpc_log()
  vim.cmd("VimaDetachWindow " .. tostring(w1))
  vim.cmd("VimaReattachWindow " .. tostring(w1))
  local det = find_notifies("vima_window_detach")
  local rea = find_notifies("vima_window_reattach")
  assert_eq(#det, 1, "VimaDetachWindow sent vima_window_detach")
  assert_eq(det[1].args[1].winid, w1, "detach winid matches")
  assert_eq(#rea, 1, "VimaReattachWindow sent vima_window_reattach")
  assert_eq(rea[1].args[1].winid, w1, "reattach winid matches")

  -- Clean up
  vim.api.nvim_win_close(fw3, true)
  vim.api.nvim_win_close(fw2, true)
  vim.api.nvim_win_close(fw, true)
  vim.api.nvim_win_close(w1, true)
  vim.api.nvim_buf_delete(unsaved_buf, { force = true })
end)

--------------------------------------------------------------------------------
-- Test: LC_ALL injected by the Windows host is cleared on attach (NFR-4)
--------------------------------------------------------------------------------
run_test("6. LC_ALL=C injected by the host is restored on _attach (NFR-4)", function()
  local vima = require("vima")
  local saved_lc_all = vim.env.LC_ALL
  local saved_flag = vim.env.VIMA_LC_ALL_INJECTED

  -- Injected by the host: both variables are cleared.
  vim.env.LC_ALL = "C"
  vim.env.VIMA_LC_ALL_INJECTED = "1"
  vima._attach(91, 20, { browser_allowed = true })
  assert_eq(vim.env.LC_ALL, nil, "injected LC_ALL cleared")
  assert_eq(vim.env.VIMA_LC_ALL_INJECTED, nil, "injection marker cleared")
  assert_eq(vim.fn.exists("$LC_ALL"), 0, "LC_ALL no longer in the environment")

  -- The user's own LC_ALL (no marker) is left alone.
  vim.env.LC_ALL = "ja_JP.UTF-8"
  vima._attach(92, 21, { browser_allowed = true })
  assert_eq(vim.env.LC_ALL, "ja_JP.UTF-8", "user LC_ALL kept")

  vim.env.LC_ALL = saved_lc_all
  vim.env.VIMA_LC_ALL_INJECTED = saved_flag
end)

--------------------------------------------------------------------------------
-- Test 7: FR-1 automatic cell widths
--------------------------------------------------------------------------------
run_test("7. Automatic cell widths: merge, conflicts, atomic apply, has() gate, VimEnter (FR-1 / T1)", function()
  local vima = require("vima")
  local cw = vima.cellwidths
  local saved_lcs, saved_fcs = vim.go.listchars, vim.go.fillchars
  vim.fn.setcellwidths({})

  -- merge: user entries win (any width), reserved characters are left out,
  -- the rest is split around them.
  assert_eq(
    vim.inspect(cw.merge(
      { { 0x203B, 0x203B, 1 } },
      { { 0x2000, 0x2010 }, { 0x2030, 0x2040 }, { 0x2460, 0x2473 } },
      { [0x2005] = true, [0x2465] = true, [0x41] = true }
    )),
    vim.inspect({
      { 0x2000, 0x2004 },
      { 0x2006, 0x2010 },
      { 0x2030, 0x203A },
      { 0x203C, 0x2040 },
      { 0x2460, 0x2464 },
      { 0x2466, 0x2473 },
    }),
    "merge splits around user entries and reserved characters"
  )
  assert_eq(
    vim.inspect(cw.merge({ { 0x2460, 0x2470, 2 } }, { { 0x2450, 0x2480 }, { 0x2490, 0x2490 } }, { [0x2465] = true })),
    vim.inspect({ { 0x2450, 0x245F }, { 0x2471, 0x2480 }, { 0x2490, 0x2490 } }),
    "a reserved character inside a user range"
  )
  assert_eq(#cw.merge({ { 0x80, 0x10FFFF, 1 } }, { { 0x2460, 0x2473 } }, {}), 0, "all covered")

  -- reserved_chars: 'listchars' and 'fillchars', global and every window's
  -- local value, from U+0080 only.
  vim.go.listchars = "tab:» ,trail:·"
  vim.cmd("tabnew")
  vim.wo.fillchars = "eob:※"
  vim.cmd("tabprevious")
  local reserved = cw.reserved_chars()
  assert_true(reserved[0xBB] and reserved[0xB7] and reserved[0x203B], "global and window-local characters")
  assert_eq(reserved[string.byte("t")], nil, "ASCII is never reserved")
  vim.cmd("tabonly")

  -- Experiment behind the design: setcellwidths() fails as a whole and
  -- keeps the previous table when a character would conflict (E835).
  vim.go.listchars = saved_lcs
  vim.go.fillchars = "vert:│"
  vim.fn.setcellwidths({ { 0x203B, 0x203B, 1 } })
  local ok_raw, err_raw = pcall(vim.fn.setcellwidths, { { 0x2460, 0x2460, 2 }, { 0x2502, 0x2502, 2 } })
  assert_false(ok_raw, "conflicting setcellwidths() fails")
  assert_true(tostring(err_raw):find("E835", 1, true) ~= nil, "with E835: " .. tostring(err_raw))
  assert_eq(vim.inspect(vim.fn.getcellwidths()), vim.inspect({ { 0x203B, 0x203B, 1 } }), "previous table kept")

  -- _set on the real setcellwidths(): the user's ※ wins, │ (in 'fillchars') stays out.
  local ok, err, count = cw._set({ { 0x203B, 0x203B }, { 0x2460, 0x2473 }, { 0x2502, 0x2502 } })
  assert_true(ok and err == nil and count == 1, "applied: " .. tostring(err))
  assert_eq(
    vim.inspect(vim.fn.getcellwidths()),
    vim.inspect({ { 0x203B, 0x203B, 1 }, { 0x2460, 0x2473, 2 } }),
    "user entry kept, conflict left out"
  )
  assert_eq(vim.fn.strdisplaywidth("①"), 2, "① is two cells")
  -- A new measurement replaces the previous automatic entries only, also
  -- with an entry the user appended meanwhile.
  vim.fn.setcellwidths(vim.list_extend(vim.fn.getcellwidths(), { { 0x2103, 0x2103, 2 } }))
  ok = cw._set({ { 0x2160, 0x216B } })
  assert_true(ok, "re-applied")
  assert_eq(
    vim.inspect(vim.fn.getcellwidths()),
    vim.inspect({ { 0x203B, 0x203B, 1 }, { 0x2103, 0x2103, 2 }, { 0x2160, 0x216B, 2 } }),
    "old automatic entries replaced, user entries kept"
  )
  -- A failing call changes nothing (the conflict filter is bypassed here).
  local orig_reserved = cw.reserved_chars
  cw.reserved_chars = function()
    return {}
  end
  local before = vim.inspect(vim.fn.getcellwidths())
  local ok_fail, err_fail = cw._set({ { 0x2502, 0x2502 } })
  cw.reserved_chars = orig_reserved
  assert_false(ok_fail, "conflict reported")
  assert_true(tostring(err_fail):find("E835", 1, true) ~= nil, "E835 passed on: " .. tostring(err_fail))
  assert_eq(vim.inspect(vim.fn.getcellwidths()), before, "nothing half-applied")
  ok = cw._set({ { 0x2160, 0x216B } })
  assert_eq(
    vim.inspect(vim.fn.getcellwidths()),
    before,
    "after a failure the automatic entries are still known as such"
  )

  -- apply(): current generation only, then reports back to the GUI.
  vim.fn.setcellwidths({})
  vima._attach(55, 30, { browser_allowed = true })
  reset_rpc_log()
  cw.apply(29, 1, { { 0x2460, 0x2460 } })
  assert_eq(#vim.fn.getcellwidths(), 0, "stale generation ignored")
  assert_eq(#find_notifies("vima_cellwidths_applied"), 0, "nothing reported for it")
  cw.apply(30, 7, { { 0x2460, 0x2460 } })
  local applied = find_notifies("vima_cellwidths_applied")
  assert_eq(#applied, 1, "reported once")
  assert_eq(applied[1].chan, 55, "on the current channel")
  assert_eq(applied[1].args[1].seq, 7, "with the sequence number")
  assert_true(applied[1].args[1].ok and applied[1].args[1].count == 1, "applied")
  assert_eq(vim.inspect(vim.fn.getcellwidths()), vim.inspect({ { 0x2460, 0x2460, 2 } }), "in the table")

  -- The has() gate: the support report on attach follows the feature.
  local orig_has = vim.fn.has
  for _, value in ipairs({ 0, 1 }) do
    vim.fn.has = function(name)
      if name == "term_ignore_cellwidths" then
        return value
      end
      return orig_has(name)
    end
    reset_rpc_log()
    vima._attach(56, 31 + value, {})
    local report = find_notifies("vima_cellwidths")
    assert_eq(#report, 1, "one report")
    assert_eq(report[1].args[1].supported, value == 1, "supported = has() == 1")
  end
  vim.fn.has = orig_has
  vim.fn.setcellwidths({})
  vim.go.fillchars = saved_fcs

  -- Before VimEnter, apply() waits for it, keeping only the newest widths.
  local child = string.format(
    [[
      vim.opt.runtimepath:prepend(%q)
      local seen = {}
      vim.rpcnotify = function(_, method, payload)
        if method:find("^vima_cellwidths") then
          seen[#seen + 1] = method .. ":" .. tostring(payload.seq)
        end
      end
      local vima = require("vima")
      vima._attach(9, 1, {})
      vima.cellwidths.apply(1, 1, { { 0x2460, 0x2460 } })
      vima.cellwidths.apply(1, 2, { { 0x203B, 0x203B } })
      local before = #vim.fn.getcellwidths()
      vim.api.nvim_create_autocmd("VimEnter", {
        callback = function()
          io.stdout:write(string.format("%%d %%s %%s", before, vim.inspect(vim.fn.getcellwidths()), table.concat(seen, ",")))
          io.stdout:flush()
          vim.cmd("qa!")
        end,
      })
    ]],
    root
  )
  local result = vim
    .system({ vim.v.progpath, "--headless", "--clean", "-u", "NONE", "--cmd", "lua " .. child:gsub("\n", " ") }, { text = true })
    :wait(10000)
  assert_eq(result.code, 0, "child nvim: " .. tostring(result.stderr))
  assert_eq(
    result.stdout,
    "0 { { 8251, 8251, 2 } } vima_cellwidths:nil,vima_cellwidths_applied:2",
    "deferred until VimEnter, newest widths only"
  )
end)

--------------------------------------------------------------------------------
-- Test 8: Proxy-buffer browser pane lifecycle, buffer switching & user commands
--------------------------------------------------------------------------------
run_test("8. Browser proxy buffer switching, hide/reattach & commands (FR-2)", function()
  local vima = require("vima")
  local browser = vima.browser

  local next_bid = 500
  request_handler = function(_chan, method, args)
    if method == "vima_browser_cmd" then
      local payload = args[1]
      if payload.op == "open" then
        next_bid = next_bid + 1
        return { ok = true, id = next_bid }
      end
      return { ok = true }
    end
    return { ok = true }
  end

  vima._attach(99, 20, { browser_allowed = true })
  vim.cmd("silent! only!")
  local orig_win = vim.api.nvim_get_current_win()
  local orig_buf = vim.api.nvim_create_buf(true, false)
  vim.api.nvim_buf_set_lines(orig_buf, 0, -1, false, { "original file content" })
  vim.api.nvim_win_set_buf(orig_win, orig_buf)
  reset_rpc_log()

  -- 1) :VimaBrowserOpen --pane replaces current window with a proxy buffer, leaving orig_buf intact
  vim.cmd("VimaBrowserOpen --pane https://example.org")
  local reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "one open request sent")
  assert_eq(reqs[1].args[1].op, "open", "op == open")
  assert_eq(reqs[1].args[1].opts.mode, "pane", "pane mode")
  assert_eq(reqs[1].args[1].opts.winid, orig_win, "bound to current window")
  assert_eq(reqs[1].args[1].opts.on_anchor_lost, "hide", "proxy pane hides on anchor loss")

  local bid1 = browser.get_by_win(orig_win)
  assert_eq(bid1, 501, "browser tracked on orig_win")
  local proxy_buf = vim.api.nvim_win_get_buf(orig_win)
  assert_true(proxy_buf ~= orig_buf, "proxy buffer created instead of overwriting orig_buf")
  assert_eq(vim.bo[proxy_buf].filetype, "vima-browser", "proxy filetype set")
  assert_eq(vim.bo[proxy_buf].buftype, "nowrite", "proxy buftype is nowrite")
  assert_eq(vim.b[proxy_buf].snacks_main, true, "proxy buffer marked as snacks_main")
  assert_eq(browser.get_by_buf(proxy_buf), bid1, "get_by_buf returns bid1")
  assert_eq(#browser.list(), 1, "browser.list has 1 entry")

  -- 2) Pressing <C-o> jumps back to orig_buf and hides the WebView automatically
  reset_rpc_log()
  local co = vim.api.nvim_replace_termcodes("<C-o>", true, false, true)
  vim.cmd.normal({ args = { co }, bang = true })
  flush_scheduled()
  assert_eq(vim.api.nvim_win_get_buf(orig_win), orig_buf, "<C-o> returned to orig_buf")
  reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "switching away emits exactly one hide")
  assert_eq(reqs[1].args[1].op, "hide", "op == hide")
  assert_eq(reqs[1].args[1].id, bid1, "hide targets bid1")
  assert_eq(browser.list()[1].mode, "hidden", "mode updated to hidden")

  -- 3) Switching back to the proxy buffer (in a new split) re-attaches the WebView there
  reset_rpc_log()
  vim.cmd("vsplit")
  local split_win = vim.api.nvim_get_current_win()
  vim.api.nvim_win_set_buf(split_win, proxy_buf)
  flush_scheduled()
  reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "showing proxy buffer re-attaches once")
  assert_eq(reqs[1].args[1].op, "attach", "op == attach")
  assert_eq(reqs[1].args[1].opts.mode, "pane", "re-attached as pane")
  assert_eq(reqs[1].args[1].opts.winid, split_win, "attached to split_win")
  assert_eq(browser.list()[1].mode, "pane", "mode back to pane")
  assert_eq(browser.list()[1].winid, split_win, "winid updated to split_win")

  -- 4) :bdelete on the proxy buffer closes the browser cleanly
  reset_rpc_log()
  vim.api.nvim_buf_delete(proxy_buf, { force = true })
  flush_scheduled()
  reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "deleting proxy buffer emits close")
  assert_eq(reqs[1].args[1].op, "close", "op == close")
  assert_eq(reqs[1].args[1].id, bid1, "close targets bid1")
  assert_eq(#browser.list(), 0, "browser removed from list")

  -- 5) :VimaBrowserOpen --vsplit, :VimaBrowserDetach, :VimaBrowserAttach --pane, :VimaBrowserClose
  vim.cmd("silent! only!")
  reset_rpc_log()
  vim.cmd("VimaBrowserOpen --vsplit https://vsplit.example")
  assert_eq(#vim.api.nvim_tabpage_list_wins(0), 2, "--vsplit created a new split")
  local bid2 = browser.get_by_win(0)
  assert_eq(bid2, 502, "vsplit browser id")
  local buf2 = vim.api.nvim_get_current_buf()

  reset_rpc_log()
  vim.cmd("VimaBrowserDetach")
  reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "detach sent once without closing")
  assert_eq(reqs[1].args[1].op, "detach", "op == detach")
  assert_eq(browser.list()[1].mode, "window", "detached to standalone window")
  assert_false(vim.api.nvim_buf_is_valid(buf2), "proxy buffer cleaned up on detach")

  reset_rpc_log()
  vim.cmd("VimaBrowserAttach --pane")
  reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "attach sent once (no duplicate from BufWinEnter)")
  assert_eq(reqs[1].args[1].op, "attach", "op == attach")
  assert_eq(reqs[1].args[1].opts.mode, "pane", "attached as pane")
  assert_eq(browser.list()[1].mode, "pane", "state updated to pane")

  reset_rpc_log()
  vim.cmd("VimaBrowserClose")
  reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "close sent once")
  assert_eq(reqs[1].args[1].op, "close", "op == close")
  assert_eq(#browser.list(), 0, "list empty after close")

  -- 6) :VimaBrowserOpen --float opens with auto-computed positive bounds
  reset_rpc_log()
  vim.cmd("VimaBrowserOpen --float https://float.example")
  reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "float open sent")
  assert_eq(reqs[1].args[1].opts.mode, "float", "float mode")
  assert_true(
    reqs[1].args[1].opts.bounds ~= nil
      and reqs[1].args[1].opts.bounds.width > 0
      and reqs[1].args[1].opts.bounds.height > 0,
    "float bounds populated"
  )
  vim.cmd("VimaBrowserClose")

  -- 7) Direct browser.open({ mode = "pane", winid = cur }) (e.g. vim.ui.open / gx) also uses a proxy buffer
  vim.cmd("silent! only!")
  vim.api.nvim_win_set_buf(0, orig_buf)
  reset_rpc_log()
  local cur_win = vim.api.nvim_get_current_win()
  local bid_direct, err_direct = browser.open({
    url = "https://direct-pane.example",
    mode = "pane",
    winid = cur_win,
  })
  assert_eq(err_direct, nil, "direct pane open succeeds")
  assert_true(bid_direct ~= nil, "direct pane open returns id")
  local direct_buf = vim.api.nvim_win_get_buf(cur_win)
  assert_true(direct_buf ~= orig_buf, "direct pane open creates proxy buffer")
  assert_eq(vim.bo[direct_buf].buftype, "nowrite", "direct proxy buffer has buftype=nowrite")
  assert_eq(vim.b[direct_buf].snacks_main, true, "direct proxy buffer sets snacks_main")
  reset_rpc_log()
  vim.cmd.normal({ args = { co }, bang = true })
  flush_scheduled()
  assert_eq(vim.api.nvim_win_get_buf(cur_win), orig_buf, "<C-o> recovers from direct pane open")
  reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "direct pane hides on <C-o>")
  assert_eq(reqs[1].args[1].op, "hide", "op == hide")
  browser.close(bid_direct)

  vim.cmd("silent! only!")
  request_handler = nil
end)

--------------------------------------------------------------------------------
-- Test 9: Focus tracking, history state, blur/scroll/zoom APIs, no default keymaps
--------------------------------------------------------------------------------
run_test("9. Browser focus/history state, blur, scroll & zoom APIs (FR-2)", function()
  local vima = require("vima")
  local browser = vima.browser

  local next_bid = 900
  request_handler = function(_chan, method, args)
    if method == "vima_browser_cmd" then
      local payload = args[1]
      if payload.op == "open" then
        next_bid = next_bid + 1
        return { ok = true, id = next_bid }
      end
      return { ok = true }
    end
    return { ok = true }
  end

  local gen = 40
  vima._attach(101, gen, { browser_allowed = true })
  vim.cmd("silent! only!")
  vim.api.nvim_win_set_buf(0, vim.api.nvim_create_buf(true, false))

  local bid1 = assert(browser.open({ url = "https://one.example", layout = "pane" }))
  local buf1 = vim.api.nvim_get_current_buf()
  vim.cmd("vsplit")
  local bid2 = assert(browser.open({ url = "https://two.example", layout = "pane" }))
  local buf2 = vim.api.nvim_get_current_buf()
  flush_scheduled()

  -- No default <CR> keymap on proxy buffers
  local cr_map = vim.api.nvim_buf_call(buf1, function()
    return vim.fn.maparg("<CR>", "n", false, true)
  end)
  assert_true(vim.tbl_isempty(cr_map), "proxy buffer has no <CR> keymap")
  for _, line in ipairs(vim.api.nvim_buf_get_lines(buf1, 0, -1, false)) do
    assert_false(line:find("<CR>", 1, true), "help text does not advertise <CR>")
  end

  -- Initial state
  assert_eq(browser.focused(), nil, "nothing focused initially")
  assert_false(browser.is_focused(), "is_focused() false initially")
  local info = browser.get(bid1)
  assert_eq(info.id, bid1, "get returns id")
  assert_eq(info.url, "https://one.example", "get returns url")
  assert_eq(info.focused, false, "get.focused false")
  assert_eq(info.can_go_back, false, "can_go_back false")
  assert_eq(info.can_go_forward, false, "can_go_forward false")
  assert_eq(info.zoom, 1.0, "zoom defaults to 1.0")
  assert_eq(info.bufnr, buf1, "get returns bufnr")
  assert_eq(browser.get(12345), nil, "get unknown id returns nil")
  info.url = "mutated"
  assert_eq(browser.get(bid1).url, "https://one.example", "get returns defensive copy")
  assert_eq(vim.b[buf1].vima_browser_focused, false, "buffer var false initially")

  -- focus_changed: bid1 gains focus
  local seq = 0
  local function emit(ev)
    seq = seq + 1
    ev.generation = gen
    ev.seq = seq
    return browser._on_event(ev)
  end
  local focus_events = {}
  local au_focus = vim.api.nvim_create_autocmd("User", {
    pattern = "VimaBrowserFocusChanged",
    callback = function(a)
      focus_events[#focus_events + 1] = a.data
    end,
  })
  assert_true(emit({ browser_id = bid1, event = "focus_changed", focused = true }))
  assert_eq(browser.focused(), bid1, "bid1 focused")
  assert_true(browser.is_focused(), "is_focused() true")
  assert_true(browser.is_focused(bid1), "is_focused(bid1) true")
  assert_false(browser.is_focused(bid2), "is_focused(bid2) false")
  assert_eq(browser.get(bid1).focused, true, "get(bid1).focused true")
  assert_eq(vim.b[buf1].vima_browser_focused, true, "buf1 var true")

  -- Switch focus to bid2 (nested data form)
  assert_true(emit({ browser_id = bid2, event = "focus_changed", data = { focused = true } }))
  assert_eq(browser.focused(), bid2, "bid2 focused")
  assert_eq(browser.get(bid1).focused, false, "bid1 no longer focused")
  assert_eq(vim.b[buf1].vima_browser_focused, false, "buf1 var cleared")
  assert_eq(vim.b[buf2].vima_browser_focused, true, "buf2 var true")
  local listed = browser.list()
  assert_eq(#listed, 2, "two browsers listed")
  for _, item in ipairs(listed) do
    assert_eq(item.focused, item.id == bid2, "list focused flag")
    assert_true(item.zoom ~= nil and item.can_go_back ~= nil and item.can_go_forward ~= nil, "list has extra fields")
  end

  -- bid2 loses focus
  assert_true(emit({ browser_id = bid2, event = "focus_changed", focused = false }))
  assert_eq(browser.focused(), nil, "nothing focused after blur event")
  assert_eq(vim.b[buf2].vima_browser_focused, false, "buf2 var cleared")
  flush_scheduled()
  assert_eq(#focus_events, 3, "three VimaBrowserFocusChanged autocmds")
  vim.api.nvim_del_autocmd(au_focus)

  -- history_changed
  local hist_events = {}
  local au_hist = vim.api.nvim_create_autocmd("User", {
    pattern = "VimaBrowserHistoryChanged",
    callback = function(a)
      hist_events[#hist_events + 1] = a.data
    end,
  })
  assert_true(emit({ browser_id = bid1, event = "history_changed", can_go_back = true, can_go_forward = false }))
  assert_eq(browser.get(bid1).can_go_back, true, "can_go_back updated")
  assert_eq(browser.get(bid1).can_go_forward, false, "can_go_forward updated")
  assert_true(emit({ browser_id = bid1, event = "history_changed", data = { can_go_back = false, can_go_forward = true } }))
  assert_eq(browser.get(bid1).can_go_back, false, "nested can_go_back")
  assert_eq(browser.get(bid1).can_go_forward, true, "nested can_go_forward")
  flush_scheduled()
  assert_eq(#hist_events, 2, "VimaBrowserHistoryChanged fired twice")
  assert_eq(hist_events[1].browser_id, bid1, "history autocmd carries browser_id")
  vim.api.nvim_del_autocmd(au_hist)

  -- blur()
  emit({ browser_id = bid1, event = "focus_changed", focused = true })
  reset_rpc_log()
  local ok, err = browser.blur()
  assert_true(ok, "blur ok")
  assert_eq(err, nil, "blur no error")
  local reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "one blur request")
  assert_eq(reqs[1].args[1].op, "blur", "op == blur")
  assert_eq(reqs[1].args[1].id, nil, "blur has no id")
  assert_eq(browser.focused(), nil, "blur clears focused_id")
  assert_eq(browser.get(bid1).focused, false, "blur clears entry.focused")
  assert_eq(vim.b[buf1].vima_browser_focused, false, "blur clears buffer var")

  -- scroll()
  reset_rpc_log()
  assert_true(browser.scroll(bid1, { dy = 3 }), "scroll ok")
  assert_true(browser.scroll(bid1, { to = "top" }), "scroll to top ok")
  assert_true(browser.scroll(bid1, { to = "bottom" }), "scroll to bottom ok")
  reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 3, "three scroll requests")
  assert_eq(reqs[1].args[1].op, "scroll", "op == scroll")
  assert_eq(reqs[1].args[1].id, bid1, "scroll id")
  assert_eq(reqs[1].args[1].opts.dy, 3, "scroll dy")
  assert_eq(reqs[1].args[1].opts.dx, nil, "scroll dx nil")
  assert_eq(reqs[2].args[1].opts.to, "top", "scroll to top")
  assert_eq(reqs[3].args[1].opts.to, "bottom", "scroll to bottom")
  reset_rpc_log()
  local sok, serr = browser.scroll(bid1, {})
  assert_false(sok, "scroll without dx/dy rejected")
  assert_true(type(serr) == "string", "scroll error message")
  assert_false(browser.scroll(bid1, { dx = 0, dy = 0 }), "zero scroll rejected")
  assert_false(browser.scroll(bid1, { dy = "x" }), "non-number scroll rejected")
  assert_false(browser.scroll(bid1, { to = "middle" }), "invalid scroll to rejected")
  assert_false(browser.scroll(bid1, { to = "top", dy = 1 }), "combining to with dy rejected")
  assert_false(browser.scroll(nil, { dy = 1 }), "scroll requires id")
  assert_false(browser.scroll(bid1, nil), "scroll requires opts")
  assert_eq(#find_requests("vima_browser_cmd"), 0, "invalid scrolls send no RPC")

  -- zoom
  reset_rpc_log()
  assert_true(browser.set_zoom(bid1, 1.5), "set_zoom ok")
  assert_eq(browser.get(bid1).zoom, 1.5, "zoom updated")
  assert_true(browser.zoom(bid1, 0.25), "zoom delta ok")
  assert_eq(browser.get(bid1).zoom, 1.75, "zoom incremented")
  assert_true(browser.set_zoom(bid1, 10), "set_zoom clamps high")
  assert_eq(browser.get(bid1).zoom, 5.0, "clamped to 5.0")
  assert_true(browser.set_zoom(bid1, 0.01), "set_zoom clamps low")
  assert_eq(browser.get(bid1).zoom, 0.25, "clamped to 0.25")
  assert_true(browser.zoom(bid1, -1), "zoom below min clamps")
  assert_eq(browser.get(bid1).zoom, 0.25, "still 0.25")
  assert_true(browser.reset_zoom(bid1), "reset_zoom ok")
  assert_eq(browser.get(bid1).zoom, 1.0, "zoom reset")
  reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 6, "six set_zoom requests")
  for _, r in ipairs(reqs) do
    assert_eq(r.args[1].op, "set_zoom", "op == set_zoom")
  end
  assert_eq(reqs[1].args[1].opts.factor, 1.5, "factor 1.5")
  assert_eq(reqs[3].args[1].opts.factor, 5.0, "factor clamped 5.0")
  assert_eq(reqs[4].args[1].opts.factor, 0.25, "factor clamped 0.25")
  assert_eq(reqs[6].args[1].opts.factor, 1.0, "factor reset 1.0")
  reset_rpc_log()
  assert_false(browser.set_zoom(bid1, 0), "zero zoom rejected")
  assert_false(browser.set_zoom(bid1, -1), "negative zoom rejected")
  assert_false(browser.set_zoom(bid1, math.huge), "infinite zoom rejected")
  assert_false(browser.zoom(bid1, "x"), "non-number delta rejected")
  assert_false(browser.zoom(nil, 1), "zoom requires id")
  assert_eq(#find_requests("vima_browser_cmd"), 0, "invalid zoom sends no RPC")

  -- hide / close clear focus
  emit({ browser_id = bid2, event = "focus_changed", focused = true })
  assert_eq(browser.focused(), bid2, "bid2 focused again")
  assert_true(browser.hide(bid2), "hide ok")
  assert_eq(browser.focused(), nil, "hide clears focus")
  assert_eq(browser.get(bid2).focused, false, "hide clears entry.focused")
  emit({ browser_id = bid1, event = "focus_changed", focused = true })
  assert_true(browser.close(bid1), "close ok")
  assert_eq(browser.focused(), nil, "close clears focus")
  assert_eq(browser.get(bid1), nil, "closed browser gone")

  -- closed event clears focus
  emit({ browser_id = bid2, event = "focus_changed", focused = true })
  emit({ browser_id = bid2, event = "closed" })
  assert_eq(browser.focused(), nil, "closed event clears focus")

  -- generation change resets focus
  local bid3 = assert(browser.open({ url = "https://three.example" }))
  emit({ browser_id = bid3, event = "focus_changed", focused = true })
  assert_eq(browser.focused(), bid3, "bid3 focused")
  vima._attach(102, gen + 1, { browser_allowed = true })
  assert_eq(browser.focused(), nil, "generation change resets focus")
  flush_scheduled()

  vim.cmd("silent! only!")
  request_handler = nil
end)

--------------------------------------------------------------------------------
-- Test 10: Vimium-style link hints label generation, filtering & activation
--------------------------------------------------------------------------------
run_test("10. Browser link hints labels, picker filtering, activation & custom actions", function()
  local vima = require("vima")
  local browser = require("vima.browser")

  -- Prefix-free property across 1-char and 2-char label sets
  for _, n in ipairs({ 1, 5, 26, 40, 100, 200 }) do
    local labels = browser._generate_hint_labels(n)
    assert_eq(#labels, n, "label count matches " .. n)
    local seen = {}
    for _, l in ipairs(labels) do
      assert_true(not seen[l], "unique label " .. l)
      seen[l] = true
    end
    for i = 1, #labels do
      for j = 1, #labels do
        if i ~= j then
          assert_false(vim.startswith(labels[j], labels[i]), labels[i] .. " must not prefix " .. labels[j])
        end
      end
    end
  end
  local small = browser._generate_hint_labels(4, "asdf")
  assert_eq(table.concat(small, ","), "a,s,d,f", "custom single-char alphabet")
  local two = browser._generate_hint_labels(6, "abc")
  assert_eq(#two, 6, "6 prefix-free labels from 3-char alphabet")

  local next_id = 500
  request_handler = function(_chan, method, args)
    if method == "vima_browser_cmd" then
      local p = args[1]
      if p.op == "open" then
        next_id = next_id + 1
        return { ok = true, id = next_id }
      end
      return { ok = true }
    end
    return nil
  end

  local gen = 50
  vima._attach(105, gen, { browser_allowed = true })
  vim.cmd("silent! only!")
  vim.api.nvim_win_set_buf(0, vim.api.nvim_create_buf(true, false))

  local bid = assert(browser.open({ url = "https://example.org", layout = "pane" }))
  flush_scheduled()

  -- Standalone browser rejects hints
  local win_bid = assert(browser.open({ url = "https://example.org", mode = "window" }))
  local ok_win, err_win = browser.hints(win_bid)
  assert_false(ok_win, "hints rejected on standalone window browser")
  assert_true(tostring(err_win):find("embedded", 1, true) ~= nil, "clear error message")

  -- Mock vim.fn.getcharstr to simulate typing a 2-char hint label and activating a link vs input
  local orig_getcharstr = vim.fn.getcharstr
  local keys = {}
  local key_idx = 0
  vim.fn.getcharstr = function()
    key_idx = key_idx + 1
    return keys[key_idx] or "\27"
  end

  local items_json = vim.json.encode({
    { i = 0, u = 0.1, v = 0.2, href = "https://example.org/a", tag = "a", editable = false, text = "Link A" },
    { i = 1, u = 0.2, v = 0.3, href = vim.NIL, tag = "input", editable = true, text = "Search" },
    { i = 2, u = 0.3, v = 0.4, href = "https://example.org/b", tag = "a", editable = false, text = "Link B" },
  })

  -- 1) Activate link: clears overlay, sends hints_activate, does NOT focus WebView
  reset_rpc_log()
  keys = { "a" }
  key_idx = 0
  assert_true(browser.hints(bid, { labels = "asd" }), "hints() starts collect")
  local reqs = find_requests("vima_browser_cmd")
  assert_eq(#reqs, 1, "hints_collect sent")
  assert_eq(reqs[1].args[1].op, "hints_collect", "op == hints_collect")
  local req_id = reqs[1].args[1].opts.req_id
  reset_rpc_log()
  assert_true(browser._on_hints_collected({
    generation = gen,
    browser_id = bid,
    req_id = req_id,
    ok = true,
    items_json = items_json,
  }), "_on_hints_collected accepted")
  flush_scheduled()
  reqs = find_requests("vima_browser_cmd")
  local ops = {}
  for _, r in ipairs(reqs) do
    ops[#ops + 1] = r.args[1].op
  end
  assert_eq(table.concat(ops, ","), "hints_set,hints_set,hints_activate", "overlay set, cleared, activated without focus")
  assert_eq(#reqs[1].args[1].opts.badges, 3, "3 badges shown")
  assert_eq(#reqs[2].args[1].opts.badges, 0, "overlay cleared")
  assert_eq(reqs[3].args[1].opts.index, 0, "activated index 0")

  -- 2) Activate editable input: also sends focus()
  reset_rpc_log()
  keys = { "s" }
  key_idx = 0
  assert_true(browser.hints(bid, { labels = "asd" }))
  req_id = find_requests("vima_browser_cmd")[1].args[1].opts.req_id
  reset_rpc_log()
  browser._on_hints_collected({
    generation = gen,
    browser_id = bid,
    req_id = req_id,
    ok = true,
    items_json = items_json,
  })
  flush_scheduled()
  reqs = find_requests("vima_browser_cmd")
  ops = {}
  for _, r in ipairs(reqs) do
    ops[#ops + 1] = r.args[1].op
  end
  assert_eq(table.concat(ops, ","), "hints_set,hints_set,hints_activate,focus", "editable input also focuses WebView")
  assert_eq(reqs[3].args[1].opts.index, 1, "activated editable index 1")

  -- 3) only_links + custom action: skips input, does NOT send hints_activate
  reset_rpc_log()
  keys = { "s" }
  key_idx = 0
  local custom_picked = nil
  assert_true(browser.hints(bid, {
    labels = "as",
    only_links = true,
    action = function(target)
      custom_picked = target
    end,
  }))
  req_id = find_requests("vima_browser_cmd")[1].args[1].opts.req_id
  reset_rpc_log()
  browser._on_hints_collected({
    generation = gen,
    browser_id = bid,
    req_id = req_id,
    ok = true,
    items_json = items_json,
  })
  flush_scheduled()
  assert_true(custom_picked ~= nil, "custom action called")
  assert_eq(custom_picked.href, "https://example.org/b", "only_links skipped input so 's' picked Link B")
  reqs = find_requests("vima_browser_cmd")
  ops = {}
  for _, r in ipairs(reqs) do
    ops[#ops + 1] = r.args[1].op
  end
  assert_eq(table.concat(ops, ","), "hints_set,hints_set", "custom action only sets and clears overlay")

  -- 4) Cancel with Esc clears overlay and sends no activate
  reset_rpc_log()
  keys = { "\27" }
  key_idx = 0
  assert_true(browser.hints(bid, { labels = "asd" }))
  req_id = find_requests("vima_browser_cmd")[1].args[1].opts.req_id
  reset_rpc_log()
  browser._on_hints_collected({
    generation = gen,
    browser_id = bid,
    req_id = req_id,
    ok = true,
    items_json = items_json,
  })
  flush_scheduled()
  reqs = find_requests("vima_browser_cmd")
  ops = {}
  for _, r in ipairs(reqs) do
    ops[#ops + 1] = r.args[1].op
  end
  assert_eq(table.concat(ops, ","), "hints_set,hints_set", "Esc clears overlay without activating")

  vim.fn.getcharstr = orig_getcharstr
  vim.cmd("silent! only!")
  request_handler = nil
end)

-- Restore mocks
vim.rpcnotify = orig_rpcnotify
vim.rpcrequest = orig_rpcrequest

io.write(string.format("\nSummary: %d passed, %d failed\n", passed, failed))
if failed > 0 then
  for _, f in ipairs(failures) do
    io.write(string.format("FAILED %s: %s\n", f.name, f.err))
  end
  os.exit(1)
end
os.exit(0)
