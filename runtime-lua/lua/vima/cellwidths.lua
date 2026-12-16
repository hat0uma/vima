-- FR-1: automatic setcellwidths(). The GUI measures which characters its
-- editor font draws wider than 1.5 cells and sends them here; they are merged
-- below the user's own setcellwidths() entries. Only a Neovim that keeps
-- :terminal buffers out of setcellwidths() (has('term_ignore_cellwidths'))
-- asks for them: programs in a terminal lay out by their own widths.

---@class vima.cellwidths
local M = {}

local state = {
  -- The ranges ({first, last}) this module put into the table, so the next
  -- apply can tell them from the user's entries.
  auto = {},
  -- The newest widths waiting for VimEnter: { generation, seq, ranges }.
  pending = nil,
  augroup = nil,
}

local function core()
  return require("vima")
end

--- Code points from U+0080 used by 'listchars' or 'fillchars', globally or in
--- any window. setcellwidths() fails (E834, E835) if one would be two cells.
---@return table<integer, true>
function M.reserved_chars()
  local set = {}
  local function add(value)
    for _, cp in ipairs(vim.fn.str2list(value or "")) do
      if cp >= 0x80 then
        set[cp] = true
      end
    end
  end
  for _, name in ipairs({ "listchars", "fillchars" }) do
    add(vim.api.nvim_get_option_value(name, { scope = "global" }))
    for _, win in ipairs(vim.api.nvim_list_wins()) do
      add(vim.api.nvim_get_option_value(name, { win = win, scope = "local" }))
    end
  end
  return set
end

--- The `auto` ranges ({first, last}, sorted and disjoint) without the code
--- points of the user's entries ({first, last, width}: the user's widths
--- win) and of `reserved`.
---@param user integer[][]
---@param auto integer[][]
---@param reserved table<integer, true>
---@return integer[][]
function M.merge(user, auto, reserved)
  local holes = {}
  for _, e in ipairs(user) do
    holes[#holes + 1] = { e[1], e[2] }
  end
  for cp in pairs(reserved) do
    holes[#holes + 1] = { cp, cp }
  end
  table.sort(holes, function(a, b)
    return a[1] < b[1]
  end)
  local out = {}
  local first_hole = 1
  for _, r in ipairs(auto) do
    local from, last = r[1], r[2]
    -- `auto` is sorted: holes ending before this range end before the rest.
    while first_hole <= #holes and holes[first_hole][2] < from do
      first_hole = first_hole + 1
    end
    local j = first_hole
    while from and j <= #holes and holes[j][1] <= last do
      local hole_first, hole_last = holes[j][1], holes[j][2]
      if hole_last >= from then
        if hole_first > from then
          out[#out + 1] = { from, hole_first - 1 }
        end
        from = hole_last < last and hole_last + 1 or nil
      end
      j = j + 1
    end
    if from then
      out[#out + 1] = { from, last }
    end
  end
  return out
end

--- Make `ranges` the automatic entries of the cell width table, in one
--- setcellwidths() call: on any error Neovim keeps the table it had.
---@param ranges integer[][]
---@return boolean ok, string|nil error, integer count
function M._set(ranges)
  local current = vim.fn.getcellwidths()
  local ours = {}
  for _, r in ipairs(state.auto) do
    ours[r[1] .. ":" .. r[2]] = true
  end
  local user = {}
  for _, e in ipairs(current) do
    if not (e[3] == 2 and ours[e[1] .. ":" .. e[2]]) then
      user[#user + 1] = e
    end
  end
  local auto = M.merge(user, ranges, M.reserved_chars())
  local list = vim.deepcopy(user)
  for _, r in ipairs(auto) do
    list[#list + 1] = { r[1], r[2], 2 }
  end
  table.sort(list, function(a, b)
    return a[1] < b[1]
  end)
  if not vim.deep_equal(list, current) then
    local ok, err = pcall(vim.fn.setcellwidths, list)
    if not ok then
      return false, tostring(err), 0
    end
    -- Send the redraw before the GUI hears the widths are in place.
    vim.cmd("redraw")
  end
  state.auto = auto
  return true, nil, #auto
end

local function finish(generation, seq, ranges)
  local ok, err, count = M._set(ranges)
  core()._notify("vima_cellwidths_applied", {
    generation = generation,
    seq = seq,
    ok = ok,
    error = err,
    count = count,
  })
end

--- Called by the GUI: give `ranges` two cells. Before VimEnter this waits,
--- so user config never meets a width it did not set (setting 'fillchars' to
--- a character that is now wide fails).
---@param generation integer
---@param seq integer
---@param ranges integer[][]
function M.apply(generation, seq, ranges)
  if generation ~= core().generation() then
    return
  end
  if vim.v.vim_did_enter == 1 then
    finish(generation, seq, ranges)
    return
  end
  local waiting = state.pending ~= nil
  state.pending = { generation = generation, seq = seq, ranges = ranges }
  if not waiting then
    vim.api.nvim_create_autocmd("VimEnter", {
      group = state.augroup,
      once = true,
      callback = function()
        local p = state.pending
        state.pending = nil
        if p and p.generation == core().generation() then
          finish(p.generation, p.seq, p.ranges)
        end
      end,
    })
  end
end

--- Report on attach whether this Neovim takes automatic widths.
---@param augroup integer
---@param generation integer
function M._setup(augroup, generation)
  state.augroup = augroup
  state.pending = nil
  core()._notify("vima_cellwidths", {
    generation = generation,
    supported = vim.fn.has("term_ignore_cellwidths") == 1,
  })
end

return M
