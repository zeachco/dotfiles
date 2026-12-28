// The addon layer: hardware-feedback plugins compiled into the daemon behind
// cargo features (issue #5). An addon renders what the daemon already knows --
// the keyboard-LED ring on the Framework box is the first one -- so the box
// has ONE process polling the router instead of a second daemon doing it on
// the side.
//
// The contract, in one paragraph: the daemon calls `start` once before its
// loop (a failure disables that addon and is logged; the daemon runs on), then
// calls `on_tick` with the fresh snapshot after every full gather. An addon
// must not block the tick (hand heavy work to a thread it owns from `start`)
// and must not panic. Addons never poll the router themselves: the snapshot
// is the daemon's own observation, so the rules it carries -- /slots only for
// loaded models, a sleeping model never probed (a probe would RELOAD its
// weights) -- are inherited, not reimplemented.
//
// Compilation strategy (the open decision in issue #5, resolved): feature-
// gated modules inside the los crate. Each addon lives in `addons/<name>/`,
// its own folder, and is included from here behind `#[cfg(feature = ...)]`
// via `#[path]`. The core builds with zero addon dependencies and a box
// without the addon's hardware never even compiles the code (setup.sh turns
// the feature on only when the hardware tool is on PATH). The alternative --
// addon crates spawned as subprocesses fed by a socket -- would reintroduce
// the second process and a second poller this layer exists to remove.
//
// See addons/README.md for the contributor guide.

use crate::daemon::Snapshot;
use serde_json::Value;

/// One hardware-feedback addon.
pub trait HardwareAddon: Send + Sync {
    /// The addon's name, for the daemon's log lines.
    fn name(&self) -> &str;

    /// Called once, before the daemon's loop starts. Anything the addon needs
    /// beyond the snapshot (a thread, a device handle) is set up here. An Err
    /// disables the addon: the daemon logs the reason and runs on without it
    /// -- a missing device never takes the daemon down.
    fn start(&self) -> Result<(), String> {
        Ok(())
    }

    /// Called after every full gather, with the fresh snapshot (router state,
    /// models and their probed slots, the GPU numbers, the live speed and the
    /// box stats in `host`). Keep it cheap: the tick waits for every addon.
    /// An addon that needs its own cadence stores what it needs and runs a
    /// thread it started in `start` (see addons/framework-rgb).
    fn on_tick(&self, snap: &Snapshot) {
        let _ = snap;
    }

    /// Called when an overlay event arrives through the control API
    /// (`los overlay <event>`): a request for a temporary animation that takes
    /// over the addon's output until it finishes or expires. The voice
    /// sequence (bin/micd) is the first sender. The default ignores the event;
    /// an Err refuses it and is reported back to the caller. Cheap: the event
    /// only records intent, the addon's own thread renders it.
    fn on_overlay(&self, _event: &str) -> Result<(), String> {
        Ok(())
    }

    /// An optional control-API surface. The daemon's dispatch forwards a
    /// request whose `op` names this addon to `api`, and the first `Some` is
    /// the reply. Addons without a surface return `None` (the default) and the
    /// daemon reports the op as unhandled. Keep it cheap and total: it runs on
    /// the API thread and must never panic. The monitoring addon is the first
    /// user (`{"op":"monitoring",...}`).
    fn api(&self, _req: &Value) -> Option<Value> {
        None
    }

    /// Called when the addon is disabled at runtime -- the TUI's plugins popup
    /// (^P) or `los addon <name> off`: stop everything `start` began (threads,
    /// device handles) and leave the device in its off state. The default is a
    /// no-op for stateless addons. A failure is logged and the addon still
    /// leaves the tick: the user's intent wins over a device that will not shut
    /// down. Enabling again calls `start` once more.
    fn stop(&self) -> Result<(), String> {
        Ok(())
    }
}

/// The addons compiled into this binary: one entry per enabled feature, in
/// registration order. Empty on a box built without features -- the default
/// build, and the shape every box without the addon's hardware gets.
// The pushes are feature-gated: a build without features registers nothing
// (so `mut` is unused there), and a vec![] literal cannot hold cfg'd
// elements, so the create-then-push shape stays.
#[allow(clippy::vec_init_then_push, unused_mut)]
pub fn registry() -> Vec<Box<dyn HardwareAddon>> {
    let mut out: Vec<Box<dyn HardwareAddon>> = Vec::new();
    #[cfg(feature = "framework-rgb")]
    out.push(Box::new(framework_rgb::RgbAddon::new()));
    #[cfg(feature = "echo")]
    out.push(Box::new(echo::EchoAddon::new()));
    #[cfg(feature = "monitoring")]
    out.push(Box::new(monitoring::daemon::MonitoringAddon::new()));
    #[cfg(feature = "voice")]
    out.push(Box::new(voice::VoiceAddon::new()));
    #[cfg(feature = "huggingface")]
    out.push(Box::new(huggingface::daemon::HuggingFaceAddon::new()));
    out
}

// The addon modules live in addons/<name>/, their own folders; the feature
// gate keeps them out of the build entirely when the feature is off.
#[cfg(feature = "framework-rgb")]
#[path = "../addons/framework-rgb/mod.rs"]
pub mod framework_rgb;

#[cfg(feature = "echo")]
#[path = "../addons/echo/mod.rs"]
pub mod echo;

#[cfg(feature = "monitoring")]
#[path = "../addons/monitoring/mod.rs"]
pub mod monitoring;

#[cfg(feature = "voice")]
#[path = "../addons/voice/mod.rs"]
pub mod voice;

#[cfg(feature = "huggingface")]
#[path = "../addons/huggingface/mod.rs"]
pub mod huggingface;
