-- Keep personal keybinding overrides here. Omarchy defaults remain active.
-- See current bindings with: omarchy menu keybindings --print

-- Open tmux on demand in Foot at the current terminal-aware directory.
-- SUPER + SHIFT + RETURN is Omarchy's default Browser shortcut.
hl.unbind("SUPER + SHIFT + RETURN")
o.bind(
  "SUPER + SHIFT + RETURN",
  "Tmux",
  'uwsm-app -- foot --working-directory="$(omarchy-cmd-terminal-cwd)" tmux new-session -A -s main'
)

-- Keep the Tmux terminal shortcut even though preinstalled app bindings are disabled.
o.bind("SUPER + ALT + RETURN", "Tmux", { omarchy = "terminal-tmux" })

-- Preserve the legacy numpad workspace mechanics. Workspaces are per-monitor
-- blocks of ten (see Omarchy's monitor-workspaces.lua): the numbers row and
-- these keys must go through o.workspaces.* so they target the focused
-- monitor's block. A raw workspace id creates a "guest" workspace from some
-- other monitor's block, which the bar shows as a duplicate number.
local numpad_workspace_keys = {
  "KP_End",
  "KP_Down",
  "KP_Next",
  "KP_Left",
  "KP_Begin",
  "KP_Right",
  "KP_Home",
  "KP_Up",
  "KP_Prior",
  "KP_Insert",
}

for workspace, key in ipairs(numpad_workspace_keys) do
  o.bind(
    "SUPER + " .. key,
    "Switch to workspace " .. workspace,
    o.workspaces.focus(workspace)
  )
  o.bind(
    "SUPER + SHIFT + " .. key,
    "Move window to workspace " .. workspace,
    o.workspaces.move_window(workspace)
  )
end

-- SUPER + MINUS / EQUAL resize the focused window's width. Omarchy binds them
-- to `resizeactive`, which the scrolling layout clamps to the space left on
-- screen, so a column can never grow past the viewport edge. On scrolling
-- workspaces use `colresize` instead: it sets the column width directly (up to
-- a full screen) and re-fits the column into view. Dwindle keeps `resizeactive`.
local function resize_width(px, fraction)
  return function()
    local workspace = hl.get_active_workspace()
    if workspace and workspace.tiled_layout == "scrolling" then
      hl.dispatch(hl.dsp.layout("colresize " .. fraction))
    else
      hl.dispatch(hl.dsp.window.resize({ x = px, y = 0, relative = true }))
    end
  end
end

hl.unbind("SUPER + code:20")
hl.unbind("SUPER + code:21")
o.bind("SUPER + code:20", "Shrink window width (column on scrolling)", resize_width(-100, "-0.05"))
o.bind("SUPER + code:21", "Expand window width (column on scrolling)", resize_width(100, "+0.05"))

-- SUPER + ALT + UP / DOWN move the focused window to the next/previous
-- monitor, wrapping. These were Omarchy's group bindings (move into the group
-- above/below); group left/right and SUPER + ALT + TAB still work. The
-- existing SUPER + SHIFT + CTRL + UP/DOWN "move window to up/down monitor"
-- bindings stay a no-op here: both monitors sit side by side.
local function move_window_to_monitor(step)
  return function()
    local monitors = hl.get_monitors()
    if #monitors < 2 then
      return
    end
    local current = hl.get_active_monitor()
    local index = 1
    for i, monitor in ipairs(monitors) do
      if current and monitor.name == current.name then
        index = i
      end
    end
    local target = monitors[((index - 1 + step) % #monitors) + 1]
    hl.dispatch(hl.dsp.window.move({ monitor = target.name }))
  end
end

o.rebind("SUPER + ALT + UP", "Move window to next monitor", move_window_to_monitor(1))
o.rebind("SUPER + ALT + DOWN", "Move window to previous monitor", move_window_to_monitor(-1))

-- CTRL + SUPER + ALT (ctrl+cmd+alt) UP / DOWN: the same monitor move on a
-- different chord.
o.bind("CTRL + SUPER + ALT + UP", "Move window to next monitor", move_window_to_monitor(1))
o.bind("CTRL + SUPER + ALT + DOWN", "Move window to previous monitor", move_window_to_monitor(-1))

-- SUPER + L cycles the workspace layout. Omarchy runs dwindle -> scrolling ->
-- floating; this adds a fourth stop, the 3-column layout that keeps window
-- edges off the dead lines on the 32:9 panel
-- (configs/hypr/.config/hypr/custom-3-cols.lua):
--   dwindle -> scrolling -> floating -> 3 columns -> dwindle
-- Only the extra stop is ours; every other press goes to Omarchy's script.
-- SUPER + ALT + L (back) is untouched and stays Omarchy's.
o.rebind(
  "SUPER + L",
  "Cycle workspace layout (adds the 3 columns)",
  os.getenv("HOME") .. "/dotfiles/bin/hypr-workspace-layout-cycle"
)

-- SUPER + SHIFT + arrows swap the focused window with its neighbour. Omarchy
-- binds them to Hyprland's swap-window, which only knows the built-in layouts:
-- on a layout written in Lua it has nothing to work with, so the keys did
-- nothing. On the 3-column workspace the swap goes to the layout instead, and the
-- layout picks the neighbour from its own column geometry. Dwindle, scrolling and
-- floating keep Hyprland's behaviour untouched.
local function swap_in_direction(dir)
  local workspace = hl.get_active_workspace()
  if workspace and workspace.tiled_layout == "lua:custom-3-cols" then
    hl.dispatch(hl.dsp.layout("swapdir " .. dir))
  else
    hl.dispatch(hl.dsp.window.swap({ direction = dir }))
  end
end

for _, side in ipairs({
  { key = "LEFT", dir = "l", label = "left" },
  { key = "RIGHT", dir = "r", label = "right" },
  { key = "UP", dir = "u", label = "up" },
  { key = "DOWN", dir = "d", label = "down" },
}) do
  o.rebind(
    "SUPER + SHIFT + " .. side.key,
    "Swap window " .. side.label .. " (3-column aware)",
    function()
      swap_in_direction(side.dir)
    end
  )
end

-- Taking one window out of the grid, and putting it back.
--
-- A tiled window on a layout written in Lua cannot be dragged or resized with the
-- mouse. Hyprland hands that work to the layout, and a Lua layout only gets
-- "recalculate" and "layout_msg": no move hook and no resize hook. The way out is
-- pseudo mode, because a pseudo window takes whatever size and position the mouse
-- gives it, so dragging and resizing work again on it. The layout keeps such a
-- window out of the columns, and the keys here keep pseudo mode and the layout's
-- list of free windows in step. They have to: the layout cannot read a window's
-- pseudo flag, so only a message sent to the layout may change either side.
--
-- SUPER + P takes the focused window out of its column, so the mouse can place
-- it. SUPER + SHIFT + P puts it back.
o.rebind("SUPER + P", "Pseudo window (3-column: out of the grid and back)", function()
  local workspace = hl.get_active_workspace()
  if workspace and workspace.tiled_layout == "lua:custom-3-cols" then
    hl.dispatch(hl.dsp.layout("freetoggle"))
  else
    hl.dispatch(hl.dsp.window.pseudo())
  end
end)

-- Vertical resize. Omarchy binds the resize keys to window.resize, and a tiled
-- window ignores that, so on the 3-column workspace the vertical pair goes to the
-- layout instead and changes the window's share of its column. The horizontal pair
-- is left to Omarchy: width is what the dead lines fix.
--
-- code:20 is the comma, code:21 the period, the keys Omarchy uses for resize, and
-- code:19 the semicolon, added here to undo a height.
for _, step in ipairs({
  { keys = "SUPER + SHIFT + code:20",        px = -100, label = "Shrink window up" },
  { keys = "SUPER + SHIFT + code:21",        px = 100,  label = "Expand window down" },
  { keys = "SUPER + SHIFT + ALT + code:20",  px = -25,  label = "Shrink window up a little" },
  { keys = "SUPER + SHIFT + ALT + code:21",  px = 25,   label = "Expand window down a little" },
  { keys = "SUPER + CTRL + SHIFT + code:20", px = -300, label = "Shrink window up a lot" },
  { keys = "SUPER + CTRL + SHIFT + code:21", px = 300,  label = "Expand window down a lot" },
}) do
  o.rebind(step.keys, step.label .. " (3-column: share of its column)", function()
    local workspace = hl.get_active_workspace()

    if workspace and workspace.tiled_layout == "lua:custom-3-cols" then
      hl.dispatch(hl.dsp.layout("vresize " .. step.px))
    else
      hl.dispatch(hl.dsp.window.resize({ x = 0, y = step.px, relative = true }))
    end
  end)
end

o.rebind("SUPER + SHIFT + code:19", "Give this window its column height back", function()
  local workspace = hl.get_active_workspace()

  if workspace and workspace.tiled_layout == "lua:custom-3-cols" then
    hl.dispatch(hl.dsp.layout("vreset"))
  end
end)

o.rebind("SUPER + SHIFT + P", "Put this window back in its column", function()
  local workspace = hl.get_active_workspace()
  if workspace and workspace.tiled_layout == "lua:custom-3-cols" then
    hl.dispatch(hl.dsp.layout("retile"))
  end
end)

-- The window under the pointer. The mouse works on the window you press, and the
-- keyboard focus can sit on another one, so a grab has to ask where the pointer
-- is rather than take the focused window.
local function window_under_pointer()
  local ok, pos = pcall(hl.get_cursor_pos)
  if not ok or not pos or not pos.x or not pos.y then
    return nil
  end

  local workspace = hl.get_active_workspace()

  for _, window in ipairs(hl.get_windows()) do
    local at, size = window.at, window.size

    if at and size and window.visible ~= false
       and (not workspace or not window.workspace or window.workspace.id == workspace.id)
       and pos.x >= at.x and pos.x < at.x + size.x
       and pos.y >= at.y and pos.y < at.y + size.y then
      return window
    end
  end

  return nil
end

-- Drag and resize. On the 3-column workspace the press first frees the window it
-- pressed, so the drag and the resize land on the window instead of being
-- dropped. Everywhere else these two do exactly what Omarchy bound them to.
local function mouse_gesture(what)
  local workspace = hl.get_active_workspace()

  if workspace and workspace.tiled_layout == "lua:custom-3-cols" then
    local window = window_under_pointer() or hl.get_active_window()
    local arg = ""
    if window and window.address then
      arg = " " .. tostring(window.address)
    end
    hl.dispatch(hl.dsp.layout("grab" .. arg))
  end

  if what == "drag" then
    hl.dispatch(hl.dsp.window.drag())
  else
    hl.dispatch(hl.dsp.window.resize())
  end
end

o.rebind(
  "SUPER + mouse:272",
  "Move window (3-column: frees the window)",
  function()
    mouse_gesture("drag")
  end,
  { mouse = true }
)

o.rebind(
  "SUPER + mouse:273",
  "Resize window (3-column: frees the window)",
  function()
    mouse_gesture("resize")
  end,
  { mouse = true }
)

-- SUPER + E toggles OBS between the "Scene" and "Screen sharing" scenes
-- (via obs-websocket + obs-cmd; see ~/.local/bin/obs-toggle-scene).
o.bind("SUPER + E", "OBS: toggle scene", os.getenv("HOME") .. "/.local/bin/obs-toggle-scene")

-- SUPER + F2: push-to-talk → Hermes. Hold to talk, release to send (beep on press).
o.bind_hold(
  "SUPER + F2",
  "Voice ask Hermes (hold to talk)",
  os.getenv("HOME") .. "/dotfiles/bin/voice-ask hold start",
  "Stop voice ask",
  os.getenv("HOME") .. "/dotfiles/bin/voice-ask hold stop"
)
