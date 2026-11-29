-- See https://wiki.hypr.land/Configuring/Basics/Monitors/
-- List current monitors and supported resolutions with: hyprctl monitors all

-- 1: matches this 1440p monitor at compositor scale 1. Raise to 2 only on
-- scale-2 HiDPI screens, or GTK apps (Spotify, Steam UI) render double-size.
local omarchy_gdk_scale = 1
local omarchy_monitor_scale = 1

hl.env("GDK_SCALE", tostring(omarchy_gdk_scale))
hl.monitor({ output = "", mode = "preferred", position = "auto", scale = omarchy_monitor_scale })
-- Sony TV on HDMI-A-1 (the box's single HDMI port, so the name is stable):
-- 4K caps at 30Hz over this HDMI link, 1080p@60 is its fastest 16:9 mode.
hl.monitor({ output = "HDMI-A-1", mode = "1920x1080@60", position = "auto", scale = 1 })
hl.monitor({ output = "DP-4", mode = "preferred", position = "auto", scale = 1 })

-- Portrait/rotated secondary monitor (transform: 1 = 90°, 3 = 270°).
-- hl.monitor({ output = "DP-2", mode = "preferred", position = "auto", scale = 1, transform = 1 })
