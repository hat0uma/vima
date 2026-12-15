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
  local cmd_opts = {
    url = opts.url,
    html = opts.html,
    base_url = opts.base_url,
    mode = opts.mode or "window",
    winid = opts.winid,
    grid_id = opts.grid_id,
    bounds = opts.bounds,
    title = opts.title,
    allow_js = opts.allow_js,
    allow_web_message = opts.allow_web_message,
    allowed_origins = opts.allowed_origins,
  }

  local browser_id, err = send_cmd("open", nil, cmd_opts)
  if browser_id == nil then
    return nil, err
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
  local ok, err = send_cmd("attach", id, {
    mode = opts.mode,
    winid = opts.winid,
    grid_id = opts.grid_id,
    bounds = opts.bounds,
  })
  return ok ~= nil, err
end

--- Detach a browser instance into a standalone OS window.
---@param id any
---@return boolean, string|nil
function M.detach(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("detach", id, {})
  return ok ~= nil, err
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
