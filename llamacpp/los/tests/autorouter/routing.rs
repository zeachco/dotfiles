// Routing-contract tests for the los daemon's request path (llamacpp/los,
// the old node autorouter's contract).
//
// The alias contract every harness client relies on: GET /v1/models serves one
// `auto` card that MIRRORS the routed model's card shape (status, args,
// architecture, per-slot context), chat completions for `auto` are forwarded to
// the target with the `model` field rewritten back to the alias (JSON and SSE
// alike), concrete ids pass through untouched, and unknown ids or empty tiers
// are refused with a named error.

use super::harness::*;
use serde_json::json;

/// One resident MAIN plus two unloaded models: the target never depends on
/// free GPU memory, and auto-small has a member that exists but is not loaded.
fn setup() -> (Fake, Router) {
    let fake = Fake::start();
    fake.set_models(vec![
        card(MAIN, "loaded"),
        card(FAST, "unloaded"),
        card(SMALL, "unloaded"),
    ]);
    let router = start_router(fake.port, &[("AUTOROUTER_TIER_SMALL", SMALL)]);
    (fake, router)
}

#[test]
fn models_serves_the_auto_card_mirroring_the_target_plus_tier_cards() {
    let (fake, router) = setup();
    let r = http_get(router.port, "/v1/models").expect("models");
    assert_eq!(r.status, 200);
    let data = r.json()["data"].as_array().cloned().expect("data array");
    let auto = &data[0];
    assert_eq!(auto["id"], "auto");
    assert_eq!(auto["status"]["value"], "loaded");
    // The card mirrors the target's own shape, so llamacpp-sync and
    // llamacpp-discover consume it unchanged.
    assert_eq!(
        auto["status"]["args"],
        json!(["--port", "9123", "--parallel", "4", "--ctx-size", "65536"])
    );
    assert_eq!(
        auto["architecture"],
        json!({ "input_modalities": ["text"], "output_modalities": ["text"] })
    );
    // --ctx-size 65536 split across --parallel 4 -> 16384 per conversation.
    assert_eq!(auto["context_length"], 16384);
    assert_eq!(auto["routing"]["target"], MAIN);
    assert!(
        auto["routing"]["reason"]
            .as_str()
            .expect("reason")
            .contains("TestMain-7B resident")
    );
    let cfg = &auto["routing"]["config"];
    assert_eq!(cfg["default"], DEFAULT_MODEL);
    assert_eq!(cfg["main"], MAIN);
    assert_eq!(cfg["fast"], FAST);
    assert_eq!(cfg["switch_gib"].as_f64(), Some(48.0));
    // The three default tiers ride along; auto-small was overridden to SMALL.
    // They are found by id, not position: the merged pool's concrete cards
    // (remote-los-federation) follow the aliases.
    let mut tier_ids: Vec<&str> = data
        .iter()
        .filter_map(|t| t["id"].as_str())
        .filter(|id| id.starts_with("auto-"))
        .collect();
    tier_ids.sort();
    assert_eq!(tier_ids, vec!["auto-fast", "auto-small", "auto-smart"]);
    let small = data
        .iter()
        .find(|t| t["id"] == "auto-small")
        .expect("auto-small card");
    assert!(small["routing"]["target"].is_null());
    assert_eq!(small["routing"]["members"], json!([SMALL]));
    // The alias cards come first, the concrete cards after (the pinned order).
    let first_concrete = data
        .iter()
        .position(|m| m.get("peer").is_some())
        .expect("a concrete card");
    assert!(
        data[..first_concrete]
            .iter()
            .all(|m| m.get("peer").is_none()),
        "the alias cards precede the concrete ones"
    );
    // The merged pool's concrete cards: every pooled id, local and remote,
    // each with a `peer` (null for local -- no remote is configured here).
    // They carry status + architecture, the shape llamacpp-sync requires of
    // every card, so the whole list stays a llama.cpp router.
    for id in [MAIN, FAST, SMALL] {
        let card = data
            .iter()
            .find(|m| m["id"] == id)
            .unwrap_or_else(|| panic!("{id} card"));
        assert!(
            card["peer"].is_null(),
            "{id} is local (no remote configured)"
        );
        assert!(card["status"].is_object(), "{id} card has a status object");
        assert!(
            card["architecture"].is_object(),
            "{id} card has an architecture"
        );
    }
    drop(fake);
    drop(router);
}

#[test]
fn routing_reports_the_live_decision_and_config() {
    let (_fake, router) = setup();
    let r = http_get(router.port, "/v1/routing").expect("routing");
    assert_eq!(r.status, 200);
    let body = r.json();
    assert_eq!(body["target"], MAIN);
    let cands = body["candidates"].as_array().cloned().expect("candidates");
    assert!(
        cands
            .iter()
            .any(|c| c["id"] == MAIN && c["status"] == "loaded" && c["ctx"] == 16384),
        "the resident main is a candidate with its per-slot context: {cands:?}"
    );
    assert_eq!(body["config"]["default"], DEFAULT_MODEL);
    assert!(
        body["tiers"].get("auto-small").is_some(),
        "tier decisions are included"
    );
}

#[test]
fn chat_completions_for_auto_route_to_the_target_and_rewrite_the_model_back() {
    let (fake, router) = setup();
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "auto", "messages": [{ "role": "user", "content": "hi" }] }).to_string(),
    )
    .expect("chat");
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["model"], "auto");
    assert_eq!(r.header("x-autorouter-target"), Some(MAIN));
    // The fake upstream saw the concrete target, not the alias.
    assert_eq!(
        fake.state.lock().unwrap().last_chat.as_ref().unwrap()["model"],
        MAIN
    );
}

#[test]
fn an_sse_stream_keeps_its_shape_with_the_model_rewritten_to_the_alias() {
    let (fake, router) = setup();
    fake.state.lock().unwrap().sse = true;
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "auto", "stream": true }).to_string(),
    )
    .expect("sse chat");
    assert_eq!(r.status, 200);
    assert!(
        r.header("content-type")
            .unwrap_or("")
            .contains("text/event-stream")
    );
    assert_eq!(r.header("x-autorouter-target"), Some(MAIN));
    let text = &r.body;
    assert_eq!(
        text.matches("\"model\":\"auto\"").count(),
        2,
        "both chunks rewritten:\n{text}"
    );
    assert!(
        text.contains("data: [DONE]"),
        "[DONE] passes through untouched"
    );
    assert!(
        !text.contains(MAIN),
        "the target id never leaks into the stream"
    );
}

#[test]
fn a_concrete_model_id_passes_through_with_its_own_name_intact() {
    let (_fake, router) = setup();
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": FAST, "messages": [] }).to_string(),
    )
    .expect("chat");
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["model"], FAST);
    assert_eq!(r.header("x-autorouter-target"), Some(FAST));
}

#[test]
fn an_unknown_model_is_refused_with_404() {
    let (_fake, router) = setup();
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "no-such-model" }).to_string(),
    )
    .expect("chat");
    assert_eq!(r.status, 404);
    assert_eq!(r.json()["error"]["type"], "invalid_request_error");
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .expect("message")
            .contains("unknown model 'no-such-model'")
    );
}

#[test]
fn a_tier_with_nothing_resident_refuses_with_503_naming_what_to_load() {
    let (_fake, router) = setup();
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "auto-small" }).to_string(),
    )
    .expect("chat");
    assert_eq!(r.status, 503);
    let body = r.json();
    assert_eq!(body["error"]["code"], "tier_empty");
    let msg = body["error"]["message"].as_str().expect("message");
    assert!(msg.contains("no model of this tier is loaded"), "{msg}");
    assert!(
        msg.contains("Available but not loaded: TestSmall-1B"),
        "{msg}"
    );
    assert!(msg.contains("los load TestSmall-1B"), "{msg}");
}

#[test]
fn health_reports_the_upstream_as_healthy() {
    let (fake, router) = setup();
    let r = http_get(router.port, "/health").expect("health");
    assert_eq!(r.status, 200);
    let body = r.json();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["upstream_healthy"], true);
    assert_eq!(body["upstream"], format!("http://127.0.0.1:{}", fake.port));
}

// ---- POST /models/load: the load gate -----------------------------------------------
//
// A client asking for a load may not pull weights in: only a model the box
// already holds (loaded, sleeping, or loading) or one starred in los may
// load. Everything else is refused with 403 load_refused, and the user loads
// by hand (los load <id>) or stars the model in the TUI.

#[test]
fn a_load_for_an_unloaded_model_that_is_not_a_favorite_is_refused() {
    let (fake, router) = setup();
    let r = http_post(
        router.port,
        "/models/load",
        &json!({ "model": FAST }).to_string(),
    )
    .expect("load");
    assert_eq!(r.status, 403);
    assert_eq!(r.json()["error"]["code"], "load_refused");
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .expect("message")
            .contains("not loaded and not a los favorite")
    );
    // Nothing reached the router: no weights pulled in.
    assert!(fake.state.lock().unwrap().loads.is_empty());
}

#[test]
fn a_load_for_a_favorite_model_passes_through() {
    let (fake, router) = setup();
    // Star FAST in the los overrides file; the daemon reads it per request,
    // so the star lands on the very next one.
    std::fs::write(
        router.overrides_file(),
        json!({ "favorites": [FAST] }).to_string(),
    )
    .expect("write overrides");
    let r = http_post(
        router.port,
        "/models/load",
        &json!({ "model": FAST }).to_string(),
    )
    .expect("load");
    assert_eq!(r.status, 200);
    let loads = fake.state.lock().unwrap().loads.clone();
    assert_eq!(loads.len(), 1);
    assert_eq!(loads[0]["model"], FAST);
}

#[test]
fn a_load_for_a_resident_model_passes_through() {
    let (fake, router) = setup();
    // MAIN is loaded in setup(): the router answers such a load as a no-op,
    // so the gate lets it through without a star.
    let r = http_post(
        router.port,
        "/models/load",
        &json!({ "model": MAIN }).to_string(),
    )
    .expect("load");
    assert_eq!(r.status, 200);
    let loads = fake.state.lock().unwrap().loads.clone();
    assert_eq!(loads.len(), 1);
    assert_eq!(loads[0]["model"], MAIN);
}

#[test]
fn a_load_for_an_unknown_model_still_reaches_the_router() {
    let (fake, router) = setup();
    // The gate only binds ids the pool knows; an unknown id passes through
    // and the box answers it as before (the real router's 404; the fake
    // answers ok).
    let _r = http_post(
        router.port,
        "/models/load",
        &json!({ "model": "no-such-model" }).to_string(),
    )
    .expect("load");
    let loads = fake.state.lock().unwrap().loads.clone();
    assert_eq!(loads.len(), 1);
    assert_eq!(loads[0]["model"], "no-such-model");
}
