// The monitoring addon: the traffic monitor ported from sniff_llms, per
// specs/monitoring.md. The domain layer (domain/) and the daemon side
// (daemon/: the chat store, the usage accumulator, the addon) collect the
// data; the view (view/) renders it in the los TUI, fetched over the control
// API. The agents (codex / claude-code tails) come in a later phase.

pub mod daemon;
pub mod domain;
pub mod view;
