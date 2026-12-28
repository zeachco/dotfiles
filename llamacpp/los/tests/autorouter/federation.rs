// Remote-los-federation contract tests (specs/todo/20261227-212830-01).
//
// One hub federating with one fake remote: the merged pool, the `peer` field
// on /v1/models, and the forwarding of concrete and tier requests to the box
// that serves them. The remote is a Fake standing in for a remote los :7080 --
// it serves /v1/peers for the hub's poll and /v1/chat/completions for the
// forward. The local Fake is the hub's own router (LOS_URL).
//
// The peer name is the remote URL's host (127.0.0.1): a LOS_REMOTES entry has
// no explicit name, so it defaults to the host of its URL.

use super::harness::*;
use serde_json::json;
use std::thread;
use std::time::{Duration, Instant};

const REMOTE_MODEL: &str = "TestRemote-3B";
const PEER: &str = "127.0.0.1";

/// Wait until the hub's /v1/models carries `id` -- the first remote poll has
/// landed and the merged pool shows it.
fn wait_for_model(port: u16, id: &str) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let view = http_get(port, "/v1/models").expect("models view").json();
        let has = view["data"]
            .as_array()
            .map(|a| a.iter().any(|m| m["id"] == json!(id)))
            .unwrap_or(false);
        if has {
            return view;
        }
        assert!(
            Instant::now() < deadline,
            "model {id} never appeared in /v1/models: {view}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// A hub over `local`, federating with the remote at `remote`'s URL. `tier_env`
/// optionally sets a tier's members (AUTOROUTER_TIER_<NAME>).
fn hub_with_remote(local: &Fake, remote: &Fake, tier_env: Option<(&str, &str)>) -> Router {
    let url = format!("http://127.0.0.1:{}", remote.port);
    let mut env: Vec<(&str, &str)> = vec![("LOS_REMOTES", &url)];
    if let Some((k, v)) = tier_env {
        env.push((k, v));
    }
    start_router(local.port, &env)
}

#[test]
fn a_remote_model_shows_in_models_with_its_peer() {
    let local = Fake::start();
    local.set_models(vec![card(MAIN, "loaded")]);
    let remote = Fake::start();
    remote.set_models(vec![card(REMOTE_MODEL, "loaded")]);
    let router = hub_with_remote(&local, &remote, None);

    let view = wait_for_model(router.port, REMOTE_MODEL);
    let data = view["data"].as_array().unwrap();
    let remote_card = data
        .iter()
        .find(|m| m["id"] == json!(REMOTE_MODEL))
        .expect("remote model card");
    // The peer field names the box that serves it; the local model has none.
    assert_eq!(remote_card["peer"], json!(PEER));
    assert_eq!(remote_card["status"]["value"], json!("loaded"));
    let local_card = data.iter().find(|m| m["id"] == json!(MAIN)).expect("local card");
    assert_eq!(local_card["peer"], json!(null));
}

#[test]
fn a_concrete_remote_model_is_forwarded_to_its_box() {
    let local = Fake::start();
    local.set_models(vec![card(MAIN, "loaded")]);
    let remote = Fake::start();
    remote.set_models(vec![card(REMOTE_MODEL, "loaded")]);
    let router = hub_with_remote(&local, &remote, None);
    wait_for_model(router.port, REMOTE_MODEL);

    let resp = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": REMOTE_MODEL, "messages": [{ "role": "user", "content": "hi" }] })
            .to_string(),
    )
    .expect("chat");
    assert_eq!(resp.status, 200);
    // The remote box received the request unchanged...
    let last = remote
        .state
        .lock()
        .unwrap()
        .last_chat
        .clone()
        .expect("remote got the chat");
    assert_eq!(last["model"], json!(REMOTE_MODEL));
    // ...and the hub did not touch the local box.
    assert!(local.state.lock().unwrap().last_chat.is_none());
    // The response passes through with its model untouched; the target header
    // names the peer.
    assert_eq!(resp.json()["model"], json!(REMOTE_MODEL));
    assert_eq!(
        resp.header("x-autorouter-target").unwrap(),
        format!("{PEER}/{REMOTE_MODEL}")
    );
}

#[test]
fn a_tier_member_on_a_remote_box_is_served_from_that_box() {
    let local = Fake::start();
    local.set_models(vec![card(MAIN, "loaded")]);
    let remote = Fake::start();
    remote.set_models(vec![card(REMOTE_MODEL, "loaded")]);
    // auto-fast spans the pool: its only member lives on the remote.
    let router = hub_with_remote(&local, &remote, Some(("AUTOROUTER_TIER_FAST", REMOTE_MODEL)));
    wait_for_model(router.port, REMOTE_MODEL);

    let resp = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "auto-fast", "messages": [{ "role": "user", "content": "hi" }] })
            .to_string(),
    )
    .expect("chat");
    assert_eq!(resp.status, 200);
    // The tier resolved to the remote member and forwarded there.
    let last = remote
        .state
        .lock()
        .unwrap()
        .last_chat
        .clone()
        .expect("remote got the chat");
    assert_eq!(last["model"], json!(REMOTE_MODEL));
    // The local box was not asked to serve the tier.
    assert!(local.state.lock().unwrap().last_chat.is_none());
    // The response's model is rewritten back to the tier alias.
    assert_eq!(resp.json()["model"], json!("auto-fast"));
}

#[test]
fn a_chat_for_an_unloaded_remote_model_loads_it_then_forwards() {
    let local = Fake::start();
    local.set_models(vec![card(MAIN, "loaded")]);
    let remote = Fake::start();
    // The remote lists the model but holds it unloaded; a load makes it
    // resident (load_residents), the way a real box would.
    remote.set_models(vec![card(REMOTE_MODEL, "unloaded")]);
    remote.state.lock().unwrap().load_residents = true;
    let router = hub_with_remote(&local, &remote, None);
    wait_for_model(router.port, REMOTE_MODEL);

    let resp = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": REMOTE_MODEL, "messages": [{ "role": "user", "content": "hi" }] })
            .to_string(),
    )
    .expect("chat");
    assert_eq!(resp.status, 200);
    // The hub asked the remote box to load it...
    let loads = remote.state.lock().unwrap().loads.clone();
    assert_eq!(loads.len(), 1);
    assert_eq!(loads[0]["model"], json!(REMOTE_MODEL));
    // ...and only then forwarded the chat, which passes through untouched.
    let last = remote
        .state
        .lock()
        .unwrap()
        .last_chat
        .clone()
        .expect("chat forwarded");
    assert_eq!(last["model"], json!(REMOTE_MODEL));
    assert_eq!(resp.json()["model"], json!(REMOTE_MODEL));
}