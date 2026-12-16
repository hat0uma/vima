-- FR-3: Window externalization (detach) and re-attachment helpers.

---@class vima.window.DetachOpts
---@field width? integer External window width in columns.
---@field height? integer External window height in rows.

---@class vima.window.State
---@field winid integer
---@field bufnr integer
---@field view table
---@field config table
---@field tabpage integer
---@field is_float boolean
---@field is_external boolean
---@field width integer
---@field height integer
---@field neighbor_winid? integer
---@field split_dir? "left" | "right" | "above" | "below"

---@class vima.window.ExternalizeResult
---@field ok boolean
---@field winid? integer
---@field saved? vima.window.State
---@field used_fallback? boolean
---@field error? string

---@class vima.window
local M = {}

local saved_states = {}

local function core()
  return require("vima")
end

--- Check whether a window is a valid non-floating, non-external ("normal") window.
---@param winid integer
---@return boolean
local function is_normal_window(winid)
  if type(winid) ~= "number" or not vim.api.nvim_win_is_valid(winid) then
    return false
  end
  local ok_cfg, cfg = pcall(vim.api.nvim_win_get_config, winid)
  if not ok_cfg or type(cfg) ~= "table" then
    return false
  end
  local is_float = cfg.relative ~= nil and cfg.relative ~= ""
  local is_external = cfg.external == true
  return (not is_float) and (not is_external)
end

--- List all normal (non-float, non-external) windows in a tabpage.
---@param tabpage integer|nil
---@return integer[]
local function list_normal_windows(tabpage)
  local ok_list, wins
  if tabpage and vim.api.nvim_tabpage_is_valid(tabpage) then
    ok_list, wins = pcall(vim.api.nvim_tabpage_list_wins, tabpage)
  else
    ok_list, wins = pcall(vim.api.nvim_list_wins)
  end
  local result = {}
  if ok_list and type(wins) == "table" then
    for _, w in ipairs(wins) do
      if is_normal_window(w) then
        result[#result + 1] = w
      end
    end
  end
  return result
end

--- Return the first or last leaf window id inside a winlayout() node.
---@param node table
---@param take_last boolean
---@return integer|nil
local function pick_leaf(node, take_last)
  if type(node) ~= "table" then
    return nil
  end
  if node[1] == "leaf" then
    return node[2]
  end
  local children = node[2]
  if type(children) ~= "table" or #children == 0 then
    return nil
  end
  local idx = take_last and #children or 1
  return pick_leaf(children[idx], take_last)
end

--- Recursively search a winlayout() tree for winid and return (neighbor_winid, split_dir).
---@param node table
---@param target_winid integer
---@return boolean found
---@return integer|nil neighbor_winid
---@return string|nil split_dir
local function find_in_layout(node, target_winid)
  if type(node) ~= "table" then
    return false, nil, nil
  end
  local kind = node[1]
  if kind == "leaf" then
    return node[2] == target_winid, nil, nil
  end

  local children = node[2]
  if type(children) ~= "table" then
    return false, nil, nil
  end

  for i, child in ipairs(children) do
    local found, neighbor, dir = find_in_layout(child, target_winid)
    if found then
      if neighbor ~= nil then
        return true, neighbor, dir
      end
      if kind == "row" then
        if i > 1 then
          return true, pick_leaf(children[i - 1], true), "right"
        elseif i < #children then
          return true, pick_leaf(children[i + 1], false), "left"
        end
      elseif kind == "col" then
        if i > 1 then
          return true, pick_leaf(children[i - 1], true), "below"
        elseif i < #children then
          return true, pick_leaf(children[i + 1], false), "above"
        end
      end
      return true, nil, nil
    end
  end

  return false, nil, nil
end

--- Infer neighbor window and split direction ('left'|'right'|'above'|'below') for a window.
---@param winid integer
---@param tabpage integer
---@return integer|nil neighbor_winid
---@return string|nil split_dir
local function infer_split_relation(winid, tabpage)
  local ok_tnr, tabnr = pcall(vim.api.nvim_tabpage_get_number, tabpage)
  if ok_tnr and tabnr then
    local ok_layout, layout = pcall(vim.fn.winlayout, tabnr)
    if ok_layout and type(layout) == "table" then
      local found, neighbor, dir = find_in_layout(layout, winid)
      if found and neighbor and neighbor ~= winid then
        return neighbor, dir
      end
    end
  end

  -- Fallback: compare positions against another normal window in the same tabpage.
  local normal_wins = list_normal_windows(tabpage)
  local ok_pos, pos = pcall(vim.api.nvim_win_get_position, winid)
  for _, other in ipairs(normal_wins) do
    if other ~= winid then
      local dir = "right"
      local ok_opos, opos = pcall(vim.api.nvim_win_get_position, other)
      if ok_pos and ok_opos and pos and opos then
        local drow = pos[1] - opos[1]
        local dcol = pos[2] - opos[2]
        if math.abs(dcol) >= math.abs(drow) then
          dir = dcol >= 0 and "right" or "left"
        else
          dir = drow >= 0 and "below" or "above"
        end
      end
      return other, dir
    end
  end

  return nil, nil
end

--- Capture buffer, view, config, dimensions, and split layout context for a window.
---@param winid? integer
---@return vima.window.State|nil state
---@return string|nil err
function M.capture_state(winid)
  local wid = winid or vim.api.nvim_get_current_win()
  if type(wid) ~= "number" or not vim.api.nvim_win_is_valid(wid) then
    return nil, "window is invalid"
  end

  local bufnr = vim.api.nvim_win_get_buf(wid)
  local view = vim.api.nvim_win_call(wid, function()
    return vim.fn.winsaveview()
  end)
  local cfg = vim.api.nvim_win_get_config(wid)
  local tabpage = vim.api.nvim_win_get_tabpage(wid)
  local is_float = cfg.relative ~= nil and cfg.relative ~= ""
  local is_external = cfg.external == true
  local width = vim.api.nvim_win_get_width(wid)
  local height = vim.api.nvim_win_get_height(wid)

  local neighbor_winid, split_dir = nil, nil
  if not is_float and not is_external then
    neighbor_winid, split_dir = infer_split_relation(wid, tabpage)
  end

  return {
    winid = wid,
    bufnr = bufnr,
    view = view,
    config = vim.deepcopy(cfg),
    tabpage = tabpage,
    is_float = is_float,
    is_external = is_external,
    width = width,
    height = height,
    neighbor_winid = neighbor_winid,
    split_dir = split_dir,
  }, nil
end

--- Validate whether a window can be safely detached into an external OS window.
---@param winid integer|nil
---@return boolean ok
---@return string|nil reason
function M.can_detach(winid)
  local wid = winid or vim.api.nvim_get_current_win()
  if type(wid) ~= "number" or not vim.api.nvim_win_is_valid(wid) then
    return false, "window is invalid"
  end

  local ok_cfg, cfg = pcall(vim.api.nvim_win_get_config, wid)
  if not ok_cfg or type(cfg) ~= "table" then
    return false, "failed to read window config"
  end

  if cfg.external == true then
    return false, "window is already external"
  end

  local is_float = cfg.relative ~= nil and cfg.relative ~= ""
  if not is_float then
    local tabpage = vim.api.nvim_win_get_tabpage(wid)
    local normal_wins = list_normal_windows(tabpage)
    if #normal_wins <= 1 then
      return false, "cannot detach the last normal window on the tabpage"
    end
  end

  return true, nil
end

--- Return the saved pre-detach state for a window (if any).
---@param winid integer
---@return vima.window.State|nil
function M.get_saved_state(winid)
  return saved_states[winid]
end

--- Store a saved state for a window (internal/testing helper).
---@param winid integer
---@param state table|nil
function M._set_saved_state(winid, state)
  saved_states[winid] = state
end

--- Externalize a window into an ext_multigrid external window.
--- Tries nvim_win_set_config first (preserving winid, grid, unsaved buffer, and terminal jobs
--- on Neovim 0.13+), with a safe nvim_open_win + rollback fallback for older Neovim versions.
---@param winid? integer
---@param opts? vima.window.DetachOpts
---@return vima.window.ExternalizeResult result
---@return string|nil err
function M.externalize(winid, opts)
  local wid = winid or vim.api.nvim_get_current_win()
  opts = opts or {}

  local can_ok, reason = M.can_detach(wid)
  if not can_ok then
    return { ok = false, error = reason }, reason
  end

  local saved, cap_err = M.capture_state(wid)
  if not saved then
    return { ok = false, error = cap_err }, cap_err
  end

  local width = opts.width or saved.width
  local height = opts.height or saved.height

  -- Primary path (Neovim 0.13+): convert existing window in-place.
  local ok_set, err_set = pcall(vim.api.nvim_win_set_config, wid, {
    external = true,
    width = width,
    height = height,
  })
  if ok_set then
    saved_states[wid] = saved
    return {
      ok = true,
      winid = wid,
      saved = saved,
      used_fallback = false,
    }, nil
  end

  -- Fallback path (older Neovim): open a new external window on the same buffer, then close original.
  local ok_open, new_winid_or_err = pcall(vim.api.nvim_open_win, saved.bufnr, true, {
    external = true,
    width = width,
    height = height,
  })
  if not ok_open then
    local err_msg = "externalize failed: " .. tostring(err_set) .. " (fallback: " .. tostring(new_winid_or_err) .. ")"
    return { ok = false, error = err_msg }, err_msg
  end

  local new_winid = new_winid_or_err
  if saved.view then
    pcall(vim.api.nvim_win_call, new_winid, function()
      vim.fn.winrestview(saved.view)
    end)
  end

  -- Close original window WITHOUT force so unsaved buffers / running jobs are never lost.
  local ok_close, close_err = pcall(vim.api.nvim_win_close, wid, false)
  if not ok_close then
    -- Rollback the newly opened external window and keep original untouched.
    pcall(vim.api.nvim_win_close, new_winid, true)
    local err_msg = "failed to close original window during fallback: " .. tostring(close_err)
    return { ok = false, error = err_msg }, err_msg
  end

  saved_states[new_winid] = saved
  return {
    ok = true,
    winid = new_winid,
    saved = saved,
    used_fallback = true,
  }, nil
end

--- Build a sanitized float config table suitable for nvim_win_set_config.
---@param orig_cfg table
---@return table
local function build_restored_float_config(orig_cfg)
  local cfg = vim.deepcopy(orig_cfg)
  cfg.external = nil
  cfg.split = nil
  if cfg.style == "" then
    cfg.style = nil
  end

  if cfg.relative == "win" then
    if type(cfg.win) ~= "number" or not vim.api.nvim_win_is_valid(cfg.win) then
      cfg.relative = "editor"
      cfg.win = nil
      cfg.bufpos = nil
      cfg.row = cfg.row or 1
      cfg.col = cfg.col or 1
    end
  end

  return cfg
end

--- Reattach an externalized window back into Neovim.
--- On failure, leaves the window untouched (never destroys unsaved buffers or terminal jobs).
---@param winid integer|nil
---@return boolean ok
---@return string|nil err
function M.reattach(winid)
  local wid = winid or vim.api.nvim_get_current_win()
  if type(wid) ~= "number" or not vim.api.nvim_win_is_valid(wid) then
    saved_states[wid] = nil
    return false, "window is invalid"
  end

  local saved = saved_states[wid]
  local ok_cv, current_view = pcall(vim.api.nvim_win_call, wid, function()
    return vim.fn.winsaveview()
  end)

  if saved and saved.is_float and type(saved.config) == "table" then
    local restored_cfg = build_restored_float_config(saved.config)
    local ok_set, err_set = pcall(vim.api.nvim_win_set_config, wid, restored_cfg)
    if not ok_set then
      return false, tostring(err_set)
    end
  else
    local cur_tab = vim.api.nvim_get_current_tabpage()
    local target_win = nil

    if
      saved
      and saved.neighbor_winid
      and saved.neighbor_winid ~= wid
      and is_normal_window(saved.neighbor_winid)
      and vim.api.nvim_win_get_tabpage(saved.neighbor_winid) == cur_tab
    then
      target_win = saved.neighbor_winid
    else
      for _, w in ipairs(list_normal_windows(cur_tab)) do
        if w ~= wid then
          target_win = w
          break
        end
      end
    end

    if not target_win then
      return false, "no valid target window available in current tabpage"
    end

    local split_dir = (saved and saved.split_dir) or "right"
    local ok_set, err_set = pcall(vim.api.nvim_win_set_config, wid, {
      split = split_dir,
      win = target_win,
    })
    if not ok_set then
      return false, tostring(err_set)
    end
  end

  local view_to_restore = (ok_cv and type(current_view) == "table" and current_view) or (saved and saved.view)
  if view_to_restore then
    pcall(vim.api.nvim_win_call, wid, function()
      vim.fn.winrestview(view_to_restore)
    end)
  end

  saved_states[wid] = nil
  return true, nil
end

--- Notify the GUI host to detach a window into an external OS window.
---@param winid? integer
---@param opts? vima.window.DetachOpts
---@return boolean ok
---@return string|nil err
function M.request_detach(winid, opts)
  local wid = winid or vim.api.nvim_get_current_win()
  opts = opts or {}
  local c = core()
  return c._notify("vima_window_detach", {
    generation = c.generation(),
    winid = wid,
    width = opts.width,
    height = opts.height,
  })
end

--- Notify the GUI host to reattach an external OS window.
---@param winid integer|nil
---@return boolean, string|nil
function M.request_reattach(winid)
  local wid = winid or vim.api.nvim_get_current_win()
  local c = core()
  return c._notify("vima_window_reattach", {
    generation = c.generation(),
    winid = wid,
  })
end

return M
