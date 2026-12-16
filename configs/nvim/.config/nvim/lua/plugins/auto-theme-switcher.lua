-- Colorscheme plugins (catppuccin, dracula, monokai), vim-visual-multi, and the
-- editor-wide transparency switch. Despite the file name this does NOT switch
-- themes: themes/current owns that (lua/plugins/theme.lua, lua/chadrc.lua and
-- the ColorScheme hook in init.lua).

-- One transparency knob, read in two places: catppuccin's own setup below, and
-- init.lua's ColorScheme hook, which applies a generic Normal/NormalFloat/
-- NormalNC override for every other theme. It used to be exported as
-- `config = config` against an undefined global, so it was always nil and
-- init.lua's branch never ran.
local theme_config = {
  transparent_background = false,
}

return {
  {
    "mg979/vim-visual-multi",
    lazy = false, -- Load immediately to ensure mappings work
    init = function()
      -- Configure vim-visual-multi to use Ctrl+D for word selection (like VSCode)
      vim.g.VM_maps = {
        ["Find Under"] = "<C-d>", -- Select word under cursor and add cursor to next occurrence
        ["Select All"] = "<C-l>", -- Select all occurrences of word in buffer (normal mode)
        ["Visual All"] = "<C-l>", -- Select all occurrences of visual selection (visual mode)
      }
    end,
  },
  {
    "catppuccin/nvim",
    name = "catppuccin",
    lazy = false,
    priority = 1000,
    config = function()
      require("catppuccin").setup({
        transparent_background = theme_config.transparent_background,
      })
    end,
  },
  {
    "Mofiqul/dracula.nvim",
    name = "dracula",
    lazy = false,
    priority = 1000,
  },
  {
    "tanvirtin/monokai.nvim",
    name = "monokai",
    lazy = false,
    priority = 1000,
  },
  {
    "folke/snacks.nvim",
  },
  config = theme_config, -- exported for init.lua's ColorScheme hook
}
