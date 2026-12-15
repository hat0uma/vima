-- FR-1: Grid classification, width environment monitoring, and strict monospace toggle.

local M = {}

local last_width_env = nil

local function core()
  return require("vima")
end

local function current_generation()
  return core().generation()
end

--- Collect classification metadata for a Neovim window.
---@param winid integer|nil
---@return table|nil
function M.window_meta(winid)
  local wid = winid or vim.api.nvim_get_current_win()
  if type(wid) ~= "number" or not vim.api.nvim_win_is_valid(wid) then
    return nil
  end

  local ok_buf, bufnr = pcall(vim.api.nvim_win_get_buf, wid)
  if not ok_buf or not bufnr then
    return nil
  end

  local ok_bt, buftype = pcall(vim.api.nvim_get_option_value, "buftype", { buf = bufnr })
  local ok_ft, filetype = pcall(vim.api.nvim_get_option_value, "filetype", { buf = bufnr })
  local ok_cfg, cfg = pcall(vim.api.nvim_win_get_config, wid)
  local ok_tab, tabpage = pcall(vim.api.nvim_win_get_tabpage, wid)

  local is_float = ok_cfg and type(cfg) == "table" and cfg.relative ~= nil and cfg.relative ~= ""
  local is_external = ok_cfg and type(cfg) == "table" and cfg.external == true

  return {
    generation = current_generation(),
    winid = wid,
    bufnr = bufnr,
    buftype = ok_bt and buftype or "",
    filetype = ok_ft and filetype or "",
    is_float = is_float,
    is_external = is_external,
    tabpage = ok_tab and tabpage or nil,
  }
end

--- Send a full snapshot of all currently open windows to the GUI host.
---@return boolean, string|nil
function M.send_snapshot()
  local windows = {}
  local ok_list, win_list = pcall(vim.api.nvim_list_wins)
  if ok_list and type(win_list) == "table" then
    for _, wid in ipairs(win_list) do
      local meta = M.window_meta(wid)
      if meta then
        windows[#windows + 1] = meta
      end
    end
  end

  return core()._notify("vima_grid_snapshot", {
    generation = current_generation(),
    windows = windows,
  })
end

--- Send metadata for a single window to the GUI host.
---@param winid integer|nil
---@return boolean, string|nil
function M.send_win_meta(winid)
  local meta = M.window_meta(winid)
  if not meta then
    return false, "invalid window"
  end
  return core()._notify("vima_win_meta", meta)
end

--- Read ambiwidth and getcellwidths() count without mutating user settings,
--- and notify the GUI host when changed (or when force == true).
---@param force boolean|nil
---@return boolean sent
---@return table payload
function M.check_width_env(force)
  local gen = current_generation()
  local ambiwidth = vim.o.ambiwidth
  local ok_cw, cw = pcall(vim.fn.getcellwidths)
  local cellwidths_count = (ok_cw and type(cw) == "table") and #cw or 0

  local payload = {
    generation = gen,
    ambiwidth = ambiwidth,
    cellwidths_count = cellwidths_count,
  }

  local changed = force == true
    or last_width_env == nil
    or last_width_env.generation ~= gen
    or last_width_env.ambiwidth ~= ambiwidth
    or last_width_env.cellwidths_count ~= cellwidths_count

  if changed then
    last_width_env = {
      generation = gen,
      ambiwidth = ambiwidth,
      cellwidths_count = cellwidths_count,
    }
    local ok = core()._notify("vima_width_env", payload)
    return ok, payload
  end

  return false, payload
end

--- Send metadata for windows displaying ev.buf (or the current window).
---@param ev table|nil
local function send_event_windows(ev)
  local sent_any = false
  if ev and type(ev.buf) == "number" and ev.buf > 0 then
    local ok_find, wins = pcall(vim.fn.win_findbuf, ev.buf)
    if ok_find and type(wins) == "table" and #wins > 0 then
      for _, wid in ipairs(wins) do
        M.send_win_meta(wid)
        sent_any = true
      end
    end
  end
  if not sent_any then
    M.send_win_meta(vim.api.nvim_get_current_win())
  end
end

--- Register FR-1 autocmds inside the shared VimaGui augroup and send initial state.
---@param augroup integer
---@param _chan_id integer
---@param generation integer
function M._setup_hooks(augroup, _chan_id, generation)
  last_width_env = nil

  vim.api.nvim_create_autocmd({ "TermOpen", "BufWinEnter", "WinEnter", "FileType", "BufEnter", "WinNew" }, {
    group = augroup,
    callback = function(ev)
      if current_generation() ~= generation then
        return
      end
      if ev.event == "FileType" then
        send_event_windows(ev)
      else
        M.send_win_meta(vim.api.nvim_get_current_win())
      end
      M.check_width_env(false)
    end,
  })

  vim.api.nvim_create_autocmd("WinClosed", {
    group = augroup,
    callback = function(ev)
      if current_generation() ~= generation then
        return
      end
      local wid = tonumber(ev.match)
      if wid then
        core()._notify("vima_win_closed", {
          generation = generation,
          winid = wid,
        })
      end
    end,
  })

  vim.api.nvim_create_autocmd("OptionSet", {
    group = augroup,
    pattern = "ambiwidth",
    callback = function()
      if current_generation() ~= generation then
        return
      end
      M.check_width_env(false)
    end,
  })

  vim.api.nvim_create_autocmd("ColorScheme", {
    group = augroup,
    callback = function()
      if current_generation() ~= generation then
        return
      end
      M.check_width_env(false)
    end,
  })

  -- Initial full snapshot + width environment check on attach.
  M.send_snapshot()
  M.check_width_env(true)
end

--- Notify the GUI host to set or toggle strict monospace mode (FR-1).
---@param opts table|nil
---@return boolean, string|nil
function M.set_strict_mono(opts)
  opts = opts or {}
  local scope = opts.scope or "grid"
  local winid = opts.winid or vim.api.nvim_get_current_win()
  local filetype = opts.filetype
  if scope == "filetype" and not filetype then
    filetype = vim.bo.filetype
  end

  return core()._notify("vima_strict_mono", {
    generation = current_generation(),
    scope = scope,
    winid = winid,
    filetype = filetype,
    enabled = opts.enabled,
  })
end

return M
