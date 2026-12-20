// The request-path contract suite for the los daemon, in Rust.
//
// Three groups over one spawned daemon against one fake upstream each:
//   routing -- the `auto` alias, the tiers, the rewritten model field
//   slots   -- the slot-lease arbiter every agent gate on the box trusts
//   limits  -- the caps the request path answers with a status, not a reset
//
// Run: cargo test --manifest-path llamacpp/los/Cargo.toml --test autorouter

mod harness;
mod limits;
mod routing;
mod slots;
