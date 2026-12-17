-- Starts git-ai without waiting for it. Its output is discarded, and it keeps
-- running if Neovim exits first, so a report made by :wq is not lost.
local M = {}

function M.spawn(argv)
  local uv = vim.uv or vim.loop
  local handle
  handle = uv.spawn(argv[1], { args = vim.list_slice(argv, 2), detached = true }, function()
    handle:close()
  end)
  if handle then
    handle:unref()
  end
end

return M
