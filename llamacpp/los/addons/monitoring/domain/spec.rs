// The domain tests, ported from sniff_llms's src/main_spec.rs (specs/monitoring.md,
// "Testing"). Only the tests that exercise the pure domain modules land here;
// the App-ingest, TUI-render and addon tests come with their own phases.

use super::http::{find, json_value, response_body, url_encode};
use super::rate::{Meter, format_rate};
use super::text::{first_chars, format_duration, human_count, last_chars, middle_elide};
use super::wire::{
    Dir, classify, detect_backend, is_llm_response, looks_like_llm, thread_key_from_body,
    thread_key_from_headers, user_agent_from_headers,
};
use serde_json::json;
use std::time::{Duration, Instant};

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

#[test]
fn elides_the_middle_of_long_chat_ids() {
    assert_eq!(middle_elide("abcdefghijklmnopqrstuv", 11), "abcd...stuv");
    assert_eq!(middle_elide("short", 11), "short");
}

#[test]
fn detects_backend_from_response_markers() {
    assert_eq!(
        detect_backend(&json!({"timings": {"predicted_per_second": 1.0}})),
        Some("llama.cpp")
    );
    assert_eq!(
        detect_backend(
            &json!({"id": "c1", "choices": [], "prompt_eval_count": 10, "eval_count": 5})
        ),
        Some("ollama")
    );
    assert_eq!(
        detect_backend(&json!({"id": "gen-abc123", "choices": []})),
        Some("openrouter")
    );
    assert_eq!(
        detect_backend(&json!({"id": "msg_01abc", "type": "message"})),
        Some("anthropic")
    );
    assert_eq!(
        detect_backend(&json!({"id": "chatcmpl-1", "choices": [], "system_fingerprint": "abc"})),
        None
    );
}

#[test]
fn char_helpers() {
    assert_eq!(first_chars("abcdef", 3), "abc");
    assert_eq!(last_chars("abcdef", 3), "def");
    assert_eq!(last_chars("ab", 5), "ab");
}

#[test]
fn classify_directions_by_http_and_json_shape() {
    assert_eq!(
        classify("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream"),
        Some(Dir::Response)
    );
    assert_eq!(
        classify("POST /v1/chat/completions HTTP/1.1"),
        Some(Dir::Request)
    );
    assert_eq!(
        classify("data: {\"id\":\"c1\",\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}"),
        Some(Dir::Response)
    );
    assert_eq!(
        classify("{\"model\":\"qwen\",\"messages\":[{\"role\":\"user\",\"content\":\"hi\"}]}"),
        Some(Dir::Request)
    );
    assert_eq!(classify("GET /index.html HTTP/1.1"), Some(Dir::Request));
    assert_eq!(classify("garbage that is not llm"), None);
}

#[test]
fn llm_response_requires_id_and_body() {
    assert!(is_llm_response(
        &json!({"id":"c1","choices":[{"delta":{}}]})
    ));
    assert!(is_llm_response(&json!({"id":"c1","choices":[],"usage":{}})));
    assert!(
        !is_llm_response(&json!({"choices":[{"delta":{}}]})),
        "missing id"
    );
    assert!(
        !is_llm_response(&json!({"id":"c1","messages":[]})),
        "missing body"
    );
}

#[test]
fn prefilter_keeps_llm_traffic_only() {
    assert!(looks_like_llm("POST /v1/chat/completions HTTP/1.1"));
    assert!(looks_like_llm("{\"choices\":[],\"id\":\"c1\"}"));
    assert!(looks_like_llm("{\"messages\":[{\"role\":\"user\"}]}"));
    assert!(!looks_like_llm("GET /index.html HTTP/1.1"));
}

#[test]
fn thread_keys_ignore_generic_short_values() {
    assert_eq!(
        thread_key_from_headers(
            "POST /v1/chat/completions HTTP/1.1\r\nx-session-id: abcdefgh\r\n\r\n"
        ),
        Some("thread:abcdefgh".into())
    );
    assert_eq!(
        thread_key_from_headers(
            "POST /v1/chat/completions HTTP/1.1\r\nx-session-id: default\r\n\r\n"
        ),
        None
    );
    assert_eq!(
        thread_key_from_body(&json!({"prompt_cache_key": "short"})),
        None
    );
    assert_eq!(
        thread_key_from_body(&json!({"metadata": {"session_id": "abcdefgh"}})),
        Some("thread:abcdefgh".into())
    );
}

#[test]
fn user_agent_header_is_parsed_from_the_request_block() {
    assert_eq!(
        user_agent_from_headers(
            "POST /v1/chat/completions HTTP/1.1\r\nUser-Agent: pi/1.4.0\r\nHost: x\r\n\r\n"
        ),
        Some("pi/1.4.0".into())
    );
    assert_eq!(
        user_agent_from_headers("POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\n\r\n"),
        None
    );
    assert_eq!(
        user_agent_from_headers("POST /v1/chat/completions HTTP/1.1\r\nUser-Agent:\r\n\r\n"),
        None
    );
}

#[test]
fn formats_durations_compactly() {
    assert_eq!(format_duration(Duration::from_millis(350)), "350ms");
    assert_eq!(format_duration(Duration::from_secs(12)), "12s");
    assert_eq!(format_duration(Duration::from_secs(125)), "2m05s");
}

#[test]
fn meter_averages_its_output_over_the_window() {
    let t0 = Instant::now();
    let mut meter = Meter::new(secs(10));
    meter.sample(0, t0);
    meter.sample(100, t0 + secs(2));
    // 100 tokens over the 2 seconds that have passed.
    assert!((meter.rate(t0 + secs(2)) - 50.0).abs() < 0.01);
    assert_eq!(meter.seen(), 100);
    meter.sample(100, t0 + secs(20));
    // The burst is out of the window now, so the rate reads the recent silence.
    assert!(meter.rate(t0 + secs(20)).abs() < 0.01);
}

#[test]
fn a_chat_closing_does_not_push_the_rate_negative() {
    let t0 = Instant::now();
    let mut meter = Meter::new(secs(10));
    meter.sample(400, t0);
    meter.sample(500, t0 + secs(1));
    // The chat with 400 tokens was closed: the total fell, and that output was
    // already counted while the chat was open.
    meter.sample(100, t0 + secs(2));
    assert_eq!(meter.seen(), 100, "only growth counts, never a fall");
    assert!(meter.rate(t0 + secs(2)) > 0.0);
}

#[test]
fn meter_history_splits_the_window_into_buckets() {
    let t0 = Instant::now();
    let mut meter = Meter::new(secs(10));
    meter.sample(0, t0);
    meter.sample(100, t0 + secs(10));
    let history = meter.history(5, t0 + secs(10));
    assert_eq!(history.len(), 5);
    assert_eq!(history[4], 10.0, "the newest bucket holds the output");
    assert_eq!(history[0], 0.0, "a quiet bucket reads as zero");
}

#[test]
fn formats_token_rates_with_one_decimal_below_a_hundred() {
    assert_eq!(format_rate(0.0), "0.0 tok/s");
    assert_eq!(format_rate(41.73), "41.7 tok/s");
    assert_eq!(format_rate(123.4), "123 tok/s");
}

#[test]
fn writes_large_counts_in_a_short_form() {
    assert_eq!(human_count(4), "4");
    assert_eq!(human_count(131_072), "131k");
    assert_eq!(human_count(1_250_000), "1.2M");
    assert_eq!(human_count(2_000_000), "2M");
}

#[test]
fn url_encodes_model_names() {
    assert_eq!(url_encode("Qwen3.8-Flash-Next"), "Qwen3.8-Flash-Next");
    assert_eq!(url_encode("ggml-org/model:q8"), "ggml-org%2Fmodel%3Aq8");
    assert_eq!(url_encode("two words"), "two%20words");
}

#[test]
fn reads_an_http_body_and_undoes_chunked_framing() {
    let plain = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"a\":1}";
    assert_eq!(response_body(plain).as_deref(), Some(&b"{\"a\":1}"[..]));
    let chunked =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1}\r\n0\r\n\r\n";
    assert_eq!(response_body(chunked).as_deref(), Some(&b"{\"a\":1}"[..]));
    let two_chunks =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\naaa\r\n4\r\nbbbb\r\n0\r\n\r\n";
    assert_eq!(response_body(two_chunks).as_deref(), Some(&b"aaabbbb"[..]));
    assert_eq!(
        response_body(b"HTTP/1.1 400 Bad Request\r\n\r\nnope"),
        None,
        "a refused request is not an answer"
    );
    assert_eq!(response_body(b"not http"), None);
}

#[test]
fn find_reports_the_first_match_position() {
    assert_eq!(find(b"\r\n\r\nbody", b"\r\n\r\n"), Some(0));
    assert_eq!(find(b"ab\r\nab", b"\r\n"), Some(2));
    assert_eq!(find(b"abc", b"abcd"), None, "a longer needle never fits");
}

#[test]
fn json_reads_the_first_value_and_ignores_the_tail() {
    assert_eq!(json_value("{\"a\":1}"), Some(json!({"a": 1})));
    assert_eq!(json_value("{\"a\":1} trailing"), Some(json!({"a": 1})));
    assert_eq!(json_value("[1,2] and more"), Some(json!([1, 2])));
    assert_eq!(
        json_value("cut mid {\"a\":1"),
        None,
        "a half value is not an answer"
    );
    assert_eq!(json_value("no json"), None);
}

#[test]
fn json_reads_a_value_inside_a_string_without_ending_early() {
    assert_eq!(
        json_value("{\"template\":\"a } brace { inside\"}"),
        Some(json!({"template": "a } brace { inside"}))
    );
    assert_eq!(
        json_value("{\"q\":\"say \\\"}\\\"\"}"),
        Some(json!({"q": "say \"}\""}))
    );
}
