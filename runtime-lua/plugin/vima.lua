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
