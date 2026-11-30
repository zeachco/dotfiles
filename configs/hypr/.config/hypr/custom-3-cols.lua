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
--   swapdir l|r|u|d         swap with the window lying in that direction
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
local function sync_order(workspace_id, targets)
  local present = {}
  for _, target in ipairs(targets) do
    present[window_id(target)] = true
  end

  local kept = {}
  for _, id in ipairs(order[workspace_id] or {}) do
    if present[id] then
      kept[#kept + 1] = id
    end
  end

  for _, target in ipairs(targets) do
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

-- Where every window of the workspace belongs: one box per window id.
-- Both the relayout and the swap messages ask here, so the two can never
-- disagree about where a window sits.
-- How tall a window wants to be, in pixels, per window id. "vresize" writes these
-- and "vreset" clears one. A window with no entry shares its column equally with
-- the other windows that have no entry. Nothing here is remembered across a
-- reload, because a reload puts every window back the way the columns want it.
local wanted = {}

-- The narrowest a window may be. Without a floor a few presses make a window
-- impossible to see, and impossible to click to resize back.
local MIN_H = 120

local function wanted_of(workspace)
  if not wanted[workspace.id] then
    wanted[workspace.id] = {}
  end
  return wanted[workspace.id]
end

-- Divide a column's height between its windows, top first. `wish` holds the height
-- each window asked for in pixels, or nil for "no wish". Windows with no wish share
-- what the ones with a wish leave, equally. One window with a wish and no neighbour
-- keeps that height and leaves the space under it empty: the height is what the
-- user asked for, and the width stays the column's.
local function split_heights(total, wish)
  local out = {}
  local n = #wish

  local asked = 0
  local free = 0
  for i = 1, n do
    if wish[i] then
      asked = asked + math.max(MIN_H, math.min(wish[i], total))
    else
      free = free + 1
    end
  end

  local share = free > 0 and math.floor((total - asked) / free) or 0
  if share < MIN_H then
    share = MIN_H
  end

  local used = 0
  local last_free
  for i = 1, n do
    if wish[i] then
      out[i] = math.max(MIN_H, math.min(wish[i], total))
    else
      out[i] = share
      last_free = i
    end
    used = used + out[i]
  end

  -- The last window with no wish of its own takes what rounding left over, so a
  -- column with no wishes in it still fills the screen exactly.
  if last_free and used < total then
    out[last_free] = out[last_free] + (total - used)
  end

  -- Every window must come back with a height. A missing one would place a window
  -- with no size, which Hyprland refuses.
  for i = 1, n do
    if not out[i] then
      out[i] = math.floor(total / n)
    end
  end

  return out
end

local function slots(workspace, targets, area)
  local ids = sync_order(workspace.id, targets)
  local columns = plan(#ids)

  -- Group the windows by column, keeping their order inside the column.
  local stacked = {}
  for i, id in ipairs(ids) do
    local column = columns[i]
    if column then
      stacked[column] = stacked[column] or {}
      table.insert(stacked[column], id)
    end
  end

  local wish_list = wanted_of(workspace)
  local boxes = {}

  for column, ids_in_column in pairs(stacked) do
    local box = column == 0 and area or column_box(area, column)

    -- `false` stands for "no wish", so the list stays a dense array. A hole from a
    -- nil would make its length meaningless.
    local wish = {}
    for j, id in ipairs(ids_in_column) do
      wish[j] = wish_list[id] or false
    end

    local heights = split_heights(box.h, wish)

    for j, id in ipairs(ids_in_column) do
      local y = box.y
      for k = 1, j - 1 do
        y = y + heights[k]
      end
      boxes[id] = { x = box.x, y = y, w = box.w, h = heights[j] }
    end
  end
  return boxes
end

-- For each direction: which edge of a candidate decides the gap, and which axis
-- the two windows have to overlap on to count as lying that way.
local SIDES = {
  l = { off = "x", size = "w", across = "y", asize = "h", behind = true },
  r = { off = "x", size = "w", across = "y", asize = "h", behind = false },
  u = { off = "y", size = "h", across = "x", asize = "w", behind = true },
  d = { off = "y", size = "h", across = "x", asize = "w", behind = false },
}

-- The window to swap with in `dir`: the closest one lying that way which
-- overlaps on the other axis. Windows side by side are not above or below each
-- other, so Up and Down do nothing until a column is split.
local function neighbour(boxes, id, dir)
  local side = SIDES[dir]
  local me = boxes[id]
  if not side or not me then
    return nil
  end

  local best, best_gap, best_overlap = nil, nil, nil

  for other_id, box in pairs(boxes) do
    if other_id ~= id then
      local gap
      if side.behind then
        gap = me[side.off] - (box[side.off] + box[side.size])
      else
        gap = box[side.off] - (me[side.off] + me[side.size])
      end

      local from = math.max(me[side.across], box[side.across])
      local to = math.min(me[side.across] + me[side.asize],
                          box[side.across] + box[side.asize])
      local overlap = to - from

      if gap >= 0 and overlap > 0 then
        if not best or gap < best_gap or (gap == best_gap and overlap > best_overlap) then
          best, best_gap, best_overlap = other_id, gap, overlap
        end
      end
    end
  end

  return best
end

-- The id of the focused window on this workspace, or nil.
local function focused_target(ctx)
  for _, target in ipairs(ctx.targets) do
    if target.window and target.window.active then
      return target
    end
  end
  return nil
end

local function focused_id(ctx)
  local target = focused_target(ctx)
  return target and window_id(target) or nil
end

-- The target whose window has this address, or nil. Addresses come from the
-- bindings, which read them off hl.get_windows().
local function target_at(ctx, address)
  for _, target in ipairs(ctx.targets) do
    local window = target.window
    local here = window and tostring(window.address)
    if here and (here == address or here == "0x" .. address) then
      return target
    end
  end
  return nil
end

-- Swap the focused window's place with its neighbour in `dir`: exchange the two
-- ids in the order, and the columns hand out the new positions.
local function swap_direction(ctx, dir)
  local first = ctx.targets[1]
  local workspace = first and first.window and first.window.workspace
  if not workspace then
    return
  end

  local me = focused_id(ctx)
  if not me then
    return
  end

  -- slots() rebuilds the order table on its way to the boxes, so read the order
  -- after it and never before: a table taken beforehand is the one it replaces.
  local boxes = slots(workspace, ctx.targets, workspace.work_area or ctx.area)
  local theirs = neighbour(boxes, me, dir)
  if not theirs then
    return
  end

  local ids = order[workspace.id] or {}
  local mine_at, theirs_at = nil, nil

  for i, id in ipairs(ids) do
    if id == me then
      mine_at = i
    elseif id == theirs then
      theirs_at = i
    end
  end

  if mine_at and theirs_at then
    ids[mine_at], ids[theirs_at] = ids[theirs_at], ids[mine_at]
  end
end

-- Windows the layout must not place any more, per workspace. Only "grab" puts a
-- window here and only "retile" takes it back. Nothing here is guessed from a
-- window's position: Hyprland also moves a window when its neighbours close, and
-- a box it got wrong would then be kept forever instead of corrected.
local free = {}

-- The free-list of a workspace, created when it is first needed.
local function loose_of(workspace)
  if not free[workspace.id] then
    free[workspace.id] = {}
  end
  return free[workspace.id]
end

-- Forget windows that are gone, so the record cannot grow forever.
local function prune(seen, present)
  for id in pairs(seen) do
    if not present[id] then
      seen[id] = nil
    end
  end
end

hl.layout.register(NAME, {
  recalculate = function(ctx)
    local first = ctx.targets[1]
    local workspace = first and first.window and first.window.workspace
    if not workspace then
      return
    end

    local by_id = {}
    for _, target in ipairs(ctx.targets) do
      by_id[window_id(target)] = target
    end

    -- The size of a lone window comes from the aspect option, and that option
    -- hands out a box across both dead lines and then a negative width. Events
    -- alone do not keep the option in step, so settle it here as well.
    aspect(true)

    local loose = free[workspace.id] or {}
    local present = {}

    for id, box in pairs(slots(workspace, ctx.targets, ctx.area)) do
      local target = by_id[id]
      present[id] = true

      if target and not loose[id] then
        target:place({ x = box.x, y = box.y, w = box.w, h = box.h })
      end
    end

    prune(loose, present)
    free[workspace.id] = loose

    local wish_list = wanted_of(workspace)
    prune(wish_list, present)
    wanted[workspace.id] = wish_list
  end,

  layout_msg = function(ctx, msg)
    local command = (msg or ""):match("^(%S+)")

    if command == "full" then
      ONE_WINDOW_FULL_WIDTH = not ONE_WINDOW_FULL_WIDTH
      return true
    end

    -- Hand a window back to the grid: forget its box, and the relayout that
    -- follows places it in its column again. Without an argument, the whole
    -- workspace goes back.
    if command == "retile" or command == "retileall" then
      local first = ctx.targets[1]
      local workspace = first and first.window and first.window.workspace
      local loose = workspace and free[workspace.id]

      local back = {}

      local function forget(id)
        if not id or not loose or not loose[id] then
          return
        end

        -- Freeing a window put it in pseudo mode, so putting it back has to leave
        -- pseudo mode too. Without that the window keeps its own size, centred in
        -- the column instead of filling it.
        for _, target in ipairs(ctx.targets) do
          if window_id(target) == id and target.window then
            back[#back + 1] = tostring(target.window.address)
          end
        end

        loose[id] = nil
      end

      -- A window going back to its column also loses the height it was given, so
      -- "back in the column" means the whole column.
      local function forget_height(id)
        if id and workspace then
          wanted_of(workspace)[id] = nil
        end
      end

      if command == "retileall" then
        -- Copy the ids first: forget() writes to the table being walked.
        local loose_ids = {}
        for id in pairs(loose or {}) do
          loose_ids[#loose_ids + 1] = id
        end
        for _, id in ipairs(loose_ids) do
          forget(id)
          forget_height(id)
        end
      else
        local me = focused_id(ctx)
        forget(me)
        forget_height(me)
      end

      for _, address in ipairs(back) do
        hl.dispatch(hl.dsp.window.pseudo({ window = "address:" .. address }))
      end

      return true
    end

    -- Change the height of the focused window inside its column. The width and the
    -- x stay what the dead lines need, so the height is the size a window here can
    -- have. The delta is in pixels, so the same key can be a small or a big step.
    if command == "vresize" or command == "vreset" then
      local first = ctx.targets[1]
      local workspace = first and first.window and first.window.workspace
      if not workspace then
        return false
      end

      local id = focused_id(ctx)
      if not id then
        return false
      end

      local wish_list = wanted_of(workspace)

      if command == "vreset" then
        wish_list[id] = nil
        return true
      end

      local delta = tonumber((msg or ""):match("^%S+%s+(-?%d+)")) or 100
      local box = slots(workspace, ctx.targets, ctx.area)[id]
      if not box then
        return false
      end

      local height = box.h + delta
      wish_list[id] = math.max(MIN_H, math.min(height, ctx.area.h))
      return true
    end

    -- Free a window for the mouse, by the focused window or by an address.
    -- Pseudo mode is a toggle, so only the place that knows whether a window is
    -- already free may switch it: switching a free window again would lock it
    -- back. The bindings ask here instead of toggling it themselves.
    if command == "grab" or command == "freetoggle" then
      local first = ctx.targets[1]
      local workspace = first and first.window and first.window.workspace
      if not workspace then
        return false
      end

      -- The bindings pass the address of the window the pointer is on, because
      -- pressing on a window does not focus it first. Without an address the
      -- focused window is the one to free.
      local loose = loose_of(workspace)
      local arg = (msg or ""):match("^%S+%s+(%S+)")
      local target
      if arg and arg ~= "" then
        target = target_at(ctx, arg)
      else
        target = focused_target(ctx)
      end

      local id = target and window_id(target)
      if not id then
        return false
      end

      if command == "grab" and loose[id] then
        -- Already out of the grid. Handled, and nothing left to do: the mouse
        -- sends this on every press, so a second press must stay quiet.
        return true
      end

      if command == "freetoggle" then
        loose[id] = not loose[id]
      else
        loose[id] = true
      end

      hl.dispatch(hl.dsp.window.pseudo({ window = "address:" .. tostring(target.window.address) }))
      return true
    end

    if command == "recalc" then
      return true
    end

    if command == "swapdir" then
      local dir = ((msg or ""):match("^%S+%s+(%a)") or ""):lower()
      swap_direction(ctx, dir)
      return true
    end

    if command == "promote" or command == "swapnext" or command == "swapprev" then
      local focused = focused_id(ctx)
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

  -- No active workspace is a moment between two workspaces, not a workspace that
  -- runs a different layout. Restoring the aspect option here would put it back
  -- while this layout is still the one on screen.
  if not active then
    return
  end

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
