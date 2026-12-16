-- Window metadata the GUI uses to pick each grid's font: terminal buffers
-- get [font.terminal], special buffers (help, quickfix, plugin panels)
-- [font.ui] and everything else [font.editor].

---@class vima.grid.WindowMeta
---@field generation integer
---@field winid integer
---@field buftype string
---@field winbar boolean

---@class vima.grid
local M = {}

local function core()
  return require("vima")
end

--- Metadata of a Neovim window for the GUI.
---@param winid? integer
---@return vima.grid.WindowMeta|nil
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
  local ok_info, info = pcall(vim.fn.getwininfo, wid)
  local winbar = ok_info and type(info) == "table" and info[1] ~= nil and info[1].winbar == 1

  return {
    generation = core().generation(),
    winid = wid,
    buftype = ok_bt and buftype or "",
    winbar = winbar,
  }
end

--- Send the metadata of every open window to the GUI host.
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
    generation = core().generation(),
    windows = windows,
  })
end

--- Send the metadata of one window to the GUI host.
---@param winid integer|nil
---@return boolean, string|nil
function M.send_win_meta(winid)
  local meta = M.window_meta(winid)
  if not meta then
    return false, "invalid window"
  end
  return core()._notify("vima_win_meta", meta)
end

--- Send the metadata of the windows showing `bufnr` (or the current window).
---@param bufnr integer
local function send_buffer_windows(bufnr)
  local ok_find, wins = pcall(vim.fn.win_findbuf, bufnr)
  if ok_find and type(wins) == "table" and #wins > 0 then
    for _, wid in ipairs(wins) do
      M.send_win_meta(wid)
    end
  else
    M.send_win_meta(vim.api.nvim_get_current_win())
  end
end

--- Register the autocmds inside the shared VimaGui augroup and send the
--- initial snapshot.
---@param augroup integer
---@param generation integer
function M._setup_hooks(augroup, generation)
  vim.api.nvim_create_autocmd({ "TermOpen", "BufWinEnter", "WinEnter", "BufEnter", "WinNew" }, {
    group = augroup,
    callback = function()
      if core().generation() ~= generation then
        return
      end
      M.send_win_meta(vim.api.nvim_get_current_win())
    end,
  })

  -- A plugin may set 'buftype' or 'winbar' after its window is shown.
  vim.api.nvim_create_autocmd("OptionSet", {
    group = augroup,
    pattern = { "buftype", "winbar" },
    callback = function(ev)
      if core().generation() ~= generation then
        return
      end
      if ev.match == "winbar" then
        if vim.v.option_type == "global" then
          M.send_snapshot()
        else
          M.send_win_meta(vim.api.nvim_get_current_win())
        end
        return
      end
      send_buffer_windows(vim.api.nvim_get_current_buf())
    end,
  })

  vim.api.nvim_create_autocmd("WinClosed", {
    group = augroup,
    callback = function(ev)
      if core().generation() ~= generation then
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

  M.send_snapshot()
end

return M
