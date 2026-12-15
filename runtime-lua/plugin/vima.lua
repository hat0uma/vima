-- Thin entrypoint loaded when runtime-lua is added to runtimepath via --cmd.
-- NFR-4 / T10: Loading this file MUST NOT require('vima'), send any RPC,
-- initialize WebView2, or open any browser.

if vim.g.loaded_vima_gui then
  return
end
vim.g.loaded_vima_gui = 1

vim.api.nvim_create_user_command("VimaStrictMono", function(opts)
  local arg = vim.trim(opts.args or "")
  local enabled
  if arg == "" or arg == "toggle" then
    enabled = nil
  elseif arg == "on" or arg == "true" or arg == "1" then
    enabled = true
  elseif arg == "off" or arg == "false" or arg == "0" then
    enabled = false
  else
    vim.notify("VimaStrictMono: expected on, off, or toggle (got '" .. arg .. "')", vim.log.levels.ERROR)
    return
  end

  local ok, err = require("vima").set_strict_mono({
    scope = "grid",
    winid = vim.api.nvim_get_current_win(),
    enabled = enabled,
  })
  if not ok and err then
    vim.notify("VimaStrictMono: " .. tostring(err), vim.log.levels.WARN)
  end
end, {
  nargs = "?",
  desc = "Toggle or set strict monospace rendering for the current grid",
  complete = function(arg_lead)
    local items = { "on", "off", "toggle" }
    if not arg_lead or arg_lead == "" then
      return items
    end
    return vim.tbl_filter(function(item)
      return vim.startswith(item, arg_lead)
    end, items)
  end,
})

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

vim.api.nvim_create_user_command("VimaBrowserOpen", function(opts)
  local url = vim.trim(opts.args or "")
  if url == "" then
    vim.notify("VimaBrowserOpen: URL is required", vim.log.levels.ERROR)
    return
  end
  local id, err = require("vima").browser.open({ url = url })
  if not id then
    vim.notify("VimaBrowserOpen: " .. tostring(err or "failed to open browser"), vim.log.levels.ERROR)
  end
end, {
  nargs = 1,
  desc = "Open a URL in the embedded Vima browser",
})
