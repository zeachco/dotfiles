// Overflow contract tests for the los daemon's request path (issue #9).
//
// When the resolved local model has every slot busy in llama.cpp, the chat
// request is forwarded to the cloud model openrouter/auto instead of waiting
// in the queue. These tests spawn the real router against the fake upstream
// (reporting the target fully busy) and a fake cloud endpoint, and pin:
//   a) fully busy + key      -> the cloud answers, the upstream sees nothing
//   b) a free slot           -> the local upstream answers, the cloud sees nothing
//   c) no key / overflow=0   -> inert: the local upstream answers
//   d) streaming             -> the cloud's SSE is proxied, model rewritten
//
// The overflow base URL is pointed at the fake cloud via AUTOROUTER_OVERFLOW_URL
// (the model itself stays hardcoded, per the issue). The harness strips any
// caller-side key/base before applying the test env, so "no key" means no key.

use super::harness::*;
use serde_json::json;

/// The env the overflow tests give the router: the fake cloud as base, a dummy
/// key. Plus any extra pairs the test needs.
fn env_with_cloud(cloud: &FakeCloud, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut env = vec![
        (
            "AUTOROUTER_OVERFLOW_URL".to_string(),
            format!("http://127.0.0.1:{}", cloud.port),
        ),
        ("OPENROUTER_API_KEY".to_string(), "test-key".to_string()),
    ];
    for (k, v) in extra {
        env.push((k.to_string(), v.to_string()));
    }
    env
}

/// One resident MAIN (4 slots) reported FULLY BUSY, plus one unloaded model.
/// card() gives loaded models --parallel 4, and the fake upstream serves
/// st.busy at GET /slots, so 4 processing entries make probe_slots see
/// busy >= total.
fn setup(cloud: &FakeCloud, extra: &[(&str, &str)]) -> (Fake, Router) {
    let fake = Fake::start();
    fake.set_models(vec![card(MAIN, "loaded"), card(SMALL, "unloaded")]);
    fake.state.lock().unwrap().busy = (0..4)
        .map(|i| json!({ "id": i, "is_processing": true, "n_prompt_tokens": 0 }))
        .collect();
    let env = env_with_cloud(cloud, extra);
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let router = start_router(fake.port, &pairs);
    (fake, router)
}

/// The same fake upstream with a FREE slot state (default: empty busy list).
fn setup_free(cloud: &FakeCloud, extra: &[(&str, &str)]) -> (Fake, Router) {
    let fake = Fake::start();
    fake.set_models(vec![card(MAIN, "loaded"), card(SMALL, "unloaded")]);
    let env = env_with_cloud(cloud, extra);
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let router = start_router(fake.port, &pairs);
    (fake, router)
}

#[test]
fn a_fully_busy_local_model_overflows_to_the_cloud_model() {
    let cloud = FakeCloud::start();
    let (fake, router) = setup(&cloud, &[]);
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "auto", "messages": [{ "role": "user", "content": "hi" }] }).to_string(),
    )
    .expect("chat");
    assert_eq!(r.status, 200, "daemon output:\n{}", router.output());
    // The cloud answered, not the local upstream.
    assert_eq!(r.json()["model"], "auto", "the alias is rewritten back");
    assert_eq!(
        r.header("x-autorouter-overflow"),
        Some("openrouter/auto"),
        "the overflow is traceable"
    );
    assert!(
        fake.state.lock().unwrap().last_chat.is_none(),
        "the local upstream must not see the request"
    );
    let st = cloud.state.lock().unwrap();
    assert_eq!(st.requests.len(), 1, "the cloud saw one request");
    assert_eq!(
        st.requests[0]["model"], "openrouter/auto",
        "the hardcoded overflow model"
    );
    assert_eq!(
        st.requests[0]["messages"],
        json!([{ "role": "user", "content": "hi" }]),
        "the original body rides along"
    );
    assert_eq!(st.auths[0], "Bearer test-key", "the key is sent");
}

#[test]
fn a_concrete_busy_model_overflows_and_keeps_its_own_name() {
    let cloud = FakeCloud::start();
    let (_fake, router) = setup(&cloud, &[]);
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": MAIN, "messages": [] }).to_string(),
    )
    .expect("chat");
    assert_eq!(r.status, 200, "daemon output:\n{}", router.output());
    // A concrete id is not an alias: the response model stays the id the
    // client asked for, not the cloud's.
    assert_eq!(r.json()["model"], MAIN);
    assert_eq!(r.header("x-autorouter-overflow"), Some("openrouter/auto"));
}

#[test]
fn a_free_local_slot_does_not_overflow() {
    let cloud = FakeCloud::start();
    let (fake, router) = setup_free(&cloud, &[]);
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "auto", "messages": [] }).to_string(),
    )
    .expect("chat");
    assert_eq!(r.status, 200, "daemon output:\n{}", router.output());
    assert_eq!(r.json()["model"], "auto");
    assert_eq!(
        r.header("x-autorouter-overflow"),
        None,
        "no overflow happened"
    );
    // The local upstream answered; the cloud saw nothing.
    assert_eq!(
        fake.state.lock().unwrap().last_chat.as_ref().unwrap()["model"],
        MAIN
    );
    assert!(
        cloud.state.lock().unwrap().requests.is_empty(),
        "the cloud must not see the request"
    );
}

#[test]
fn without_a_key_overflow_is_inert_even_when_fully_busy() {
    let cloud = FakeCloud::start();
    let fake = Fake::start();
    fake.set_models(vec![card(MAIN, "loaded"), card(SMALL, "unloaded")]);
    fake.state.lock().unwrap().busy = (0..4)
        .map(|i| json!({ "id": i, "is_processing": true, "n_prompt_tokens": 0 }))
        .collect();
    // Only the base URL, no key: overflow must stay inert (today's behavior).
    let url = format!("http://127.0.0.1:{}", cloud.port);
    let router = start_router(fake.port, &[("AUTOROUTER_OVERFLOW_URL", url.as_str())]);
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "auto", "messages": [] }).to_string(),
    )
    .expect("chat");
    assert_eq!(r.status, 200, "daemon output:\n{}", router.output());
    assert_eq!(r.json()["model"], "auto");
    assert_eq!(r.header("x-autorouter-overflow"), None);
    assert!(fake.state.lock().unwrap().last_chat.is_some());
    assert!(cloud.state.lock().unwrap().requests.is_empty());
}

#[test]
fn overflow_zero_disables_the_overflow_even_with_a_key() {
    let cloud = FakeCloud::start();
    let (_fake, router) = setup(&cloud, &[("AUTOROUTER_OVERFLOW", "0")]);
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "auto", "messages": [] }).to_string(),
    )
    .expect("chat");
    assert_eq!(r.status, 200, "daemon output:\n{}", router.output());
    assert_eq!(r.header("x-autorouter-overflow"), None);
    assert!(cloud.state.lock().unwrap().requests.is_empty());
}

#[test]
fn a_failing_cloud_falls_back_to_the_local_path() {
    let cloud = FakeCloud::start();
    cloud.state.lock().unwrap().fail = true;
    let (fake, router) = setup(&cloud, &[]);
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "auto", "messages": [] }).to_string(),
    )
    .expect("chat");
    // The cloud answered 500 before any byte reached the client: the local
    // path answers instead (today's behavior).
    assert_eq!(r.status, 200, "daemon output:\n{}", router.output());
    assert_eq!(r.json()["model"], "auto");
    assert_eq!(r.header("x-autorouter-overflow"), None);
    assert!(fake.state.lock().unwrap().last_chat.is_some());
    assert_eq!(cloud.state.lock().unwrap().requests.len(), 1);
}

#[test]
fn a_streaming_request_proxies_the_cloud_sse_with_the_model_rewritten() {
    let cloud = FakeCloud::start();
    let (fake, router) = setup(&cloud, &[]);
    let r = http_post(
        router.port,
        "/v1/chat/completions",
        &json!({ "model": "auto", "stream": true }).to_string(),
    )
    .expect("sse chat");
    assert_eq!(r.status, 200, "daemon output:\n{}", router.output());
    assert!(
        r.header("content-type")
            .unwrap_or("")
            .contains("text/event-stream")
    );
    assert_eq!(r.header("x-autorouter-overflow"), Some("openrouter/auto"));
    let text = &r.body;
    assert_eq!(
        text.matches("\"model\":\"auto\"").count(),
        2,
        "both chunks rewritten to the alias:\n{text}"
    );
    assert!(text.contains("data: [DONE]"), "[DONE] passes through");
    assert!(
        !text.contains("openrouter/auto"),
        "the cloud model never leaks into the stream:\n{text}"
    );
    assert!(fake.state.lock().unwrap().last_chat.is_none());
    let st = cloud.state.lock().unwrap();
    assert_eq!(st.requests[0]["stream"], true);
    assert_eq!(st.auths[0], "Bearer test-key");
}
