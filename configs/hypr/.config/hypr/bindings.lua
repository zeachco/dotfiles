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

-- Preserve the legacy numpad workspace mechanics.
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
    hl.dsp.focus({ workspace = tostring(workspace) })
  )
  o.bind(
    "SUPER + SHIFT + " .. key,
    "Move window to workspace " .. workspace,
    hl.dsp.window.move({ workspace = tostring(workspace) })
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
