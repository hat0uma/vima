-- Startup load for tools/bench_compare.ps1, run with `nvim -u`: config work
-- that lets the event loop poll now and then, as sourcing plugin files does,
-- then more work right after the first frame, where lazy.nvim runs its
-- VeryLazy plugins.
local function busy(ms)
  local start = vim.uv.hrtime()
  while vim.uv.hrtime() - start < ms * 1e6 do
  end
end

for _ = 1, 10 do
  busy(3)
  vim.wait(0)
end
vim.api.nvim_create_autocmd("UIEnter", {
  once = true,
  callback = function()
    vim.schedule(function()
      busy(40)
    end)
  end,
})
