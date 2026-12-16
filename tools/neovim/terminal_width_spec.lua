local t = require('test.testutil')
local n = require('test.functional.testnvim')()
local Screen = require('test.functional.ui.screen')
local eq, retry, it = t.eq, t.retry, t.it
local api, fn, command, feed = n.api, n.fn, n.command, n.feed

t.describe('Vima terminal widths', function()
  t.before_each(function()
    n.clear()
  end)

  for _, setting in ipairs({ 'setcellwidths()', 'ambiwidth=double' }) do
    it('ignores ' .. setting .. ' when placing and displaying terminal text', function()
      local screen = Screen.new(20, 8)
      if setting == 'setcellwidths()' then
        fn.setcellwidths({ { 0x2460, 0x2473, 2 }, { 0x203b, 0x203b, 2 } })
      else
        command('set ambiwidth=double')
      end
      eq(1, fn.has('term_ignore_cellwidths'))
      api.nvim_set_current_line('A①B')
      command('belowright new')
      local win = api.nvim_get_current_win()
      local buf = api.nvim_get_current_buf()
      local chan = api.nvim_open_term(buf, {})
      command('wincmd p')
      api.nvim_chan_send(chan, 'A①B\027[1;3HX\r\n①|\027[2;2HY\r\n' .. ('※'):rep(20))
      retry(nil, nil, function()
        eq({ 'A①X', '①Y', ('※'):rep(20) }, api.nvim_buf_get_lines(buf, 0, 3, false))
      end)
      -- Redraw both windows while the editor buffer is current.
      command('redraw!')
      eq(4, fn.strdisplaywidth('A①B'))
      eq('B', fn.screenstring(1, 4))
      local row = api.nvim_win_get_position(win)[1] + 1
      eq('X', fn.screenstring(row, 3))
      eq('Y', fn.screenstring(row + 1, 2))
      eq('※', fn.screenstring(row + 2, 20))
      eq(5, fn.virtcol2col(win, 1, 3))
      api.nvim_set_current_win(win)
      feed('gg3|')
      eq({ 1, 4 }, api.nvim_win_get_cursor(win))
      eq(3, fn.virtcol('.'))
      screen:expect({ any = 'A①%^X' })
    end)
  end
end)
