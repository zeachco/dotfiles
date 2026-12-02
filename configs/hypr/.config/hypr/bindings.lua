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
