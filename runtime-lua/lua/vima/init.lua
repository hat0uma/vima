-- Public Vima Neovim GUI Lua SDK entrypoint.
-- Requiring this module has zero side effects and NEVER initializes WebView2.

local browser = require("vima.browser")
local grid = require("vima.grid")
local window = require("vima.window")

local M = {
  browser = browser,
  grid = grid,
  window = window,
}

local state = {
  chan_id = nil,
  generation = 0,
  caps = {},
  augroup = nil,
}

--- Check whether the GUI host is currently attached.
---@return boolean
function M.is_attached()
  return type(state.chan_id) == "number" and state.chan_id > 0
end

--- Return the active GUI RPC channel id, or nil if detached.
---@return integer|nil
function M.channel_id()
  return state.chan_id
end

--- Return the current connection generation number (incremented on :restart / reconnect).
---@return integer
function M.generation()
  return state.generation
end

--- Return a defensive copy of the capabilities advertised by the GUI host.
---@return table
function M.capabilities()
  return vim.deepcopy(state.caps)
end

--- Send an asynchronous RPC notification to the GUI host safely.
---@param method string
---@param payload any
---@return boolean ok
---@return string|nil err
function M._notify(method, payload)
  if not M.is_attached() then
    return false, "vima GUI is not attached"
  end
  local ok, err = pcall(vim.rpcnotify, state.chan_id, method, payload)
  if not ok then
    return false, tostring(err)
  end
  return true, nil
end

--- Send a synchronous RPC request to the GUI host safely.
---@param method string
---@param payload any
---@return any result
---@return string|nil err
function M._request(method, payload)
  if not M.is_attached() then
    return nil, "vima GUI is not attached"
  end
  local ok, res = pcall(vim.rpcrequest, state.chan_id, method, payload)
  if not ok then
    return nil, tostring(res)
  end
  return res, nil
end

--- Called by the GUI host via nvim_exec_lua after nvim_ui_attach
--- (and again after every :restart with a new chan_id and incremented generation).
---@param chan_id integer
---@param generation integer
---@param caps table|nil
function M._attach(chan_id, generation, caps)
  assert(type(chan_id) == "number" and chan_id > 0, "vima._attach: chan_id must be a positive number")
  local gen = tonumber(generation) or (state.generation + 1)
  local normalized_caps = type(caps) == "table" and vim.deepcopy(caps) or {}

  state.chan_id = chan_id
  state.generation = gen
  state.caps = normalized_caps

  -- The Windows host starts Neovim with LC_ALL=C for a faster startup when
  -- the user had no LC_ALL. Neovim's own locale is already set; restore the
  -- user's environment for terminals, :! commands and a later :restart.
  if vim.env.VIMA_LC_ALL_INJECTED == "1" then
    vim.env.LC_ALL = nil
    vim.env.VIMA_LC_ALL_INJECTED = nil
  end
  -- The host also sets g:vima before Neovim sources user config; keep it set
  -- for hosts that only call _attach.
  vim.g.vima = true

  -- Single augroup cleared on every attach so reconnects / :restart never duplicate autocmds.
  local augroup = vim.api.nvim_create_augroup("VimaGui", { clear = true })
  state.augroup = augroup

  -- Revoke stale browser callbacks/permissions from previous generations without starting WebView2.
  browser._on_generation_change(gen, normalized_caps)

  -- Register grid classification & width environment hooks and send initial snapshot + width env.
  grid._setup_hooks(augroup, chan_id, gen)

  -- FR-4: Forward ModeChanged transitions so the GUI can auto-disable IME accurately.
  vim.api.nvim_create_autocmd("ModeChanged", {
    group = augroup,
    callback = function(ev)
      if state.generation ~= gen then
        return
      end
      local v_event = vim.v.event or {}
      local old_mode = v_event.old_mode
      local new_mode = v_event.new_mode
      if (not old_mode or not new_mode) and type(ev.match) == "string" then
        local o, n = ev.match:match("^([^:]+):(.+)$")
        old_mode = old_mode or o
        new_mode = new_mode or n
      end
      if not new_mode or new_mode == "" then
        local ok_mode, mode_info = pcall(vim.api.nvim_get_mode)
        new_mode = ok_mode and mode_info and mode_info.mode or ""
      end
      M._notify("vima_mode_changed", {
        generation = gen,
        old_mode = old_mode or "",
        new_mode = new_mode,
      })
    end,
  })
end

--- Clear attached state cleanly (used on disconnect or in tests).
function M._detach()
  state.chan_id = nil
  state.caps = {}
  if state.augroup then
    pcall(vim.api.nvim_create_augroup, "VimaGui", { clear = true })
    state.augroup = nil
  end
end

--- Set or toggle strict monospace rendering (FR-1).
---@param opts table|nil
---@return boolean, string|nil
function M.set_strict_mono(opts)
  return grid.set_strict_mono(opts)
end

--- Toggle strict monospace rendering for the given scope ("grid" or "filetype").
---@param scope string|table|nil
---@return boolean, string|nil
function M.toggle_strict_mono(scope)
  if type(scope) == "table" then
    local opts = vim.deepcopy(scope)
    opts.enabled = nil
    return grid.set_strict_mono(opts)
  end
  return grid.set_strict_mono({
    scope = scope or "grid",
    enabled = nil,
  })
end

--- Request the GUI host to detach a window into an external OS window (FR-3).
---@param winid integer|nil
---@param opts table|nil
---@return boolean, string|nil
function M.detach_window(winid, opts)
  return window.request_detach(winid, opts)
end

--- Request the GUI host to reattach an external window into Neovim (FR-3).
---@param winid integer|nil
---@return boolean, string|nil
function M.reattach_window(winid)
  return window.request_reattach(winid)
end

return M
