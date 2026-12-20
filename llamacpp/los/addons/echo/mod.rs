// The echo addon: the minimal second example (issue #5) -- a plain-text
// status line in the daemon's journal, one line per meaningful change. It
// exists to prove the addon pattern generalizes beyond the keyboard LEDs: no
// thread, no device, no privileges, just `on_tick` reading the snapshot.
//
// It is also a real debugging tool: with the feature on, `journalctl --user
// -u los.service -f` shows what the daemon sees every gather (router up/down,
// busy/total slots, tok/s, the box stats) without the TUI open.
//
// Enable with `--features echo`; see addons/README.md for the guide.

use std::sync::Mutex;

use crate::addons::HardwareAddon;
use crate::daemon::Snapshot;
use crate::util;

pub struct EchoAddon {
    /// The last line logged, so only meaningful changes reach the journal.
    last: Mutex<Option<String>>,
}

impl EchoAddon {
    pub fn new() -> Self {
        EchoAddon {
            last: Mutex::new(None),
        }
    }
}

impl HardwareAddon for EchoAddon {
    fn name(&self) -> &str {
        "echo"
    }

    fn on_tick(&self, snap: &Snapshot) {
        // The slot picture: slots exist only for loaded models (the daemon
        // never probes a sleeper), so summing them is the whole picture.
        let busy: usize = snap
            .models
            .iter()
            .filter_map(|m| m.slots)
            .map(|s| s.busy)
            .sum();
        let total: usize = snap
            .models
            .iter()
            .filter_map(|m| m.slots)
            .map(|s| s.total)
            .sum();
        let line = format!(
            "router {} | {}/{} slots | tok/s {} | cpu {:.0}% | ram {:.0}% | temp {:.0}C",
            if snap.router_up { "up" } else { "DOWN" },
            busy,
            total,
            snap.tok_s
                .map(|t| format!("{t:.1}"))
                .unwrap_or_else(|| "-".into()),
            snap.host.cpu_pct,
            snap.host.ram_fraction * 100.0,
            snap.host.temp_c,
        );
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_deref() != Some(line.as_str()) {
            util::log(&format!("echo: {line}"));
            *last = Some(line);
        }
    }
}
