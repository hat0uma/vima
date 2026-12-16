-- Thin entrypoint loaded when runtime-lua is added to runtimepath via --cmd.
-- NFR-4 / T10: Loading this file MUST NOT require('vima'), send any RPC,
-- initialize WebView2, or open any browser.

if vim.g.loaded_vima_gui then
  return
end
vim.g.loaded_vima_gui = 1

vim.api.nvim_create_user_command("VimaDetachWindow", function(opts)
  local arg = vim.trim(opts.args or "")
  local winid = arg ~= "" and tonumber(arg) or vim.api.nvim_get_current_win()
  if not winid then
    vim.notify("VimaDetachWindow: invalid window id '" .. arg .. "'", vim.log.levels.ERROR)
    return
  end
  local ok, err = require("vima").detach_window(winid)
  if not ok and err then
    vim.notify("VimaDetachWindow: " .. tostring(err), vim.log.levels.WARN)
  end
end, {
  nargs = "?",
  desc = "Detach current (or specified) window into an external OS window",
})

vim.api.nvim_create_user_command("VimaReattachWindow", function(opts)
  local arg = vim.trim(opts.args or "")
  local winid = arg ~= "" and tonumber(arg) or vim.api.nvim_get_current_win()
  if not winid then
    vim.notify("VimaReattachWindow: invalid window id '" .. arg .. "'", vim.log.levels.ERROR)
    return
  end
  local ok, err = require("vima").reattach_window(winid)
  if not ok and err then
    vim.notify("VimaReattachWindow: " .. tostring(err), vim.log.levels.WARN)
  end
end, {
  nargs = "?",
  desc = "Reattach an external window back into Neovim",
})

local BROWSER_OPEN_FLAGS = {
  ["--window"] = "window",
  ["--pane"] = "pane",
  ["--current"] = "pane",
  ["--vsplit"] = "vsplit",
  ["--split"] = "split",
  ["--tab"] = "tab",
  ["--float"] = "float",
}

local BROWSER_OPEN_COMPLETIONS = {
  "--vsplit",
  "--split",
  "--pane",
  "--tab",
  "--float",
  "--window",
}

local BROWSER_ATTACH_FLAGS = {
  ["--pane"] = "pane",
  ["--current"] = "pane",
  ["--vsplit"] = "vsplit",
  ["--split"] = "split",
  ["--tab"] = "tab",
  ["--float"] = "float",
}

local BROWSER_ATTACH_COMPLETIONS = {
  "--pane",
  "--vsplit",
  "--split",
  "--tab",
  "--float",
}

local function complete_flags(candidates, arg_lead)
  local out = {}
  for _, flag in ipairs(candidates) do
    if arg_lead == "" or vim.startswith(flag, arg_lead) then
      out[#out + 1] = flag
    end
  end
  return out
end

local function parse_optional_id(args, cmd_name)
  local arg = vim.trim(args or "")
  if arg == "" then
    return nil, true
  end
  local id = tonumber(arg)
  if not id then
    vim.notify(cmd_name .. ": invalid browser id '" .. arg .. "'", vim.log.levels.ERROR)
    return nil, false
  end
  return id, true
end

vim.api.nvim_create_user_command("VimaBrowserOpen", function(opts)
  local layout = nil
  local url = nil
  for _, tok in ipairs(opts.fargs or {}) do
    local flag_layout = BROWSER_OPEN_FLAGS[tok]
    if flag_layout then
      layout = flag_layout
    elseif vim.startswith(tok, "--") then
      vim.notify("VimaBrowserOpen: unknown option '" .. tok .. "'", vim.log.levels.ERROR)
      return
    elseif url == nil then
      url = tok
    else
      vim.notify("VimaBrowserOpen: unexpected argument '" .. tok .. "'", vim.log.levels.ERROR)
      return
    end
  end
  if not url or url == "" then
    vim.notify("VimaBrowserOpen: URL is required", vim.log.levels.ERROR)
    return
  end
  local open_opts = { url = url }
  if layout then
    open_opts.layout = layout
  end
  local id, err = require("vima").browser.open(open_opts)
  if not id then
    vim.notify("VimaBrowserOpen: " .. tostring(err or "failed to open browser"), vim.log.levels.ERROR)
  end
end, {
  nargs = "+",
  complete = function(arg_lead)
    return complete_flags(BROWSER_OPEN_COMPLETIONS, arg_lead)
  end,
  desc = "Open a URL in the Vima browser ([--window|--vsplit|--split|--pane|--tab|--float] <url>)",
})

vim.api.nvim_create_user_command("VimaBrowserClose", function(opts)
  local explicit_id, ok_parse = parse_optional_id(opts.args, "VimaBrowserClose")
  if not ok_parse then
    return
  end
  local browser = require("vima").browser
  local id = browser.resolve_id(explicit_id)
  if id == nil then
    vim.notify("VimaBrowserClose: no open browser", vim.log.levels.WARN)
    return
  end
  local ok, err = browser.close(id)
  if not ok and err then
    vim.notify("VimaBrowserClose: " .. tostring(err), vim.log.levels.WARN)
  end
end, {
  nargs = "?",
  desc = "Close current (or specified) Vima browser",
})

vim.api.nvim_create_user_command("VimaBrowserDetach", function(opts)
  local explicit_id, ok_parse = parse_optional_id(opts.args, "VimaBrowserDetach")
  if not ok_parse then
    return
  end
  local browser = require("vima").browser
  local id = browser.resolve_id(explicit_id)
  if id == nil then
    vim.notify("VimaBrowserDetach: no open browser", vim.log.levels.WARN)
    return
  end
  local ok, err = browser.detach(id)
  if not ok and err then
    vim.notify("VimaBrowserDetach: " .. tostring(err), vim.log.levels.WARN)
  end
end, {
  nargs = "?",
  desc = "Detach an embedded Vima browser into a standalone OS window",
})

vim.api.nvim_create_user_command("VimaBrowserAttach", function(opts)
  local layout = "pane"
  local explicit_id = nil
  for _, tok in ipairs(opts.fargs or {}) do
    local flag_layout = BROWSER_ATTACH_FLAGS[tok]
    if flag_layout then
      layout = flag_layout
    elseif vim.startswith(tok, "--") then
      vim.notify("VimaBrowserAttach: unknown option '" .. tok .. "'", vim.log.levels.ERROR)
      return
    elseif explicit_id == nil then
      local num = tonumber(tok)
      if not num then
        vim.notify("VimaBrowserAttach: invalid browser id '" .. tok .. "'", vim.log.levels.ERROR)
        return
      end
      explicit_id = num
    else
      vim.notify("VimaBrowserAttach: unexpected argument '" .. tok .. "'", vim.log.levels.ERROR)
      return
    end
  end
  local browser = require("vima").browser
  local id = browser.resolve_id(explicit_id)
  if id == nil then
    vim.notify("VimaBrowserAttach: no open browser", vim.log.levels.WARN)
    return
  end
  local ok, err = browser.attach(id, { layout = layout })
  if not ok and err then
    vim.notify("VimaBrowserAttach: " .. tostring(err), vim.log.levels.WARN)
  end
end, {
  nargs = "*",
  complete = function(arg_lead)
    return complete_flags(BROWSER_ATTACH_COMPLETIONS, arg_lead)
  end,
  desc = "Attach a Vima browser into a pane or float ([--pane|--vsplit|--split|--tab|--float] [id])",
})

vim.api.nvim_create_user_command("VimaBrowserFocus", function(opts)
  local explicit_id, ok_parse = parse_optional_id(opts.args, "VimaBrowserFocus")
  if not ok_parse then
    return
  end
  local browser = require("vima").browser
  local id = browser.resolve_id(explicit_id)
  if id == nil then
    vim.notify("VimaBrowserFocus: no open browser", vim.log.levels.WARN)
    return
  end
  local ok, err = browser.focus(id)
  if not ok and err then
    vim.notify("VimaBrowserFocus: " .. tostring(err), vim.log.levels.WARN)
  end
end, {
  nargs = "?",
  desc = "Focus current (or specified) Vima browser",
})

vim.api.nvim_create_user_command("VimaBrowserList", function()
  local list = require("vima").browser.list()
  if #list == 0 then
    vim.notify("VimaBrowserList: no open browsers", vim.log.levels.INFO)
    return
  end
  local lines = {}
  for _, item in ipairs(list) do
    local parts = { string.format("#%s [%s]", tostring(item.id), tostring(item.mode)) }
    if item.winid then
      parts[#parts + 1] = "win=" .. tostring(item.winid)
    end
    if item.bufnr then
      parts[#parts + 1] = "buf=" .. tostring(item.bufnr)
    end
    if item.title and item.title ~= "" then
      parts[#parts + 1] = item.title
    end
    if item.url and item.url ~= "" then
      parts[#parts + 1] = item.url
    end
    lines[#lines + 1] = table.concat(parts, "  ")
  end
  vim.notify(table.concat(lines, "\n"), vim.log.levels.INFO)
end, {
  nargs = 0,
  desc = "List active Vima browser instances",
})
