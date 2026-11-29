-- A third column layout for the 32:9 panel, named custom-3-cols.
--
-- Why: the panel (DP-4, 5120x1440) has two dead vertical lines at about x=2262
-- and x=2871. Normal tiling puts window edges anywhere, so text runs through
-- them. This layout ends its columns exactly on those lines, so a dead line
-- always falls on an edge instead of through words.
--
-- It is one choice per workspace, not a rule applied everywhere. Pick it with
-- Super + L (see bin/hypr-workspace-layout-cycle), or by hand:
--
--   hyprctl eval 'o.workspace_mode({ workspace = "3", mode = "lua:custom-3-cols" })'
--
-- Every other workspace keeps its layout. Windows still open, close, move,
-- swap, float and go to other workspaces as usual: the layout only decides
-- where a window lands.
--
-- Columns, as a fraction of the work area:
--
--   1  left    0.000 .. 0.442   (x 0 .. 2262)
--   2  narrow  0.442 .. 0.561   (x 2262 .. 2871, the strip between the lines)
--   3  right   0.561 .. 1.000   (x 2871 .. 5120)
--
-- Windows take the columns left to right, then stack top to bottom inside a
-- column. With two windows the narrow middle one stays empty, because the two
-- wide ones are more useful than a wide one and a strip.
--
-- Layout messages, for example hyprctl dispatch 'hl.dsp.layout("promote")':
--
--   promote                 the focused window takes the first slot
--   swapnext / swapprev     swap the focused window with its neighbour
--   full                    a lone window uses the whole width, and back
--   recalc                  lay this workspace out again

local NAME = "custom-3-cols"

-- Where the columns end, as a share of the work area width. Fractions, so the
-- cuts stay put if the monitor changes resolution.
local CUTS = { 2262 / 5120, 2871 / 5120 }

-- What a single window gets: false keeps it in the left column, away from both
-- dead lines. true gives it the whole width, across the dead lines.
local ONE_WINDOW_FULL_WIDTH = false

-- Hyprland option that sizes a workspace's only window to an aspect ratio and
-- centres it. That box sits in the middle of the panel, across both dead lines,
-- and it overrides what this layout asks for: Hyprland then computes the width
-- from the wrong box and reports a negative size. Clear the option while a
-- workspace runs this layout, and put the configured value back afterwards.
-- Set KEEP_SINGLE_WINDOW_ASPECT to true to leave the option alone.
local ASPECT_OPTION = "layout:single_window_aspect_ratio"
local KEEP_SINGLE_WINDOW_ASPECT = false

local aspect_saved = nil
local aspect_off = nil

local function round(value)
  return math.floor(value + 0.5)
end

local function read_aspect()
  local value = hl.get_config(ASPECT_OPTION)
  if type(value) ~= "table" then
    return nil
  end

  local x = value.x or value[1]
  local y = value.y or value[2]
  if not x or not y then
    return nil
  end

  return { x, y }
end

-- off = true gives a lone window the column this layout picked for it.
-- Returns true when the option was changed.
local function aspect(off)
  if KEEP_SINGLE_WINDOW_ASPECT or aspect_off == off then
    return false
  end

  if off then
    local current = read_aspect()
    if not current then
      return false
    end

    -- Only remember a value that is actually set, so a later restore never
    -- writes back the zeros this function put there.
    if not aspect_saved and (current[1] ~= 0 or current[2] ~= 0) then
      aspect_saved = current
    end

    if current[1] ~= 0 or current[2] ~= 0 then
      hl.config({ layout = { single_window_aspect_ratio = { 0, 0 } } })
    end
  elseif aspect_saved then
    -- Only worth writing back when this function is the one that cleared it.
    hl.config({ layout = { single_window_aspect_ratio = aspect_saved } })
    aspect_saved = nil
  else
    return false
  end

  aspect_off = off
  return true
end

-- Does this workspace run this layout right now?
local function runs_here(workspace)
  local current = workspace and hl.get_workspace(workspace.id)
  return (current and current.tiled_layout == ("lua:" .. NAME)) and true or false
end

-- Order of the windows, per workspace: [workspace id] = { stable id, ... }.
-- The order decides which window gets which column, and it survives a relayout.
local order = {}

local function window_id(target)
  local window = target.window
  return window and tostring(window.stable_id) or tostring(target.index)
end

-- Remember the order the windows opened. New windows go to the end.
local function sync_order(workspace_id, ctx)
  local present = {}
  for _, target in ipairs(ctx.targets) do
    present[window_id(target)] = true
  end

  local kept = {}
  for _, id in ipairs(order[workspace_id] or {}) do
    if present[id] then
      kept[#kept + 1] = id
    end
  end

  for _, target in ipairs(ctx.targets) do
    local id = window_id(target)
    local known = false
    for _, existing in ipairs(kept) do
      if existing == id then
        known = true
        break
      end
    end
    if not known then
      kept[#kept + 1] = id
    end
  end

  order[workspace_id] = kept
  return kept
end

-- Which column each of the n windows takes, in order. 0 means the whole width.
local function plan(n)
  local columns = {}
  if n == 1 then
    columns[1] = ONE_WINDOW_FULL_WIDTH and 0 or 1
  elseif n == 2 then
    columns[1] = 1
    columns[2] = 3
  else
    for i = 1, n do
      columns[i] = ((i - 1) % 3) + 1
    end
  end
  return columns
end

-- Left edge and width of column i, from the work area.
local function column_box(area, i)
  local edges = { area.x }
  for _, cut in ipairs(CUTS) do
    edges[#edges + 1] = area.x + round(area.w * cut)
  end
  edges[#edges + 1] = area.x + area.w

  local x = edges[i]
  local right = edges[i + 1] or edges[#edges]
  return { x = x, y = area.y, w = right - x, h = area.h }
end

hl.layout.register(NAME, {
  recalculate = function(ctx)
    local first = ctx.targets[1]
    local workspace = first and first.window and first.window.workspace
    if not workspace then
      return
    end

    local ids = sync_order(workspace.id, ctx)
    local by_id = {}
    for _, target in ipairs(ctx.targets) do
      by_id[window_id(target)] = target
    end

    local columns = plan(#ids)

    -- Group the windows by column, keeping their order inside the column.
    local stacked = {}
    for i, id in ipairs(ids) do
      local target = by_id[id]
      local column = columns[i]
      if target then
        stacked[column] = stacked[column] or {}
        table.insert(stacked[column], target)
      end
    end

    for column, targets in pairs(stacked) do
      local box = column == 0 and ctx.area or column_box(ctx.area, column)
      local height = round(box.h / #targets)
      for j, target in ipairs(targets) do
        local y = box.y + (j - 1) * height
        local h = j == #targets and (box.y + box.h - y) or height
        target:place({ x = box.x, y = y, w = box.w, h = h })
      end
    end
  end,

  layout_msg = function(ctx, msg)
    local command = (msg or ""):match("^(%S+)")

    if command == "full" then
      ONE_WINDOW_FULL_WIDTH = not ONE_WINDOW_FULL_WIDTH
      return true
    end

    if command == "recalc" then
      return true
    end

    if command == "promote" or command == "swapnext" or command == "swapprev" then
      local focused = nil
      for _, target in ipairs(ctx.targets) do
        if target.window and target.window.active then
          focused = window_id(target)
        end
      end

      local workspace = ctx.targets[1] and ctx.targets[1].window and ctx.targets[1].window.workspace
      local ids = workspace and order[workspace.id]
      local at = nil
      if ids then
        for i, id in ipairs(ids) do
          if id == focused then
            at = i
            break
          end
        end
      end

      if not at then
        return true
      end

      if command == "promote" then
        table.remove(ids, at)
        table.insert(ids, 1, focused)
      else
        local step = command == "swapnext" and 1 or -1
        local other = at + step
        if other >= 1 and other <= #ids then
          ids[at], ids[other] = ids[other], ids[at]
        end
      end

      return true
    end

    return nil
  end,
})

-- Keep the aspect option in step with the workspace on screen, and forget the
-- window order of workspaces that are gone.
local function sync()
  local active = hl.get_active_workspace()
  local here = runs_here(active)

  -- A lone window's size depends on the option, so a change needs a relayout.
  -- "recalc" is this layout's own message, so only send it while this layout is
  -- the one in charge: to dwindle it comes back as an unknown layout message and
  -- raises a config error.
  if aspect(here) and here then
    hl.dispatch(hl.dsp.layout("recalc"))
  end

  local live = {}
  for _, workspace in ipairs(hl.get_workspaces()) do
    live[workspace.id] = true
  end
  for id in pairs(order) do
    if not live[id] then
      order[id] = nil
    end
  end
end

-- Hyprland has no event for a workspace changing layout, so the option is kept
-- in step on the events that bracket such a change: picking a layout with
-- Super + L is followed by a focus change or a new window, and the lone window
-- case only exists while windows open and close. Each check is one lookup.
for _, event in ipairs({
  "hyprland.start",
  "config.reloaded",
  "workspace.active",
  "workspace.created",
  "workspace.removed",
  "window.active",
  "window.open",
  "window.close",
}) do
  hl.on(event, sync)
end

sync()
