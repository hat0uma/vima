-- win_extmark wakes this module. Only active sessions install a redraw hook.
local api = vim.api
local M = {}
local state

local function restore(s, keep)
  for win, previous in pairs(s.masked) do
    if not keep or not keep[win] then
      if api.nvim_win_is_valid(win) and api.nvim_get_hl_ns({ winid = win }) == s.ns then
        api.nvim_win_set_hl_ns(win, previous)
      end
      s.masked[win] = nil
    end
  end
end

local function deactivate(s)
  restore(s)
  if s.active then
    s.active, s.last = false, nil
    api.nvim_set_decoration_provider(s.provider, {})
  end
end

function M.stop()
  if state then
    deactivate(state)
    state = nil
  end
end

-- Only substitute the default window namespace. Never displace a plugin's
-- namespace or winhighlight, or hide the fallback in another attached UI.
local function mask(s, windows)
  -- Vima draws every shape. Leaving the fallback on in Normal or Replace
  -- exposes a second, stationary cursor whenever the GUI blink turns off.
  local uis = api.nvim_list_uis()
  if #uis ~= 1 or uis[1].chan ~= s.host.channel_id() then
    restore(s)
    return
  end
  restore(s, windows)
  for win in pairs(windows) do
    local ns = api.nvim_get_hl_ns({ winid = win })
    if ns <= 0 and vim.wo[win].winhighlight == "" then
      s.masked[win] = ns
      api.nvim_win_set_hl_ns(win, s.ns)
    end
  end
end

-- During Visual selection Neovim publishes the selection ends separately.
local function display_marks(s, buf)
  local marks = api.nvim_buf_get_extmarks(buf, s.visual, 0, -1, {})
  if #marks == 0 then
    return api.nvim_buf_get_extmarks(buf, s.tracking, 0, -1, {})
  end
  return marks
end

local function window_snapshot(win, buf, marks)
  local top, bot = vim.fn.line("w0", win), vim.fn.line("w$", win)
  local origin = vim.fn.win_screenpos(win)
  local last = api.nvim_buf_line_count(buf)
  local w = {
    win = win,
    total = #marks,
    above = 0,
    below = 0,
    follow = vim.bo[buf].follow,
    points = {},
  }
  for _, m in ipairs(marks) do
    local line = m[2] + 1
    if line < top then
      w.above = w.above + 1
    elseif line > bot then
      w.below = w.below + 1
    elseif line <= last then
      local pos = vim.fn.screenpos(win, line, m[3] + 1)
      if pos.row > 0 and pos.col > 0 then
        table.insert(w.points, { pos.row - origin[1], pos.col - origin[2] })
      end
    end
  end
  return w
end

local function cursor_colors()
  local hl = api.nvim_get_hl(0, { name = "MCursor", link = false })
  -- With a window override, link=false may still return the original link.
  if hl.link then
    hl = api.nvim_get_hl(0, { name = hl.link, link = false })
  end
  local ink, text = hl.bg, hl.fg
  if hl.reverse then
    ink, text = text, ink
  elseif not ink then
    ink, text = text, nil
  end
  return ink, text
end

local function snapshot(s)
  local windows, by_buf, active = {}, {}, {}
  for _, win in ipairs(api.nvim_tabpage_list_wins(0)) do
    local buf = api.nvim_win_get_buf(win)
    -- Splits share tracking marks, but have independent viewport coordinates.
    local marks = by_buf[buf] or display_marks(s, buf)
    by_buf[buf] = marks
    if #marks > 0 then
      active[win] = true
      table.insert(windows, window_snapshot(win, buf, marks))
    end
  end
  if #windows == 0 then
    deactivate(s)
    s.host._notify("vima_multicursor", { generation = s.gen, windows = {} })
    return
  end
  local ink, text = cursor_colors()
  local msg = { generation = s.gen, windows = windows, accent = ink, cursor_text = text }
  if not vim.deep_equal(msg, s.last) then
    s.host._notify("vima_multicursor", msg)
    s.last = msg
  end
  mask(s, active)
end

local function queue(s)
  if s.pending or not s.active then return end
  s.pending = true
  vim.schedule(function()
    s.pending = false
    if state ~= s or not s.active then return end
    local ok, err = pcall(snapshot, s)
    if not ok then
      s.host._notify("vima_multicursor", { generation = s.gen, windows = {} })
      M.stop()
      vim.notify("Vima multicursor: " .. tostring(err), vim.log.levels.WARN)
    end
  end)
end

function M.start(gen)
  local s = state
  if not s or s.gen ~= gen or s.active then return end
  s.active = true
  api.nvim_set_decoration_provider(s.provider, { on_end = function() queue(s) end })
  queue(s)
end

function M.setup(host, group, gen)
  M.stop()
  if vim.g.vima_multicursor == false or vim.fn.has("nvim-0.13") == 0 then return end
  local ids = api.nvim_get_namespaces()
  local tracking, visual = ids["nvim.multicursor"], ids["nvim.multicursor.cursor"]
  if not tracking then return end
  -- Neovim creates the selection-end namespace lazily on first use.
  visual = visual or api.nvim_create_namespace("nvim.multicursor.cursor")
  local s = {
    masked = {},
    host = host,
    gen = gen,
    tracking = tracking,
    visual = visual,
    -- Registering a provider invalidates highlights in its own namespace.
    provider = api.nvim_create_namespace("vima.multicursor.redraw"),
    ns = api.nvim_create_namespace("vima.multicursor"),
  }
  state = s
  api.nvim_set_hl(s.ns, "MCursor", {})
  host._notify("vima_multicursor_init", { generation = gen, tracking = tracking, visual = visual })
  api.nvim_create_autocmd({ "UIEnter", "UILeave", "TabEnter" }, {
    group = group,
    callback = function(ev)
      if state ~= s then return end
      if ev.event == "UILeave" and vim.v.event.chan == host.channel_id() then
        M.stop()
      else
        queue(s)
      end
    end,
  })
end

return M
