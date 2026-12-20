// Slot-lease arbiter contract tests for the los daemon's request path
// (llamacpp/los, the old node autorouter's contract).
//
// The arbiter is what every agent gate on this box trusts (pi's
// llamacpp-slot-gate, opencode, the nightly jobs): free = total_slots -
// leases - headroom, leases expire when their client dies, and the queue
// hands out the slot that frees up. These tests spawn the real router
// against the fake upstream and pin that contract over HTTP.
//
// The fake upstream's default state is one resident chat model (MAIN, 4
// slots) plus one unloaded model, so the routing target is deterministic
// whatever the box's free GPU memory is.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::harness::*;
use serde_json::{Value, json};

/// One resident MAIN (4 slots) plus one unloaded model.
fn setup() -> (Fake, Router) {
    let fake = Fake::start();
    fake.set_models(vec![card(MAIN, "loaded"), card(SMALL, "unloaded")]);
    let router = start_router(fake.port, &[]);
    (fake, router)
}

/// Claim a lease and assert the grant answered 200; returns the whole reply.
fn claim(router: &Router, body: Value) -> Value {
    let r = http_post(router.port, "/v1/slots/claim", &body.to_string()).expect("claim");
    assert_eq!(r.status, 200, "claim failed: {}", r.body);
    r.json()
}

#[test]
fn the_view_reports_capacity_headroom_and_free_slots() {
    let (_fake, router) = setup();
    let r = http_get(router.port, "/v1/slots").expect("slots");
    assert_eq!(r.status, 200);
    assert_eq!(
        r.json(),
        json!({
            "model": MAIN,
            "serving": true,
            "port": 9123,
            "total_slots": 4,
            "busy": 0,
            "leased": 0,
            "headroom": 1,
            "account": "lease",
            "state": "loaded",
            "free": 3,
            "waiters": 0,
            "holders": [],
        })
    );
}

#[test]
fn a_claim_grants_a_lease_and_shows_the_holder() {
    let (_fake, router) = setup();
    let out = claim(
        &router,
        json!({ "client": "pane-1", "kind": "worker", "pane": "w1", "ttl": 30_000 }),
    );
    assert_eq!(out["renewed"], false);
    let token = out["lease"]["token"].as_str().expect("token");
    assert!(is_uuid(token), "token is not a uuid: {token}");
    assert_eq!(out["lease"]["model"], MAIN);
    assert_eq!(out["lease"]["client"], "pane-1");
    assert_eq!(out["lease"]["kind"], "worker");
    assert_eq!(out["lease"]["pane"], "w1");
    let left = out["lease"]["ttl_left_s"].as_f64().expect("ttl_left_s");
    assert!((25.0..=30.0).contains(&left), "ttl_left_s={left}");
    assert_eq!(out["view"]["leased"], 1);
    assert_eq!(out["view"]["free"], 2);
    let holders = out["view"]["holders"].as_array().expect("holders");
    assert_eq!(holders.len(), 1);
    // The holder table only ever shows the first 8 characters of the token.
    assert_eq!(holders[0]["token"], &token[..8]);
    assert_eq!(holders[0]["client"], "pane-1");
    assert_eq!(holders[0]["pane"], "w1");
    assert_eq!(holders[0]["held_s"], 0);
}

#[test]
fn a_claim_without_a_body_defaults_client_and_kind() {
    let (_fake, router) = setup();
    let out = claim(&router, json!({}));
    assert_eq!(out["lease"]["client"], "unknown");
    assert_eq!(out["lease"]["kind"], "agent");
    assert!(out["lease"]["pane"].is_null());
}

#[test]
fn headroom_caps_the_leases_the_fourth_claim_is_refused_with_409() {
    let (_fake, router) = setup();
    for i in 0..3 {
        claim(&router, json!({ "client": format!("pane-{}", i + 1) }));
    }
    let r = http_post(
        router.port,
        "/v1/slots/claim",
        &json!({ "client": "pane-4" }).to_string(),
    )
    .expect("claim");
    assert_eq!(r.status, 409);
    let body = r.json();
    assert_eq!(body["error"]["code"], "no_free_slot");
    assert!(
        body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("no free slot")
    );
    // The refusal carries the live view so the client can explain itself.
    assert_eq!(body["slots"]["leased"], 3);
    assert_eq!(body["slots"]["free"], 0);
    let view = http_get(router.port, "/v1/slots").expect("slots").json();
    assert_eq!(view["leased"], 3);
    assert_eq!(view["free"], 0);
}

#[test]
fn claiming_with_a_held_token_renews_that_lease() {
    let (_fake, router) = setup();
    let first = claim(&router, json!({ "client": "pane-1", "kind": "worker" }));
    let token = first["lease"]["token"].as_str().expect("token").to_string();
    let r = http_post(
        router.port,
        "/v1/slots/claim",
        &json!({ "token": token, "client": "pane-9", "kind": "main" }).to_string(),
    )
    .expect("renew claim");
    assert_eq!(r.status, 200);
    assert_eq!(r.json()["renewed"], true);
    assert_eq!(r.json()["lease"]["token"], token);
    assert_eq!(r.json()["lease"]["client"], "pane-9");
    assert_eq!(r.json()["lease"]["kind"], "main");
    assert_eq!(r.json()["view"]["leased"], 1);
}

#[test]
fn renew_heartbeats_a_batch_and_reports_unknown_tokens_as_gone() {
    let (_fake, router) = setup();
    let a = claim(&router, json!({ "client": "pane-a" }));
    let b = claim(&router, json!({ "client": "pane-b" }));
    let ta = a["lease"]["token"].as_str().expect("token a");
    let tb = b["lease"]["token"].as_str().expect("token b");
    let r = http_post(
        router.port,
        "/v1/slots/renew",
        &json!({ "token": [ta, tb, "deadbeefdeadbeef"], "ttl": 20_000 }).to_string(),
    )
    .expect("renew");
    assert_eq!(r.status, 200);
    let body = r.json();
    assert_eq!(body["renewed"], 2);
    assert_eq!(body["gone"], json!(["deadbeef"]));
    assert_eq!(body["view"]["leased"], 2);
    // A single token (not an array) renews too.
    let single = http_post(
        router.port,
        "/v1/slots/renew",
        &json!({ "token": ta }).to_string(),
    )
    .expect("renew");
    assert_eq!(single.json()["renewed"], 1);
    assert_eq!(single.json()["gone"], json!([]));
}

#[test]
fn release_gives_the_slot_back_and_unknown_tokens_are_reported() {
    let (_fake, router) = setup();
    let a = claim(&router, json!({ "client": "pane-a" }));
    let ta = a["lease"]["token"].as_str().expect("token a").to_string();
    let r = http_post(
        router.port,
        "/v1/slots/release",
        &json!({ "token": [ta, "bogusbogusbogus"] }).to_string(),
    )
    .expect("release");
    assert_eq!(r.status, 200);
    let body = r.json();
    assert_eq!(body["released"], 1);
    assert_eq!(body["gone"], json!(["bogusbog"]));
    assert_eq!(body["view"]["leased"], 0);
    assert_eq!(body["view"]["free"], 3);
    let unknown = http_post(
        router.port,
        "/v1/slots/release",
        &json!({ "token": "nosuchtoken" }).to_string(),
    )
    .expect("release unknown");
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.json()["error"]["code"], "no_lease");
    assert_eq!(unknown.json()["gone"], json!(["nosuchto"]));
}

#[test]
fn wait_queues_a_client_until_a_slot_frees() {
    let (_fake, router) = setup();
    let mut tokens = Vec::new();
    for i in 0..3 {
        let out = claim(&router, json!({ "client": format!("pane-{}", i + 1) }));
        tokens.push(out["lease"]["token"].as_str().expect("token").to_string());
    }
    // The queue holds the connection open; fire it on a thread and check the
    // view while it waits, then free a slot under it.
    let (tx, rx) = mpsc::channel();
    let port = router.port;
    let body = json!({ "client": "queued", "deadline_ms": 20_000 }).to_string();
    thread::spawn(move || {
        let r = http_post(port, "/v1/slots/wait", &body);
        let _ = tx.send(r);
    });
    thread::sleep(Duration::from_millis(600));
    let mid = http_get(port, "/v1/slots").expect("slots").json();
    assert_eq!(mid["waiters"], 1);
    http_post(
        port,
        "/v1/slots/release",
        &json!({ "token": tokens[0] }).to_string(),
    )
    .expect("release");
    let out = rx.recv().expect("wait answer").expect("wait request");
    assert_eq!(out.status, 200);
    let body = out.json();
    assert_eq!(body["granted"], true);
    assert_eq!(body["lease"]["client"], "queued");
    // The freed slot went straight to the queued client: 3 leased + 1 headroom
    // fills the 4 slots, so nothing is free any more.
    assert_eq!(body["view"]["leased"], 3);
    assert_eq!(body["view"]["free"], 0);
}

#[test]
fn wait_times_out_with_408_when_nothing_frees() {
    let (_fake, router) = setup();
    for i in 0..3 {
        claim(&router, json!({ "client": format!("pane-{}", i + 1) }));
    }
    let r = http_post(
        router.port,
        "/v1/slots/wait",
        &json!({ "client": "impatient", "deadline_ms": 1000 }).to_string(),
    )
    .expect("wait");
    assert_eq!(r.status, 408);
    let body = r.json();
    assert_eq!(body["error"]["code"], "wait_timeout");
    assert!(
        body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("no free slot after")
    );
    assert!(
        body.get("slots").is_some(),
        "the timeout carries the live view"
    );
}

#[test]
fn an_expired_lease_frees_its_slot_and_renew_does_not_revive_it() {
    let (_fake, router) = setup();
    // 15s is the floor a client may ask for; the lease must be gone one TTL later.
    let out = claim(&router, json!({ "client": "dying", "ttl": 15_000 }));
    let token = out["lease"]["token"].as_str().expect("token").to_string();
    thread::sleep(Duration::from_millis(16_500));
    let view = http_get(router.port, "/v1/slots").expect("slots").json();
    assert_eq!(view["leased"], 0);
    assert_eq!(view["free"], 3);
    // The slot may have been handed to someone else in the meantime: an expired
    // token comes back in `gone`, it is never revived.
    let renewed = http_post(
        router.port,
        "/v1/slots/renew",
        &json!({ "token": [token] }).to_string(),
    )
    .expect("renew");
    assert_eq!(renewed.json()["renewed"], 0);
    assert_eq!(renewed.json()["gone"], json!([token[..8]]));
    // And the slot is claimable again.
    let next = claim(&router, json!({ "client": "next" }));
    assert_eq!(next["view"]["leased"], 1);
}

#[test]
fn leases_do_not_survive_a_model_switch() {
    let (fake, router) = setup();
    let out = claim(&router, json!({ "client": "pane-1" }));
    let token = out["lease"]["token"].as_str().expect("token").to_string();
    assert_eq!(out["lease"]["model"], MAIN);
    // MAIN goes away, FAST takes over: the leases were taken against MAIN, so
    // they must not bill the new model's capacity.
    fake.set_models(vec![card(MAIN, "unloaded"), card(FAST, "loaded")]);
    let view = wait_for_view(router.port, |v: &Value| v["model"] == FAST);
    assert_eq!(view["leased"], 0);
    assert_eq!(view["free"], 3);
    let renewed = http_post(
        router.port,
        "/v1/slots/renew",
        &json!({ "token": [token] }).to_string(),
    )
    .expect("renew");
    assert_eq!(renewed.json()["gone"], json!([token[..8]]));
    let next = claim(&router, json!({ "client": "pane-2" }));
    assert_eq!(next["lease"]["model"], FAST);
}

#[test]
fn a_claim_against_no_resident_model_is_refused_503_not_serving() {
    let (fake, router) = setup();
    fake.set_models(vec![card(MAIN, "unloaded")]);
    let view = wait_for_view(router.port, |v: &Value| v["serving"] == false);
    assert!(view["model"].is_null());
    let r = http_post(
        router.port,
        "/v1/slots/claim",
        &json!({ "client": "pane-1" }).to_string(),
    )
    .expect("claim");
    assert_eq!(r.status, 503);
    assert_eq!(r.json()["error"]["code"], "not_serving");
    assert!(
        r.json()["error"]["message"]
            .as_str()
            .expect("message")
            .contains("no resident chat model")
    );
}
