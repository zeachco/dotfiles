-- Keep animations enabled. No single_window_aspect_ratio here: a single window
-- should use the full screen width, not be capped by a max ratio.
hl.config({
	general = {
		gaps_in = 2,
		gaps_out = 2,
		-- layout = "scrolling",
	},
	animations = {
		enabled = true,
	},
	scrolling = {
		-- Hyprland only scrolls a hover-focused column into view when at least
		-- this fraction of it is already on screen (default 0.4). With 0, hovering
		-- the sliver of a half-hidden column also brings it fully into view.
		follow_min_visible = 0,
	},
})

-- Preserve the legacy sliding workspace transition.
hl.animation({ leaf = "workspaces", enabled = true, speed = 4, bezier = "default", style = "slide" })

-- Every window: fully opaque when focused, 0.95 when inactive. Loaded after
-- Omarchy's defaults so it out-ranks the per-app transparent_window rules.
o.window({ class = ".*" }, { opacity = "1.0 0.95" })

-- Netflix never goes translucent, focused or not. The video is the content, so
-- blurring the desktop through it only hurts. Hyprland applies opacity rules
-- top to bottom, last match wins, and "override" sets an absolute value
-- instead of multiplying the one above. Class comes from the launcher:
-- plasma-bigscreen-webapp --name Netflix -> bigscreen-webapp-netflix.
o.window("bigscreen-webapp-netflix", {
  opacity = "1.0 override 1.0 override 1.0 override",
})
