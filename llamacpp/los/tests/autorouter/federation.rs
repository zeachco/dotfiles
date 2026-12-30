// Remote-los-federation contract tests (specs/todo/20261227-212830-01),
// plus the session-affinity contract (specs/todo/20261228-234420-01): the
// session headers ride to the serving box, and a session stays on the box
// its turns keep landing on while that box still serves the tier.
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
    let local_card = data
        .iter()
        .find(|m| m["id"] == json!(MAIN))
        .expect("local card");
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
    let router = hub_with_remote(
        &local,
        &remote,
        Some(("AUTOROUTER_TIER_FAST", REMOTE_MODEL)),
    );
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

// ---- session affinity (specs/todo/20261228-234420-01) --------------------------------

const LOCAL_MODEL: &str = "TestLocal-3B";
/// The session headers pi's provider sends, forwarded to the serving box.
const SESSION: &[(&str, &str)] = &[
    ("x-session-affinity", "sess-abc"),
    ("x-session-id", "sid-1"),
];

fn chat_body(model: &str) -> String {
    json!({ "model": model, "messages": [{ "role": "user", "content": "hi" }] }).to_string()
}

/// One header of a recorded request, matched case-insensitively.
fn header_of(headers: &[(String, String)], name: &str) -> Option<String> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
}

/// Wait until the hub's routing view lists `id` as a resident member of the
/// `alias` tier -- the local model list is cached ~3 s, so a state change
/// surfaces only after the cache expires.
fn wait_for_tier_resident(port: u16, alias: &str, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let view = http_get(port, "/v1/routing").expect("routing view").json();
        let resident = view["tiers"][alias]["resident"]
            .as_array()
            .map(|a| a.iter().any(|m| *m == json!(id)))
            .unwrap_or(false);
        if resident {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{id} never became resident of {alias}: {view}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn session_headers_ride_to_the_serving_box() {
    let local = Fake::start();
    local.set_models(vec![card(MAIN, "loaded")]);
    let remote = Fake::start();
    remote.set_models(vec![card(REMOTE_MODEL, "loaded")]);
    let router = hub_with_remote(
        &local,
        &remote,
        Some(("AUTOROUTER_TIER_FAST", REMOTE_MODEL)),
    );
    wait_for_model(router.port, REMOTE_MODEL);

    let resp = http_post_headers(
        router.port,
        "/v1/chat/completions",
        &chat_body("auto-fast"),
        SESSION,
    )
    .expect("chat");
    assert_eq!(resp.status, 200);
    // The serving box received the session headers, so its own router can do
    // local slot affinity for the session.
    let headers = remote
        .state
        .lock()
        .unwrap()
        .last_chat_headers
        .clone()
        .expect("remote got the chat");
    assert_eq!(
        header_of(&headers, "x-session-affinity").as_deref(),
        Some("sess-abc")
    );
    assert_eq!(
        header_of(&headers, "x-session-id").as_deref(),
        Some("sid-1")
    );
    // The local box was not involved.
    assert!(local.state.lock().unwrap().last_chat.is_none());
}

#[test]
fn a_session_stays_on_the_box_it_first_landed_on() {
    let local = Fake::start();
    // The tier spans the pool, local member first in preference order. The
    // local member starts unloaded, so the session's first turn lands on the
    // remote box -- the only resident member.
    local.set_models(vec![card(LOCAL_MODEL, "unloaded")]);
    let remote = Fake::start();
    remote.set_models(vec![card(REMOTE_MODEL, "loaded")]);
    let router = hub_with_remote(
        &local,
        &remote,
        Some((
            "AUTOROUTER_TIER_FAST",
            &format!("{LOCAL_MODEL},{REMOTE_MODEL}"),
        )),
    );
    wait_for_model(router.port, REMOTE_MODEL);

    // Turn 1: only the remote member is resident; the session maps to it.
    let resp = http_post_headers(
        router.port,
        "/v1/chat/completions",
        &chat_body("auto-fast"),
        SESSION,
    )
    .expect("chat");
    assert_eq!(resp.status, 200);
    assert_eq!(remote.state.lock().unwrap().chat_count, 1);
    assert_eq!(local.state.lock().unwrap().chat_count, 0);

    // The local member becomes resident: preference order would now pick it.
    local.set_models(vec![card(LOCAL_MODEL, "loaded")]);
    wait_for_tier_resident(router.port, "auto-fast", LOCAL_MODEL);

    // Turn 2: affinity keeps the session on the remote box, even though the
    // local member is now the preferred one. The local box is never asked.
    let resp = http_post_headers(
        router.port,
        "/v1/chat/completions",
        &chat_body("auto-fast"),
        SESSION,
    )
    .expect("chat");
    assert_eq!(resp.status, 200);
    let st = remote.state.lock().unwrap();
    assert_eq!(st.chat_count, 2);
    assert_eq!(
        st.last_chat.clone().expect("chat")["model"],
        json!(REMOTE_MODEL)
    );
    assert_eq!(local.state.lock().unwrap().chat_count, 0);

    // A request without a session key has no affinity: preference order picks
    // the local member, and the local box serves it.
    let resp =
        http_post(router.port, "/v1/chat/completions", &chat_body("auto-fast")).expect("chat");
    assert_eq!(resp.status, 200);
    let st = local.state.lock().unwrap();
    assert_eq!(st.chat_count, 1);
    assert_eq!(
        st.last_chat.clone().expect("chat")["model"],
        json!(LOCAL_MODEL)
    );
}
