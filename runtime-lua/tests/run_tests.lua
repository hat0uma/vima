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
-- Test 1: Lazy plugin loading, attach snapshot/width_env, ZERO browser calls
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
  assert_true(cmds.VimaStrictMono ~= nil, "VimaStrictMono command registered")
  assert_true(cmds.VimaDetachWindow ~= nil, "VimaDetachWindow command registered")
  assert_true(cmds.VimaReattachWindow ~= nil, "VimaReattachWindow command registered")
  assert_true(cmds.VimaBrowserOpen ~= nil, "VimaBrowserOpen command registered")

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

  -- Must send snapshot and width_env, and ZERO browser commands
  local snaps = find_notifies("vima_grid_snapshot")
  local widths = find_notifies("vima_width_env")
  local browser_cmds = find_requests("vima_browser_cmd")
  assert_eq(#snaps, 1, "exactly one vima_grid_snapshot on attach")
  assert_eq(snaps[1].chan, 42, "snapshot sent on chan 42")
  assert_eq(snaps[1].args[1].generation, 1, "snapshot has generation 1")
  assert_true(#snaps[1].args[1].windows >= 1, "snapshot includes current window")
  assert_eq(#widths, 1, "exactly one vima_width_env on attach")
  assert_eq(widths[1].args[1].ambiwidth, "single", "ambiwidth reported as single")
  assert_eq(widths[1].args[1].cellwidths_count, 0, "cellwidths_count reported as 0")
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
-- Test 3: FR-1 Grid classification, WinClosed, setcellwidths() & strict mono
--------------------------------------------------------------------------------
run_test("3. Grid classification, WinClosed, setcellwidths & VimaStrictMono (FR-1 / T2)", function()
  local vima = require("vima")
  vima._attach(88, 4, { browser_allowed = true })
  reset_rpc_log()

  -- Open a split and set filetype
  vim.cmd("vsplit")
  local split_win = vim.api.nvim_get_current_win()
  local split_buf = vim.api.nvim_create_buf(true, true)
  vim.api.nvim_win_set_buf(split_win, split_buf)
  vim.bo[split_buf].filetype = "markdown"

  local metas = find_notifies("vima_win_meta")
  local found_md = false
  for _, m in ipairs(metas) do
    local p = m.args[1]
    if p.winid == split_win and p.filetype == "markdown" and p.is_float == false and p.is_external == false then
      found_md = true
    end
  end
  assert_true(found_md, "FileType autocmd emitted vima_win_meta with filetype=markdown")

  -- Open a real in-process terminal channel via nvim_open_term and fire TermOpen
  reset_rpc_log()
  local term_buf = vim.api.nvim_create_buf(false, true)
  vim.api.nvim_win_set_buf(split_win, term_buf)
  vim.api.nvim_open_term(term_buf, {})
  vim.api.nvim_exec_autocmds("TermOpen", { buffer = term_buf, modeline = false })
  local term_metas = find_notifies("vima_win_meta")
  local found_term = false
  for _, m in ipairs(term_metas) do
    if m.args[1].winid == split_win and m.args[1].buftype == "terminal" then
      found_term = true
    end
  end
  assert_true(found_term, "TermOpen emitted vima_win_meta with buftype=terminal")

  -- Float window classification
  local float_buf = vim.api.nvim_create_buf(false, true)
  local float_win = vim.api.nvim_open_win(float_buf, false, {
    relative = "editor",
    row = 1,
    col = 1,
    width = 10,
    height = 5,
  })
  local fmeta = vima.grid.window_meta(float_win)
  assert_true(fmeta ~= nil and fmeta.is_float == true and fmeta.is_external == false, "float classified properly")

  -- Closing windows emits vima_win_closed with exact winid
  reset_rpc_log()
  vim.api.nvim_win_close(float_win, true)
  vim.api.nvim_win_close(split_win, true)
  local closed_events = find_notifies("vima_win_closed")
  assert_eq(#closed_events, 2, "WinClosed emitted for both closed windows")
  assert_eq(closed_events[1].args[1].winid, float_win, "first WinClosed matches float_win")
  assert_eq(closed_events[2].args[1].winid, split_win, "second WinClosed matches split_win")

  -- setcellwidths() detection WITHOUT mutating user settings
  reset_rpc_log()
  vim.fn.setcellwidths({ { 0x2460, 0x2460, 2 } })
  -- setcellwidths does not fire OptionSet; ColorScheme or WinEnter catches it
  vim.api.nvim_exec_autocmds("ColorScheme", { modeline = false })
  local cw_events = find_notifies("vima_width_env")
  assert_eq(#cw_events, 1, "setcellwidths change detected on ColorScheme")
  assert_eq(cw_events[1].args[1].cellwidths_count, 1, "cellwidths_count == 1")
  assert_eq(cw_events[1].args[1].ambiwidth, "single", "ambiwidth still single")
  assert_eq(#vim.fn.getcellwidths(), 1, "SDK MUST NOT mutate user's setcellwidths")

  -- Repeated event with no change does NOT spam vima_width_env
  reset_rpc_log()
  vim.api.nvim_exec_autocmds("ColorScheme", { modeline = false })
  assert_eq(#find_notifies("vima_width_env"), 0, "unchanged width env does not re-emit")

  -- Restore setcellwidths and test ambiwidth OptionSet
  vim.fn.setcellwidths({})
  vim.o.ambiwidth = "double"
  local aw_events = find_notifies("vima_width_env")
  assert_true(#aw_events >= 1, "OptionSet ambiwidth emitted vima_width_env")
  local last_aw = aw_events[#aw_events].args[1]
  assert_eq(last_aw.ambiwidth, "double", "reported ambiwidth == double")
  assert_eq(last_aw.cellwidths_count, 0, "reported cellwidths_count == 0")
  assert_eq(vim.o.ambiwidth, "double", "SDK MUST NOT mutate user's ambiwidth")
  vim.o.ambiwidth = "single"

  -- Strict mono commands & API
  reset_rpc_log()
  vim.cmd("VimaStrictMono on")
  vim.cmd("VimaStrictMono off")
  vim.cmd("VimaStrictMono toggle")
  vima.toggle_strict_mono("filetype")
  local sm = find_notifies("vima_strict_mono")
  assert_eq(#sm, 4, "4 strict mono notifications sent")
  assert_eq(sm[1].args[1].enabled, true, "on -> enabled=true")
  assert_eq(sm[2].args[1].enabled, false, "off -> enabled=false")
  assert_eq(sm[3].args[1].enabled, nil, "toggle -> enabled=nil")
  assert_eq(sm[4].args[1].scope, "filetype", "toggle_strict_mono('filetype') sets scope")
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
