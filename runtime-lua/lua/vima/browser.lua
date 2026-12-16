-- FR-2: Embedded browser Lua API and event dispatch.
-- Requiring this module has zero side effects and NEVER initializes WebView2.

---@alias vima.browser.Id integer
---@alias vima.browser.Mode "window" | "pane" | "float" | "hidden"
---@alias vima.browser.Layout "window" | "vsplit" | "split" | "pane" | "current" | "tab" | "float"
---@alias vima.browser.AnchorLostPolicy "detach" | "hide"
---@alias vima.browser.EventName
---| "navigation_starting"
---| "navigation_completed"
---| "url_changed"
---| "title_changed"
---| "web_message"
---| "closed"
---| "focus_changed"
---| "history_changed"
---| "error"
---| "*"

---@class vima.browser.Bounds
---@field row? number Top row in grid cells (alias: `y`).
---@field col? number Left column in grid cells (alias: `x`).
---@field x? number Left column in grid cells (alias: `col`).
---@field y? number Top row in grid cells (alias: `row`).
---@field width number Width in grid cells (> 0).
---@field height number Height in grid cells (> 0).

---@class vima.browser.OpenOpts
---@field url? string Initial URL (`http://`, `https://`, `file:///`, or `about:blank`).
---@field html? string Raw HTML document to load (takes precedence over `url`).
---@field base_url? string Optional base URL associated with `html` (never grants web origin trust).
---@field mode? vima.browser.Mode Display mode (defaults to `"window"`, or `"pane"` / `"float"` when `layout` is set).
---@field layout? vima.browser.Layout High-level placement (`"vsplit"`, `"split"`, `"pane"`, `"tab"`, `"float"`, `"window"`).
---@field buffer? boolean Set to `false` to opt out of automatic proxy buffer management in `"pane"` mode.
---@field winid? integer Target Neovim window id for `"pane"` mode (`0` or `nil` means current window).
---@field grid_id? integer Target ext_multigrid id (advanced; used when `winid` is omitted).
---@field bounds? vima.browser.Bounds Cell rectangle for `"float"` mode (defaults to 80% centered when `layout = "float"`).
---@field title? string Initial title for standalone OS windows.
---@field allow_js? boolean Allow `eval_js` on local HTML or allowed origins (default `false`).
---@field allow_web_message? boolean Allow `post_message` / `web_message` events (default `false`).
---@field allowed_origins? string[] Trusted `scheme://host[:port]` origins allowed for JS/messages.
---@field on_anchor_lost? vima.browser.AnchorLostPolicy What to do if the pane/float anchor disappears (`"hide"` for proxy panes, `"detach"` otherwise).
---@field on_event? fun(event: vima.browser.Event) Convenience listener subscribed to all events (`"*"`) for this browser.

---@class vima.browser.AttachOpts
---@field mode? vima.browser.Mode Target mode (`"pane"`, `"float"`, `"window"`, `"hidden"`).
---@field layout? vima.browser.Layout High-level placement (`"pane"`, `"vsplit"`, `"split"`, `"tab"`, `"float"`, `"window"`).
---@field buffer? boolean Set to `false` to opt out of automatic proxy buffer management in `"pane"` mode.
---@field winid? integer Target Neovim window id for `"pane"` mode (`0` or `nil` means current window).
---@field grid_id? integer Target ext_multigrid id.
---@field bounds? vima.browser.Bounds Cell rectangle for `"float"` mode.
---@field on_anchor_lost? vima.browser.AnchorLostPolicy Behavior when the anchor disappears (`"detach"` or `"hide"`).

---@class vima.browser.ScrollOpts
---@field dx? number Horizontal scroll steps (`dx > 0` right, `dx < 0` left).
---@field dy? number Vertical scroll steps (`dy > 0` down, `dy < 0` up).
---@field to? "top" | "bottom" Jump directly to the top or bottom of the page (mutually exclusive with `dx`/`dy`).

---@class vima.browser.HintTarget
---@field i integer Zero-based target index in the host's collected list.
---@field u number Normalized horizontal viewport position (`0.0` to `1.0`).
---@field v number Normalized vertical viewport position (`0.0` to `1.0`).
---@field href? string Resolved link URL if the element is (or is inside) an `<a href>`.
---@field tag string Lowercase HTML tag name (e.g. `"a"`, `"button"`, `"input"`).
---@field editable boolean True when activating focuses a text/editable input.
---@field text string Short visible label/text of the element.
---@field label string Assigned hint label (e.g. `"a"`, `"sa"`).

---@class vima.browser.HintOpts
---@field labels? string Alphabet used to generate prefix-free hint labels (default `"asdfghjklqwertyuiopzxcvbnm"`).
---@field only_links? boolean Only show hints for elements with an `href` (default `false`).
---@field focus_on_input? boolean Focus WebView automatically when activating an editable input (default `true`).
---@field filter? fun(target: vima.browser.HintTarget): boolean Optional predicate to filter hint targets.
---@field action? fun(target: vima.browser.HintTarget) Custom callback invoked with the chosen target instead of clicking it.

---@class vima.browser.Info
---@field id vima.browser.Id Browser instance id.
---@field mode vima.browser.Mode Current display mode.
---@field winid? integer Attached Neovim window id when in `"pane"` mode.
---@field bufnr? integer Backing proxy buffer number, if any.
---@field url string Last known URL.
---@field title string Last known document title.
---@field focused boolean Whether this browser's WebView currently holds keyboard focus.
---@field can_go_back boolean Whether browser history can navigate back.
---@field can_go_forward boolean Whether browser history can navigate forward.
---@field zoom number Current zoom factor (`0.25` to `5.0`, default `1.0`).

---@class vima.browser.Event
---@field generation integer Connection generation number.
---@field seq? integer Monotonic per-generation event sequence number.
---@field browser_id vima.browser.Id Browser instance id.
---@field event vima.browser.EventName Event name.
---@field url? string URL (for navigation/url events).
---@field title? string Document title (for `title_changed`).
---@field success? boolean Navigation success flag (for `navigation_completed`).
---@field status_code? integer HTTP status code (for `navigation_completed`).
---@field origin? string Sender origin (for `web_message`).
---@field data? any Event payload data (`string` for `web_message`).
---@field focused? boolean Focus state (for `focus_changed`).
---@field can_go_back? boolean History back availability (for `history_changed`).
---@field can_go_forward? boolean History forward availability (for `history_changed`).
---@field error? string Error message (for `error`).

---@class vima.browser
local M = {}

local EVENT_AUTOCMD = {
  navigation_starting = "VimaBrowserNavigationStarting",
  navigation_completed = "VimaBrowserNavigationCompleted",
  url_changed = "VimaBrowserUrlChanged",
  title_changed = "VimaBrowserTitleChanged",
  web_message = "VimaBrowserWebMessage",
  closed = "VimaBrowserClosed",
  focus_changed = "VimaBrowserFocusChanged",
  history_changed = "VimaBrowserHistoryChanged",
  error = "VimaBrowserError",
}

local state = {
  generation = 0,
  caps = {},
  next_eval_req_id = 0,
  eval_callbacks = {},
  next_hint_req_id = 0,
  hint_callbacks = {},
  hint_active = false,
  next_listener_id = 0,
  listeners = {},
  last_seq = 0,
  closed_seen = {},
  browsers = {},
  buf_to_id = {},
  last_id = nil,
  focused_id = nil,
  proxy_augroup = nil,
  sync_scheduled = false,
  attaching_id = nil,
}

local function core()
  return require("vima")
end

local ZOOM_MIN = 0.25
local ZOOM_MAX = 5.0
local DEFAULT_HINT_LABELS = "asdfghjklqwertyuiopzxcvbnm"

local REDRAW_EVENTS = {
  focus_changed = true,
  url_changed = true,
  title_changed = true,
  history_changed = true,
  navigation_completed = true,
  closed = true,
}

local function schedule_redrawstatus()
  vim.schedule(function()
    if vim.v.exiting == vim.NIL then
      pcall(vim.cmd.redrawstatus, { bang = true })
    end
  end)
end

local function is_finite_number(v)
  return type(v) == "number" and v == v and v ~= math.huge and v ~= -math.huge
end

local function set_buf_focused_flag(entry)
  local buf = entry and entry.bufnr
  if buf and vim.api.nvim_buf_is_valid(buf) then
    vim.b[buf].vima_browser_focused = entry.focused == true
  end
end

--- Clear the focused flag of a browser (if it is the focused one). Returns true when changed.
local function clear_focus(id)
  local entry = state.browsers[id]
  local changed = false
  if entry and entry.focused then
    entry.focused = false
    set_buf_focused_flag(entry)
    changed = true
  end
  if state.focused_id == id then
    state.focused_id = nil
    changed = true
  end
  return changed
end

local function snapshot(entry)
  return {
    id = entry.id,
    mode = entry.mode,
    winid = entry.winid,
    bufnr = entry.bufnr,
    url = entry.url,
    title = entry.title,
    focused = entry.focused == true,
    can_go_back = entry.can_go_back == true,
    can_go_forward = entry.can_go_forward == true,
    zoom = entry.zoom or 1.0,
  }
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
    "Keys: Ctrl+\\ return focus to Neovim (no default keymaps; map require('vima.browser').focus() yourself)",
    "Commands: :VimaBrowserFocus focus | :b# switch buffer | :bd / :VimaBrowserClose close | :VimaBrowserDetach pop out",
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
  vim.bo[buf].buftype = "nowrite"
  vim.bo[buf].bufhidden = "hide"
  vim.bo[buf].swapfile = false
  vim.bo[buf].filetype = "vima-browser"
  vim.bo[buf].modifiable = false
  vim.b[buf].snacks_main = true
  return buf
end

local function bind_proxy_buffer(entry, buf)
  ensure_proxy_autocmds()
  entry.bufnr = buf
  state.buf_to_id[buf] = entry.id
  vim.b[buf].vima_browser_id = entry.id
  vim.b[buf].vima_browser_focused = entry.focused == true
  pcall(vim.api.nvim_buf_set_name, buf, "vima://browser/" .. tostring(entry.id))
  update_proxy_buffer(entry)
  schedule_redrawstatus()
end

local function place_buffer_for_layout(buf, layout, target_winid)
  local prev_win = (target_winid and vim.api.nvim_win_is_valid(target_winid)) and target_winid
    or vim.api.nvim_get_current_win()
  local prev_buf = vim.api.nvim_win_get_buf(prev_win)
  local created_win = false
  local target_win = prev_win

  local ok_place, err_place = pcall(function()
    if layout == "vsplit" then
      vim.cmd("vsplit")
      created_win = true
      target_win = vim.api.nvim_get_current_win()
      vim.cmd("hide buffer " .. buf)
    elseif layout == "split" then
      vim.cmd("split")
      created_win = true
      target_win = vim.api.nvim_get_current_win()
      vim.cmd("hide buffer " .. buf)
    elseif layout == "tab" then
      vim.cmd("tab sbuffer " .. buf)
      created_win = true
      target_win = vim.api.nvim_get_current_win()
    else
      vim.api.nvim_win_call(prev_win, function()
        pcall(vim.cmd, "normal! m'")
        vim.cmd("hide buffer " .. buf)
      end)
      target_win = prev_win
    end
  end)
  if not ok_place then
    if created_win and vim.api.nvim_win_is_valid(vim.api.nvim_get_current_win()) and vim.api.nvim_get_current_win() ~= prev_win then
      pcall(vim.api.nvim_win_close, 0, true)
    end
    return nil, tostring(err_place), nil
  end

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
---@param opts? vima.browser.OpenOpts
---@return vima.browser.Id|nil browser_id
---@return string|nil err
function M.open(opts)
  opts = opts or {}
  local layout = opts.layout
  local mode = opts.mode
  local bounds = opts.bounds
  local winid = normalize_winid(opts.winid)
  local on_anchor_lost = opts.on_anchor_lost

  local use_proxy_buf = is_pane_layout(layout)
    or (mode == "pane" and opts.buffer ~= false and not (opts.grid_id ~= nil and winid == nil))
    or (opts.buffer == true and (mode == nil or mode == "pane"))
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
    local target_win, place_err, rollback = place_buffer_for_layout(proxy_buf, layout or "pane", winid)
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
    focused = false,
    can_go_back = false,
    can_go_forward = false,
    zoom = 1.0,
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
---@param id vima.browser.Id
---@return boolean ok
---@return string|nil err
function M.close(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("close", id, {})
  if ok ~= nil then
    if clear_focus(id) then
      schedule_redrawstatus()
    end
    unlink_proxy_buffer(id, true)
    state.browsers[id] = nil
    if state.last_id == id then
      state.last_id = nil
    end
  end
  return ok ~= nil, err
end

--- Focus a browser instance.
---@param id vima.browser.Id
---@return boolean ok
---@return string|nil err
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
---@param id vima.browser.Id
---@return boolean ok
---@return string|nil err
function M.hide(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("hide", id, {})
  if ok ~= nil and clear_focus(id) then
    schedule_redrawstatus()
  end
  if ok ~= nil and state.browsers[id] then
    state.browsers[id].mode = "hidden"
    state.browsers[id].winid = nil
  end
  return ok ~= nil, err
end

--- Attach a browser instance to a pane or float surface.
---@param id vima.browser.Id
---@param opts? vima.browser.AttachOpts
---@return boolean ok
---@return string|nil err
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
  local entry = state.browsers[id]

  local already_showing_proxy = entry ~= nil
    and entry.bufnr ~= nil
    and vim.api.nvim_buf_is_valid(entry.bufnr)
    and winid ~= nil
    and vim.api.nvim_win_is_valid(winid)
    and vim.api.nvim_win_get_buf(winid) == entry.bufnr
  local use_proxy_buf = is_pane_layout(layout)
    or (mode == "pane" and opts.buffer ~= false and not (opts.grid_id ~= nil and winid == nil) and not already_showing_proxy)
    or (opts.buffer == true and (mode == nil or mode == "pane"))
  if layout == "float" then
    mode = "float"
    bounds = bounds or default_float_bounds()
  elseif layout == "window" then
    return M.detach(id)
  elseif use_proxy_buf or (mode == "pane" and entry and entry.bufnr ~= nil) then
    mode = "pane"
    on_anchor_lost = on_anchor_lost or "hide"
  end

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
    local target_win, place_err, rollback = place_buffer_for_layout(buf, layout or "pane", winid)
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
---@param id vima.browser.Id
---@return boolean ok
---@return string|nil err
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
---@return vima.browser.Info[]
function M.list()
  local out = {}
  for _, entry in pairs(state.browsers) do
    out[#out + 1] = snapshot(entry)
  end
  table.sort(out, function(a, b)
    if type(a.id) == "number" and type(b.id) == "number" then
      return a.id < b.id
    end
    return tostring(a.id) < tostring(b.id)
  end)
  return out
end

--- Return a defensive copy of a tracked browser's state, or nil.
---@param id vima.browser.Id
---@return vima.browser.Info|nil
function M.get(id)
  if id == nil then
    return nil
  end
  local entry = state.browsers[id]
  if not entry then
    return nil
  end
  return snapshot(entry)
end

--- Return the id of the browser whose WebView currently has keyboard focus, or nil.
---@return vima.browser.Id|nil
function M.focused()
  return state.focused_id
end

--- With no id: whether any browser has focus. With an id: whether that browser has focus.
---@param id? vima.browser.Id
---@return boolean
function M.is_focused(id)
  if id == nil then
    return state.focused_id ~= nil
  end
  return state.focused_id == id
end

--- Return keyboard focus from the focused browser to Neovim.
---@return boolean ok
---@return string|nil err
function M.blur()
  local ok, err = send_cmd("blur", nil, {})
  if ok ~= nil then
    local changed = false
    if state.focused_id ~= nil then
      changed = clear_focus(state.focused_id) or changed
    end
    for id, entry in pairs(state.browsers) do
      if entry.focused then
        changed = clear_focus(id) or changed
      end
    end
    if changed then
      schedule_redrawstatus()
    end
  end
  return ok ~= nil, err
end

--- Scroll a browser page by a number of steps (`dx`/`dy`) or jump to `"top"` / `"bottom"` (`to`).
---@param id vima.browser.Id
---@param opts vima.browser.ScrollOpts
---@return boolean ok
---@return string|nil err
function M.scroll(id, opts)
  if id == nil then
    return false, "browser id is required"
  end
  if type(opts) ~= "table" then
    return false, "scroll opts must be a table"
  end
  local dx, dy, to = opts.dx, opts.dy, opts.to
  if to ~= nil then
    if to ~= "top" and to ~= "bottom" then
      return false, "scroll to must be 'top' or 'bottom'"
    end
    if dx ~= nil or dy ~= nil then
      return false, "scroll cannot combine 'to' with dx/dy"
    end
    local ok, err = send_cmd("scroll", id, { to = to })
    return ok ~= nil, err
  end
  if dx ~= nil and not is_finite_number(dx) then
    return false, "dx must be a finite number"
  end
  if dy ~= nil and not is_finite_number(dy) then
    return false, "dy must be a finite number"
  end
  if (dx == nil or dx == 0) and (dy == nil or dy == 0) then
    return false, "scroll requires a non-zero dx or dy"
  end
  local ok, err = send_cmd("scroll", id, { dx = dx, dy = dy })
  return ok ~= nil, err
end

--- Set the zoom factor of a browser (clamped to [0.25, 5.0]).
---@param id vima.browser.Id
---@param factor number
---@return boolean ok
---@return string|nil err
function M.set_zoom(id, factor)
  if id == nil then
    return false, "browser id is required"
  end
  if not is_finite_number(factor) or factor <= 0 then
    return false, "zoom factor must be a positive finite number"
  end
  local clamped = math.min(ZOOM_MAX, math.max(ZOOM_MIN, factor))
  local ok, err = send_cmd("set_zoom", id, { factor = clamped })
  if ok ~= nil and state.browsers[id] then
    state.browsers[id].zoom = clamped
    schedule_redrawstatus()
  end
  return ok ~= nil, err
end

--- Adjust the zoom factor of a browser by a delta.
---@param id vima.browser.Id
---@param delta number
---@return boolean ok
---@return string|nil err
function M.zoom(id, delta)
  if id == nil then
    return false, "browser id is required"
  end
  if not is_finite_number(delta) then
    return false, "zoom delta must be a finite number"
  end
  local entry = state.browsers[id]
  -- Floor at the minimum so zooming out past the limit clamps instead of failing validation.
  local next_factor = math.max(ZOOM_MIN, (entry and entry.zoom or 1.0) + delta)
  return M.set_zoom(id, next_factor)
end

--- Reset the zoom factor of a browser to 1.0.
---@param id vima.browser.Id
---@return boolean ok
---@return string|nil err
function M.reset_zoom(id)
  return M.set_zoom(id, 1.0)
end

--- Generate `count` prefix-free hint labels from `alphabet` (home-row single chars first).
---@param count integer
---@param alphabet? string
---@return string[]
function M._generate_hint_labels(count, alphabet)
  if count <= 0 then
    return {}
  end
  local raw = (type(alphabet) == "string" and alphabet ~= "") and alphabet or DEFAULT_HINT_LABELS
  local chars = {}
  local seen = {}
  for i = 1, #raw do
    local ch = raw:sub(i, i):lower()
    if ch:match("[%w]") and not seen[ch] then
      seen[ch] = true
      chars[#chars + 1] = ch
    end
  end
  if #chars < 2 then
    chars = {}
    for i = 1, #DEFAULT_HINT_LABELS do
      chars[i] = DEFAULT_HINT_LABELS:sub(i, i)
    end
  end

  local k = #chars
  if count <= k then
    local out = {}
    for i = 1, count do
      out[i] = chars[i]
    end
    return out
  end

  if count <= k * k then
    local single = math.max(0, math.min(k - 1, math.floor((k * k - count) / (k - 1))))
    local out = {}
    for i = 1, single do
      out[#out + 1] = chars[i]
    end
    for p = single + 1, k do
      for q = 1, k do
        out[#out + 1] = chars[p] .. chars[q]
        if #out >= count then
          return out
        end
      end
    end
    return out
  end

  local out = {}
  for a = 1, k do
    for b = 1, k do
      for c = 1, k do
        out[#out + 1] = chars[a] .. chars[b] .. chars[c]
        if #out >= count then
          return out
        end
      end
    end
  end
  return out
end

local function normalize_hint_items(raw_items)
  local out = {}
  if type(raw_items) ~= "table" then
    return out
  end
  for _, item in ipairs(raw_items) do
    if type(item) == "table" and type(item.i) == "number" and type(item.u) == "number" and type(item.v) == "number" then
      local href = item.href
      if href == vim.NIL or type(href) ~= "string" or href == "" then
        href = nil
      end
      out[#out + 1] = {
        i = item.i,
        u = item.u,
        v = item.v,
        href = href,
        tag = type(item.tag) == "string" and item.tag or "",
        editable = item.editable == true,
        text = type(item.text) == "string" and item.text or "",
        label = "",
      }
    end
  end
  return out
end

local function run_hint_picker(id, raw_items, opts)
  if state.hint_active then
    return
  end
  local items = {}
  for _, item in ipairs(normalize_hint_items(raw_items)) do
    local ok_link = (not opts.only_links) or (item.href ~= nil)
    local ok_filter = true
    if ok_link and type(opts.filter) == "function" then
      local ok_f, keep = pcall(opts.filter, item)
      ok_filter = ok_f and keep == true
    end
    if ok_link and ok_filter then
      items[#items + 1] = item
    end
  end

  if #items == 0 then
    send_cmd("hints_set", id, { badges = {} })
    vim.notify("vima.browser: no hint targets in view", vim.log.levels.INFO)
    return
  end

  local labels = M._generate_hint_labels(#items, opts.labels)
  for idx, item in ipairs(items) do
    item.label = labels[idx]
  end

  local bs_key = vim.api.nvim_replace_termcodes("<BS>", true, false, true)
  local function show_overlay(typed)
    local badges = {}
    for _, item in ipairs(items) do
      if typed == "" or vim.startswith(item.label, typed) then
        badges[#badges + 1] = {
          u = item.u,
          v = item.v,
          label = item.label,
          matched = #typed,
        }
      end
    end
    send_cmd("hints_set", id, { badges = badges })
    pcall(vim.api.nvim_echo, { { "Hint: " .. typed, "ModeMsg" } }, false, {})
    return badges
  end

  state.hint_active = true
  local chosen = nil
  local typed = ""

  local ok_loop = pcall(function()
    show_overlay("")
    while true do
      local ok_ch, ch = pcall(vim.fn.getcharstr)
      if not ok_ch or type(ch) ~= "string" or ch == "" then
        break
      end
      if ch == bs_key or ch == "\8" then
        if #typed > 0 then
          typed = typed:sub(1, -2)
          show_overlay(typed)
        else
          break
        end
      elseif ch == "\27" or ch == "\3" or ch:byte(1) == 128 then
        break
      else
        local next_typed = typed .. ch:lower()
        local matches = {}
        for _, item in ipairs(items) do
          if vim.startswith(item.label, next_typed) then
            matches[#matches + 1] = item
          end
        end
        if #matches == 0 then
          break
        elseif #matches == 1 and matches[1].label == next_typed then
          chosen = matches[1]
          break
        else
          typed = next_typed
          show_overlay(typed)
        end
      end
    end
  end)

  state.hint_active = false
  pcall(vim.api.nvim_echo, { { "" } }, false, {})
  send_cmd("hints_set", id, { badges = {} })

  if ok_loop and chosen then
    if type(opts.action) == "function" then
      local ok_act, act_err = pcall(opts.action, chosen)
      if not ok_act then
        vim.notify("vima.browser hints action error: " .. tostring(act_err), vim.log.levels.WARN)
      end
    else
      send_cmd("hints_activate", id, { index = chosen.i })
      if chosen.editable and opts.focus_on_input ~= false then
        M.focus(id)
      end
    end
  end
end

--- Start Vimium-style link hints on an embedded (`pane` / `float`) browser.
--- Renders hint badges on Vima's DirectComposition Overlay Layer (unaffected by page CSP
--- and safe with `allow_js = false`).
---@param id vima.browser.Id
---@param opts? vima.browser.HintOpts
---@return boolean ok
---@return string|nil err
function M.hints(id, opts)
  if id == nil then
    return false, "browser id is required"
  end
  if state.hint_active then
    return false, "hint mode is already active"
  end
  opts = opts or {}
  local entry = state.browsers[id]
  if entry and entry.mode ~= "pane" and entry.mode ~= "float" then
    return false, "hints require an embedded pane or float browser"
  end

  state.next_hint_req_id = state.next_hint_req_id + 1
  local req_id = state.next_hint_req_id
  local gen = core().generation()
  state.hint_callbacks[req_id] = {
    generation = gen,
    browser_id = id,
    opts = opts,
  }

  local ok, err = send_cmd("hints_collect", id, { req_id = req_id })
  if not ok then
    state.hint_callbacks[req_id] = nil
    return false, err
  end
  return true, nil
end

--- Find the browser attached to a window (defaults to current window).
---@param winid? integer
---@return vima.browser.Id|nil browser_id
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
---@param bufnr? integer
---@return vima.browser.Id|nil browser_id
function M.get_by_buf(bufnr)
  local b = bufnr
  if b == nil or b == 0 then
    b = vim.api.nvim_get_current_buf()
  end
  return state.buf_to_id[b]
end

--- Resolve an optional browser id: explicit -> current window -> current buffer -> most recent active.
---@param id? vima.browser.Id
---@return vima.browser.Id|nil browser_id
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
            local ok, err = M.attach(id, {
              mode = "pane",
              winid = target_win,
              on_anchor_lost = "hide",
            })
            if not ok and err then
              vim.notify("vima.browser: " .. tostring(err), vim.log.levels.WARN)
            end
          end
        elseif entry.mode == "pane" then
          local ok, err = M.hide(id)
          if not ok and err then
            vim.notify("vima.browser: " .. tostring(err), vim.log.levels.WARN)
          end
        end
      end
    end
  end
end

--- Navigate a browser instance to a URL.
---@param id vima.browser.Id
---@param url string
---@return boolean ok
---@return string|nil err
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
---@param id vima.browser.Id
---@param html string
---@param base_url? string
---@return boolean ok
---@return string|nil err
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
---@param id vima.browser.Id
---@return boolean ok
---@return string|nil err
function M.reload(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("reload", id, {})
  return ok ~= nil, err
end

--- Navigate back in browser history.
---@param id vima.browser.Id
---@return boolean ok
---@return string|nil err
function M.go_back(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("go_back", id, {})
  return ok ~= nil, err
end

--- Navigate forward in browser history.
---@param id vima.browser.Id
---@return boolean ok
---@return string|nil err
function M.go_forward(id)
  if id == nil then
    return false, "browser id is required"
  end
  local ok, err = send_cmd("go_forward", id, {})
  return ok ~= nil, err
end

--- Evaluate JavaScript in a browser instance and optionally receive the result asynchronously.
---@param id vima.browser.Id
---@param code string
---@param cb? fun(ok: boolean, result: any, err: string|nil)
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
---@param id vima.browser.Id
---@param payload any
---@return boolean ok
---@return string|nil err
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
---@param browser_id_or_nil? vima.browser.Id Filter by browser_id, or nil for all browsers
---@param event_name_or_star? vima.browser.EventName Event name, or "*" / nil for all events
---@param cb fun(event: vima.browser.Event)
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
  if clear_focus(browser_id) then
    schedule_redrawstatus()
  end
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
  for req_id, entry in pairs(state.hint_callbacks) do
    if entry.browser_id == browser_id then
      state.hint_callbacks[req_id] = nil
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
        for other_id, other in pairs(state.browsers) do
          if other_id ~= browser_id and other.focused then
            other.focused = false
            set_buf_focused_flag(other)
          end
        end
        entry.focused = true
        state.focused_id = browser_id
        state.last_id = browser_id
        set_buf_focused_flag(entry)
      elseif focused == false then
        entry.focused = false
        if state.focused_id == browser_id then
          state.focused_id = nil
        end
        set_buf_focused_flag(entry)
      end
    elseif event == "history_changed" then
      local data = type(payload.data) == "table" and payload.data or {}
      local back = payload.can_go_back
      if back == nil then
        back = data.can_go_back
      end
      local fwd = payload.can_go_forward
      if fwd == nil then
        fwd = data.can_go_forward
      end
      if type(back) == "boolean" then
        entry.can_go_back = back
      end
      if type(fwd) == "boolean" then
        entry.can_go_forward = fwd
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

  if REDRAW_EVENTS[event] then
    schedule_redrawstatus()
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

--- Incoming GUI dispatch handler for link-hint collection results.
---@param payload table
---@return boolean accepted
function M._on_hints_collected(payload)
  if type(payload) ~= "table" then
    return false
  end
  if payload.generation ~= state.generation then
    return false
  end

  local req_id = payload.req_id
  if req_id == nil then
    return false
  end

  local entry = state.hint_callbacks[req_id]
  state.hint_callbacks[req_id] = nil
  if not entry or entry.generation ~= state.generation then
    return false
  end

  local dispatch_gen = state.generation
  local browser_id = entry.browser_id
  local opts = entry.opts
  local ok_val = payload.ok == true
  local items_json = payload.items_json
  local err_val = payload.error

  vim.schedule(function()
    if state.generation ~= dispatch_gen then
      return
    end
    if not ok_val then
      vim.notify("vima.browser hints failed: " .. tostring(err_val or "unknown error"), vim.log.levels.WARN)
      return
    end
    local items = {}
    if type(items_json) == "string" and items_json ~= "" then
      local ok_dec, decoded = pcall(vim.json.decode, items_json)
      if ok_dec and type(decoded) == "table" then
        items = decoded
      end
    end
    run_hint_picker(browser_id, items, opts)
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
  state.hint_callbacks = {}
  state.hint_active = false
  state.listeners = {}
  state.last_seq = 0
  state.closed_seen = {}
  state.browsers = {}
  state.buf_to_id = {}
  state.last_id = nil
  state.focused_id = nil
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
