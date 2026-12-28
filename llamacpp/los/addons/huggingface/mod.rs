// The huggingface addon (specs/huggingface.md): a GGUF search over the model
// list's filter, with the picked quant downloaded into the router's directory
// and registered (preset section, provenance, fetch recipe, router reload).
//
// domain.rs is the pure logic, daemon.rs the control-API surface and download
// thread (no TUI types), view.rs the TUI side (no daemon types; the two meet
// at the control API's JSON, like monitoring).

pub mod daemon;
pub mod domain;
pub mod view;
