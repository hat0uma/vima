-- Startup load for tools/bench_compare.ps1, run with `nvim -u`: work while
-- the config loads, then more right after the first frame, where lazy.nvim
-- runs its VeryLazy plugins.
local function busy(ms)
  local start = vim.uv.hrtime()
  while vim.uv.hrtime() - start < ms * 1e6 do
  end
end

busy(30)
vim.api.nvim_create_autocmd("UIEnter", {
  once = true,
  callback = function()
    vim.schedule(function()
      busy(40)
    end)
  end,
})
