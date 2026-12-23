// The pure data model, ported from sniff_llms (specs/monitoring.md, "Layout").
// Hard rule: no ratatui, no crossterm, no los daemon types — this layer is
// shared by the daemon side and the view side at compile time and stays pure.

pub mod chat;
pub mod http;
pub mod json;
pub mod rate;
pub mod subagent;
pub mod text;
pub mod transcript;
pub mod turn;
pub mod wire;

#[cfg(test)]
mod spec;
