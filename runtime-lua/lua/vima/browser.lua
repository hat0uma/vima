-- FR-2: Embedded browser Lua API and event dispatch.
-- Requiring this module has zero side effects and NEVER initializes WebView2.

local M = {}

local EVENT_AUTOCMD = {
  navigation_starting = "VimaBrowserNavigationStarting",
  navigation_completed = "VimaBrowserNavigationCompleted",
  url_changed = "VimaBrowserUrlChanged",
  title_changed = "VimaBrowserTitleChanged",
  web_message = "VimaBrowserWebMessage",
  closed = "VimaBrowserClosed",
  focus_changed = "VimaBrowserFocusChanged",
  error = "VimaBrowserError",
}

local state = {
  generation = 0,
  caps = {},
  next_eval_req_id = 0,
  eval_callbacks = {},
  next_listener_id = 0,
  listeners = {},
  last_seq = 0,
  closed_seen = {},
  browsers = {},
  buf_to_id = {},
  last_id = nil,
  proxy_augroup = nil,
  sync_scheduled = false,
  attaching_id = nil,
}

local function core()
  return require("vima")
end

local function is_browser_permitted()
  if state.caps.browser_allowed == false or state.caps.browser == false then
    return false, "browser API is disabled for this connection"
  end
  return true, nil
end

local function default_float_bounds()
  local cols = vim.o.columns
  local lines = math.max(1, vim.o.lines - vim.o.cmdheight - 1)
  local width = math.max(20, math.floor(cols * 0.8))
  local height = math.max(8, math.floor(lines * 0.8))
  local col = math.max(0, math.floor((cols - width) / 2))
  local row = math.max(0, math.floor((lines - height) / 2))
  return {
    row = row,
    col = col,
    width = width,
    height = height,
  }
end

local function update_proxy_buffer(entry)
  local buf = entry and entry.bufnr
  if not buf or not vim.api.nvim_buf_is_valid(buf) then
    return
  end
  local heading = entry.title and entry.title ~= "" and entry.title or ("Vima Browser #" .. tostring(entry.id))
  local lines = {
    heading,
    entry.url or "",
    "",
    "Keys: Ctrl+\\ return focus to Neovim | <CR> focus browser",
    "Commands: :b# switch buffer | :bd / :VimaBrowserClose close | :VimaBrowserDetach pop out",
  }
  pcall(function()
    vim.bo[buf].modifiable = true
    vim.api.nvim_buf_set_lines(buf, 0, -1, false, lines)
    vim.bo[buf].modifiable = false
  end)
end

local function unlink_proxy_buffer(id, delete_buf)
  local entry = state.browsers[id]
  local buf = entry and entry.bufnr or nil
  if not buf then
    for b, bid in pairs(state.buf_to_id) do
      if bid == id then
        buf = b
        break
      end
    end
  end
  if entry then
    entry.bufnr = nil
  end
  if buf then
    state.buf_to_id[buf] = nil
    if delete_buf and vim.api.nvim_buf_is_valid(buf) then
      local ok = pcall(vim.api.nvim_buf_delete, buf, { force = true })
      if not ok then
        vim.schedule(function()
          if vim.api.nvim_buf_is_valid(buf) then
            pcall(vim.api.nvim_buf_delete, buf, { force = true })
          end
        end)
      end
    end
  end
end

local function find_visible_win_in_current_tab(buf, preferred_win)
  if not vim.api.nvim_buf_is_valid(buf) then
    return nil
  end
  local cur_tab = vim.api.nvim_get_current_tabpage()
  local cur_win = vim.api.nvim_get_current_win()
  local wins = vim.fn.win_findbuf(buf)
  local first_match = nil
  local preferred_match = nil
  for _, w in ipairs(wins) do
    if vim.api.nvim_win_is_valid(w) and vim.api.nvim_win_get_tabpage(w) == cur_tab then
      if w == cur_win then
        return w
      end
      if preferred_win and w == preferred_win then
        preferred_match = w
      end
      if not first_match then
        first_match = w
      end
    end
  end
  return preferred_match or first_match
end

local sync_proxy_browsers

local function schedule_proxy_sync()
  if state.sync_scheduled then
    return
  end
  state.sync_scheduled = true
  vim.schedule(function()
    state.sync_scheduled = false
    sync_proxy_browsers()
  end)
end

local function ensure_proxy_autocmds()
  if state.proxy_augroup then
    return
  end
  local group = vim.api.nvim_create_augroup("VimaBrowserProxy", { clear = true })
  state.proxy_augroup = group

  vim.api.nvim_create_autocmd({ "BufWinEnter", "WinEnter", "TabEnter", "BufWinLeave", "WinClosed" }, {
    group = group,
    callback = function()
      schedule_proxy_sync()
    end,
  })
  vim.api.nvim_create_autocmd({ "BufDelete", "BufWipeout" }, {
    group = group,
    callback = function(ev)
      local bid = state.buf_to_id[ev.buf]
      if bid ~= nil then
        unlink_proxy_buffer(bid, false)
        if state.browsers[bid] then
          M.close(bid)
        end
      end
    end,
  })
end

local function create_proxy_buffer()
  local buf = vim.api.nvim_create_buf(true, true)
  vim.bo[buf].bufhidden = "hide"
  vim.bo[buf].filetype = "vima-browser"
  vim.bo[buf].modifiable = false
  return buf
end

local function bind_proxy_buffer(entry, buf)
  ensure_proxy_autocmds()
  entry.bufnr = buf
  state.buf_to_id[buf] = entry.id
  vim.b[buf].vima_browser_id = entry.id
  pcall(vim.api.nvim_buf_set_name, buf, "vima://browser/" .. tostring(entry.id))
  update_proxy_buffer(entry)
  vim.keymap.set("n", "<CR>", function()
    if state.browsers[entry.id] then
      M.focus(entry.id)
    end
  end, { buffer = buf, silent = true, desc = "Focus embedded Vima browser" })
end

local function place_buffer_for_layout(buf, layout)
  local prev_win = vim.api.nvim_get_current_win()
  local prev_buf = vim.api.nvim_win_get_buf(prev_win)
  local created_win = false

  local ok_place, err_place = pcall(function()
    if layout == "vsplit" then
      vim.cmd("vsplit")
      created_win = true
    elseif layout == "split" then
      vim.cmd("split")
      created_win = true
    elseif layout == "tab" then
      vim.cmd("tabnew")
      created_win = true
    end
    vim.api.nvim_win_set_buf(0, buf)
  end)
  if not ok_place then
    if created_win and vim.api.nvim_win_is_valid(vim.api.nvim_get_current_win()) and vim.api.nvim_get_current_win() ~= prev_win then
      pcall(vim.api.nvim_win_close, 0, true)
    end
    return nil, tostring(err_place), nil
  end

  local target_win = vim.api.nvim_get_current_win()
  local rollback = function()
    if created_win then
      if vim.api.nvim_win_is_valid(target_win) then
        pcall(vim.api.nvim_win_close, target_win, true)
      end
    elseif vim.api.nvim_win_is_valid(prev_win) and vim.api.nvim_buf_is_valid(prev_buf) then
      pcall(vim.api.nvim_win_set_buf, prev_win, prev_buf)
    end
  end
  return target_win, nil, rollback
end

local function normalize_winid(winid)
  if winid == 0 then
    return vim.api.nvim_get_current_win()
  end
  return winid
end

local function is_pane_layout(layout)
  return layout == "pane" or layout == "current" or layout == "vsplit" or layout == "split" or layout == "tab"
end

--- Send a vima_browser_cmd request to the GUI host's RPC thread.
---@param op string
---@param id any
---@param cmd_opts table|nil
---@return any res
---@return string|nil err
local function send_cmd(op, id, cmd_opts)
  local c = core()
  if not c.is_attached() then
    return nil, "vima GUI is not attached"
  end

  local permitted, perm_err = is_browser_permitted()
  if not permitted then
    return nil, perm_err
  end

  local payload = {
    generation = c.generation(),
    op = op,
    id = id,
    opts = cmd_opts or {},
  }

  local res, err = c._request("vima_browser_cmd", payload)
  if err then
    return nil, err
  end

  if type(res) == "table" then
    if res.ok == false then
      return nil, tostring(res.error or "browser command failed")
    end
    if op == "open" then
      local bid = res.id or res.browser_id
      if bid == nil then
        return nil, tostring(res.error or "missing browser_id in response")
      end
      return bid, nil
    end
    return true, nil
  end

  if op == "open" then
    if type(res) == "number" or type(res) == "string" then
      return res, nil
    end
    return nil, "invalid browser_id returned by GUI"
  end

  if res == false then
    return nil, "browser command failed"
  end
  return true, nil
end

--- Open a browser instance.
---@param opts table|nil
---@return any browser_id
---@return string|nil err
function M.open(opts)
  opts = opts or {}
  local layout = opts.layout
  local mode = opts.mode
  local bounds = opts.bounds
  local winid = normalize_winid(opts.winid)
  local on_anchor_lost = opts.on_anchor_lost

  local use_proxy_buf = is_pane_layout(layout) or (opts.buffer == true and (mode == nil or mode == "pane"))
  if layout == "float" then
    mode = "float"
    bounds = bounds or default_float_bounds()
  elseif layout == "window" then
    mode = "window"
  elseif use_proxy_buf then
    mode = "pane"
    on_anchor_lost = on_anchor_lost or "hide"
  else
    mode = mode or "window"
  end

  local proxy_buf = nil
  local rollback_place = nil
  if use_proxy_buf then
    proxy_buf = create_proxy_buffer()
    local target_win, place_err, rollback = place_buffer_for_layout(proxy_buf, layout or "pane")
    if not target_win then
      pcall(vim.api.nvim_buf_delete, proxy_buf, { force = true })
      return nil, place_err
    end
    winid = target_win
    rollback_place = rollback
  end

  local cmd_opts = {
    url = opts.url,
    html = opts.html,
    base_url = opts.base_url,
    mode = mode,
    winid = winid,
    grid_id = opts.grid_id,
    bounds = bounds,
    title = opts.title,
    allow_js = opts.allow_js,
    allow_web_message = opts.allow_web_message,
    allowed_origins = opts.allowed_origins,
    on_anchor_lost = on_anchor_lost,
  }

  local browser_id, err = send_cmd("open", nil, cmd_opts)
  if browser_id == nil then
    if rollback_place then
      rollback_place()
    end
    if proxy_buf and vim.api.nvim_buf_is_valid(proxy_buf) then
      pcall(vim.api.nvim_buf_delete, proxy_buf, { force = true })
    end
    return nil, err
  end

  local entry = {
    id = browser_id,
    mode = mode,
    winid = mode == "pane" and winid or nil,
    bufnr = nil,
    url = opts.url or "",
    title = opts.title or "",
    on_anchor_lost = on_anchor_lost or "detach",
  }
  state.browsers[browser_id] = entry
  state.last_id = browser_id

  if proxy_buf then
    bind_proxy_buffer(entry, proxy_buf)
  end

  if type(opts.on_event) == "function" then
    M.on(browser_id, "*", opts.on_event)
  end

  return browser_id, nil
end

--- Close a browser instance.
---@param id any
---@return boolean, string|nil
function M.close(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("close", id, {})
  if ok ~= nil then
    unlink_proxy_buffer(id, true)
    state.browsers[id] = nil
    if state.last_id == id then
      state.last_id = nil
    end
  end
  return ok ~= nil, err
end

--- Focus a browser instance.
---@param id any
---@return boolean, string|nil
function M.focus(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("focus", id, {})
  if ok ~= nil then
    state.last_id = id
  end
  return ok ~= nil, err
end

--- Hide an embedded or standalone browser without destroying its page state.
---@param id any
---@return boolean, string|nil
function M.hide(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("hide", id, {})
  if ok ~= nil and state.browsers[id] then
    state.browsers[id].mode = "hidden"
    state.browsers[id].winid = nil
  end
  return ok ~= nil, err
end

--- Attach a browser instance to a pane or float surface.
---@param id any
---@param opts table|nil
---@return boolean, string|nil
function M.attach(id, opts)
  if id == nil then
    return false, "browser id is required"
  end
  opts = opts or {}
  local layout = opts.layout
  local mode = opts.mode
  local bounds = opts.bounds
  local winid = normalize_winid(opts.winid)
  local on_anchor_lost = opts.on_anchor_lost

  local use_proxy_buf = is_pane_layout(layout) or (opts.buffer == true and (mode == nil or mode == "pane"))
  if layout == "float" then
    mode = "float"
    bounds = bounds or default_float_bounds()
  elseif layout == "window" then
    return M.detach(id)
  elseif use_proxy_buf then
    mode = "pane"
    on_anchor_lost = on_anchor_lost or "hide"
  end

  local entry = state.browsers[id]
  local created_buf = nil
  local rollback_place = nil
  if use_proxy_buf then
    local buf = entry and entry.bufnr
    if not buf or not vim.api.nvim_buf_is_valid(buf) then
      buf = create_proxy_buffer()
      created_buf = buf
    end
    local prev_attaching = state.attaching_id
    state.attaching_id = id
    local target_win, place_err, rollback = place_buffer_for_layout(buf, layout or "pane")
    state.attaching_id = prev_attaching
    if not target_win then
      if created_buf and vim.api.nvim_buf_is_valid(created_buf) then
        pcall(vim.api.nvim_buf_delete, created_buf, { force = true })
      end
      return false, place_err
    end
    winid = target_win
    rollback_place = rollback
    if entry and created_buf then
      bind_proxy_buffer(entry, created_buf)
    end
  elseif mode == "float" then
    unlink_proxy_buffer(id, true)
  end

  local ok, err = send_cmd("attach", id, {
    mode = mode,
    winid = winid,
    grid_id = opts.grid_id,
    bounds = bounds,
    on_anchor_lost = on_anchor_lost,
  })
  if ok == nil then
    if created_buf then
      unlink_proxy_buffer(id, false)
      if rollback_place then
        rollback_place()
      end
      if vim.api.nvim_buf_is_valid(created_buf) then
        pcall(vim.api.nvim_buf_delete, created_buf, { force = true })
      end
    elseif rollback_place then
      rollback_place()
    end
    return false, err
  end

  if entry then
    entry.mode = mode or entry.mode
    entry.winid = mode == "pane" and winid or nil
    if on_anchor_lost then
      entry.on_anchor_lost = on_anchor_lost
    end
    if created_buf and not entry.bufnr then
      bind_proxy_buffer(entry, created_buf)
    end
  end
  state.last_id = id
  return true, nil
end

--- Detach a browser instance into a standalone OS window.
---@param id any
---@return boolean, string|nil
function M.detach(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("detach", id, {})
  if ok ~= nil then
    unlink_proxy_buffer(id, true)
    if state.browsers[id] then
      state.browsers[id].mode = "window"
      state.browsers[id].winid = nil
    end
    state.last_id = id
  end
  return ok ~= nil, err
end

--- Return a list of active browsers tracked in this session, sorted by id.
---@return table[]
function M.list()
  local out = {}
  for _, entry in pairs(state.browsers) do
    out[#out + 1] = {
      id = entry.id,
      mode = entry.mode,
      winid = entry.winid,
      bufnr = entry.bufnr,
      url = entry.url,
      title = entry.title,
    }
  end
  table.sort(out, function(a, b)
    if type(a.id) == "number" and type(b.id) == "number" then
      return a.id < b.id
    end
    return tostring(a.id) < tostring(b.id)
  end)
  return out
end

--- Find the browser attached to a window (defaults to current window).
---@param winid integer|nil
---@return any|nil browser_id
function M.get_by_win(winid)
  local w = normalize_winid(winid) or vim.api.nvim_get_current_win()
  if vim.api.nvim_win_is_valid(w) then
    local buf = vim.api.nvim_win_get_buf(w)
    if state.buf_to_id[buf] ~= nil then
      return state.buf_to_id[buf]
    end
  end
  for _, entry in pairs(state.browsers) do
    if entry.mode == "pane" and entry.winid == w then
      return entry.id
    end
  end
  return nil
end

--- Find the browser backed by a proxy buffer (defaults to current buffer).
---@param bufnr integer|nil
---@return any|nil browser_id
function M.get_by_buf(bufnr)
  local b = bufnr
  if b == nil or b == 0 then
    b = vim.api.nvim_get_current_buf()
  end
  return state.buf_to_id[b]
end

--- Resolve an optional browser id: explicit -> current window -> current buffer -> most recent active.
---@param id any|nil
---@return any|nil browser_id
function M.resolve_id(id)
  if id ~= nil then
    return id
  end
  local by_win = M.get_by_win(0)
  if by_win ~= nil then
    return by_win
  end
  local by_buf = M.get_by_buf(0)
  if by_buf ~= nil then
    return by_buf
  end
  if state.last_id ~= nil and state.browsers[state.last_id] ~= nil then
    return state.last_id
  end
  local all = M.list()
  if #all > 0 then
    return all[#all].id
  end
  return nil
end

sync_proxy_browsers = function()
  if not core().is_attached() then
    return
  end
  local ids = {}
  for id, entry in pairs(state.browsers) do
    if entry.bufnr ~= nil then
      ids[#ids + 1] = id
    end
  end
  for _, id in ipairs(ids) do
    local entry = state.browsers[id]
    if id ~= state.attaching_id and entry and entry.bufnr ~= nil then
      if not vim.api.nvim_buf_is_valid(entry.bufnr) then
        unlink_proxy_buffer(id, false)
        M.close(id)
      else
        local target_win = find_visible_win_in_current_tab(entry.bufnr, entry.winid)
        if target_win then
          if entry.mode ~= "pane" or entry.winid ~= target_win then
            M.attach(id, {
              mode = "pane",
              winid = target_win,
              on_anchor_lost = "hide",
            })
          end
        elseif entry.mode == "pane" then
          M.hide(id)
        end
      end
    end
  end
end

--- Navigate a browser instance to a URL.
---@param id any
---@param url string
---@return boolean, string|nil
function M.navigate(id, url)
  if id == nil then
    return false, "browser id is required"
  end
  if type(url) ~= "string" then
    return false, "url must be a string"
  end
  local ok, err = send_cmd("navigate", id, { url = url })
  return ok ~= nil, err
end

--- Load raw HTML into a browser instance.
---@param id any
---@param html string
---@param base_url string|nil
---@return boolean, string|nil
function M.set_html(id, html, base_url)
  if id == nil then
    return false, "browser id is required"
  end
  if type(html) ~= "string" then
    return false, "html must be a string"
  end
  local ok, err = send_cmd("set_html", id, {
    html = html,
    base_url = base_url,
  })
  return ok ~= nil, err
end

--- Reload the current page.
---@param id any
---@return boolean, string|nil
function M.reload(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("reload", id, {})
  return ok ~= nil, err
end

--- Navigate back in browser history.
---@param id any
---@return boolean, string|nil
function M.go_back(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("go_back", id, {})
  return ok ~= nil, err
end

--- Navigate forward in browser history.
---@param id any
---@return boolean, string|nil
function M.go_forward(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("go_forward", id, {})
  return ok ~= nil, err
end

--- Evaluate JavaScript in a browser instance and optionally receive the result asynchronously.
---@param id any
---@param code string
---@param cb fun(ok: boolean, result: any, err: string|nil)|nil
---@return integer|nil eval_req_id
---@return string|nil err
function M.eval_js(id, code, cb)
  if id == nil then
    return nil, "browser id is required"
  end
  if type(code) ~= "string" then
    return nil, "code must be a string"
  end

  state.next_eval_req_id = state.next_eval_req_id + 1
  local eval_req_id = state.next_eval_req_id
  local gen = core().generation()

  if type(cb) == "function" then
    state.eval_callbacks[eval_req_id] = {
      generation = gen,
      browser_id = id,
      cb = cb,
    }
  end

  local ok, err = send_cmd("eval_js", id, {
    code = code,
    eval_req_id = eval_req_id,
  })
  if not ok then
    state.eval_callbacks[eval_req_id] = nil
    return nil, err
  end

  return eval_req_id, nil
end

--- Post a message (string or JSON-serializable Lua value) to the page.
---@param id any
---@param payload any
---@return boolean, string|nil
function M.post_message(id, payload)
  if id == nil then
    return false, "browser id is required"
  end

  local encoded
  if type(payload) == "string" then
    encoded = payload
  else
    local ok_enc, json_str = pcall(vim.json.encode, payload)
    if not ok_enc then
      return false, "failed to encode post_message payload: " .. tostring(json_str)
    end
    encoded = json_str
  end

  local ok, err = send_cmd("post_message", id, { payload = encoded })
  return ok ~= nil, err
end

--- Register a Lua callback for browser events.
---@param browser_id_or_nil any|nil Filter by browser_id, or nil for all browsers
---@param event_name_or_star string|nil Event name, or "*" / nil for all events
---@param cb fun(event: table)
---@return fun() unsubscribe
function M.on(browser_id_or_nil, event_name_or_star, cb)
  assert(type(cb) == "function", "vima.browser.on: callback must be a function")

  state.next_listener_id = state.next_listener_id + 1
  local listener_id = state.next_listener_id
  local entry = {
    id = listener_id,
    browser_id = browser_id_or_nil,
    event = event_name_or_star or "*",
    cb = cb,
    generation = state.generation,
  }
  state.listeners[#state.listeners + 1] = entry

  local removed = false
  return function()
    if removed then
      return
    end
    removed = true
    for i = #state.listeners, 1, -1 do
      if state.listeners[i].id == listener_id then
        table.remove(state.listeners, i)
        break
      end
    end
  end
end

--- Remove per-browser listeners and fail pending eval callbacks after a browser closes.
---@param browser_id any
local function cleanup_browser(browser_id)
  unlink_proxy_buffer(browser_id, true)
  state.browsers[browser_id] = nil
  if state.last_id == browser_id then
    state.last_id = nil
  end

  for i = #state.listeners, 1, -1 do
    if state.listeners[i].browser_id == browser_id then
      table.remove(state.listeners, i)
    end
  end

  local pending = {}
  for req_id, entry in pairs(state.eval_callbacks) do
    if entry.browser_id == browser_id then
      pending[#pending + 1] = entry.cb
      state.eval_callbacks[req_id] = nil
    end
  end
  if #pending > 0 then
    local gen = state.generation
    vim.schedule(function()
      if state.generation ~= gen then
        return
      end
      for _, cb in ipairs(pending) do
        pcall(cb, false, nil, "browser closed")
      end
    end)
  end
end

--- Incoming GUI dispatch handler for browser events.
--- Security (FR-2): NEVER executes payload.data or web_message payloads as Lua or Ex commands.
---@param payload table
---@return boolean accepted
function M._on_event(payload)
  if type(payload) ~= "table" then
    return false
  end

  -- Drop stale events from earlier sessions / generations.
  if payload.generation ~= state.generation then
    return false
  end

  -- Enforce monotonically increasing per-generation sequence numbers when provided.
  if type(payload.seq) == "number" then
    if payload.seq <= state.last_seq then
      return false
    end
    state.last_seq = payload.seq
  end

  local browser_id = payload.browser_id
  if browser_id == nil then
    browser_id = payload.id
  end
  local event = payload.event or payload.kind
  if type(event) ~= "string" or event == "" then
    return false
  end

  -- Guarantee closed is delivered at most once, and ignore any late events after closed.
  if browser_id ~= nil and state.closed_seen[browser_id] then
    return false
  end
  if event == "closed" and browser_id ~= nil then
    state.closed_seen[browser_id] = true
  elseif browser_id ~= nil and state.browsers[browser_id] ~= nil then
    local entry = state.browsers[browser_id]
    local changed = false
    if event == "url_changed" or event == "navigation_completed" then
      local url = payload.url or (type(payload.data) == "table" and payload.data.url)
      if type(url) == "string" and url ~= "" and entry.url ~= url then
        entry.url = url
        changed = true
      end
    elseif event == "title_changed" then
      local title = payload.title or (type(payload.data) == "table" and payload.data.title)
      if type(title) == "string" and entry.title ~= title then
        entry.title = title
        changed = true
      end
    elseif event == "focus_changed" then
      local focused = payload.focused
      if focused == nil and type(payload.data) == "table" then
        focused = payload.data.focused
      end
      if focused == true then
        state.last_id = browser_id
      end
    end
    if changed and entry.bufnr ~= nil then
      vim.schedule(function()
        if state.browsers[browser_id] == entry then
          update_proxy_buffer(entry)
        end
      end)
    end
  end

  -- Snapshot matching callbacks before closed cleanup so closed listeners still fire.
  local matched = {}
  for _, listener in ipairs(state.listeners) do
    local id_matches = listener.browser_id == nil or listener.browser_id == browser_id
    local event_matches = listener.event == "*" or listener.event == event
    if id_matches and event_matches then
      matched[#matched + 1] = listener.cb
    end
  end

  if event == "closed" and browser_id ~= nil then
    cleanup_browser(browser_id)
  end

  local dispatch_gen = state.generation
  local event_data = vim.deepcopy(payload)
  event_data.browser_id = browser_id
  event_data.event = event

  vim.schedule(function()
    if state.generation ~= dispatch_gen then
      return
    end

    for _, cb in ipairs(matched) do
      local ok, cb_err = pcall(cb, event_data)
      if not ok then
        vim.notify("vima.browser event callback error: " .. tostring(cb_err), vim.log.levels.WARN)
      end
    end

    pcall(vim.api.nvim_exec_autocmds, "User", {
      pattern = "VimaBrowserEvent",
      modeline = false,
      data = event_data,
    })

    local specific_autocmd = EVENT_AUTOCMD[event]
    if specific_autocmd then
      pcall(vim.api.nvim_exec_autocmds, "User", {
        pattern = specific_autocmd,
        modeline = false,
        data = event_data,
      })
    end
  end)

  return true
end

--- Incoming GUI dispatch handler for eval_js results.
---@param payload table
---@return boolean accepted
function M._on_eval_result(payload)
  if type(payload) ~= "table" then
    return false
  end
  if payload.generation ~= state.generation then
    return false
  end

  local eval_req_id = payload.eval_req_id
  if eval_req_id == nil then
    return false
  end

  local entry = state.eval_callbacks[eval_req_id]
  state.eval_callbacks[eval_req_id] = nil
  if not entry or entry.generation ~= state.generation or type(entry.cb) ~= "function" then
    return false
  end

  local dispatch_gen = state.generation
  local ok_val = payload.ok == true
  local result_val = payload.result
  local err_val = payload.error

  vim.schedule(function()
    if state.generation ~= dispatch_gen then
      return
    end
    local ok, cb_err = pcall(entry.cb, ok_val, result_val, err_val)
    if not ok then
      vim.notify("vima.browser eval_js callback error: " .. tostring(cb_err), vim.log.levels.WARN)
    end
  end)

  return true
end

--- Called on attach / :restart to revoke old generation callbacks & permissions cleanly
--- without launching WebView2 (FR-5 / NFR-4).
---@param new_gen integer
---@param caps table|nil
function M._on_generation_change(new_gen, caps)
  local old_eval_callbacks = state.eval_callbacks

  state.generation = new_gen
  state.caps = type(caps) == "table" and vim.deepcopy(caps) or {}
  state.eval_callbacks = {}
  state.listeners = {}
  state.last_seq = 0
  state.closed_seen = {}
  state.browsers = {}
  state.buf_to_id = {}
  state.last_id = nil
  state.attaching_id = nil
  if state.proxy_augroup then
    pcall(vim.api.nvim_del_augroup_by_id, state.proxy_augroup)
    state.proxy_augroup = nil
  end

  if next(old_eval_callbacks) ~= nil then
    vim.schedule(function()
      for _, entry in pairs(old_eval_callbacks) do
        if type(entry.cb) == "function" then
          pcall(entry.cb, false, nil, "session restarted")
        end
      end
    end)
  end
end

return M
