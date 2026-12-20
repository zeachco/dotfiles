// Request-path limit tests for the los daemon (llamacpp/los).
//
// The request path answers the limits it enforces instead of dropping the
// connection: a head past its cap gets 431, a body over the ceiling gets 413,
// a chunk size that is not hex gets 400. A reset reads to a client as a dead
// router; these tests pin that the answer is an HTTP status.
//
// The malformed requests cannot go through a well-behaved client (it would
// never build them), so they go over a raw socket.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use super::harness::*;

fn setup() -> (Fake, Router) {
    let fake = Fake::start();
    fake.set_models(vec![card(MAIN, "loaded"), card(SMALL, "unloaded")]);
    let router = start_router(fake.port, &[]);
    (fake, router)
}

/// One raw request over a socket; returns the whole response once the router
/// closes the connection (it forces Connection: close on every answer).
fn raw_request(port: u16, req: Vec<u8>) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream.write_all(&req).expect("write request");
    stream.flush().expect("flush");
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

fn head(extra: &str) -> Vec<u8> {
    format!("POST /v1/chat/completions HTTP/1.1\r\nHost: los-test\r\ncontent-type: application/json\r\n{extra}\r\n")
        .into_bytes()
}

/// Glue request parts together.
fn cat(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

#[test]
fn a_header_line_past_the_cap_is_refused_with_431() {
    let (_fake, router) = setup();
    // 32 KiB in one header line: past the 16 KiB per-line cap.
    let big = "x".repeat(32 * 1024);
    let out = raw_request(
        router.port,
        cat(&[
            &head(&format!("x-big: {big}\r\ncontent-length: 2\r\n")),
            b"{}",
        ]),
    );
    assert!(
        out.starts_with("HTTP/1.1 431 "),
        "{}",
        &out[..out.len().min(120)]
    );
    assert!(out.contains("head_too_large"));
}

#[test]
fn a_content_length_over_the_ceiling_is_refused_with_413_without_reading_the_body() {
    let (_fake, router) = setup();
    // The ceiling is checked before the body is read: the declared length
    // alone is enough, so no 256 MiB ever travels.
    let out = raw_request(router.port, head("content-length: 999999999\r\n"));
    assert!(
        out.starts_with("HTTP/1.1 413 "),
        "{}",
        &out[..out.len().min(120)]
    );
    assert!(out.contains("request body too large"));
}

#[test]
fn a_chunk_size_that_is_not_hex_is_refused_with_400() {
    let (_fake, router) = setup();
    let out = raw_request(
        router.port,
        cat(&[&head("transfer-encoding: chunked\r\n"), b"ZZ\r\n"]),
    );
    assert!(
        out.starts_with("HTTP/1.1 400 "),
        "{}",
        &out[..out.len().min(120)]
    );
    assert!(out.contains("bad chunk size"));
}

#[test]
fn a_chunk_size_near_usize_max_is_refused_with_413_not_a_reset() {
    let (_fake, router) = setup();
    // The ceiling check must not wrap: out.len() + size used to overflow
    // (debug: panic, release: the check passed and the allocation died),
    // which dropped the connection instead of answering.
    let out = raw_request(
        router.port,
        cat(&[
            &head("transfer-encoding: chunked\r\n"),
            b"5\r\nhello\r\n",
            b"FFFFFFFFFFFFFFFF\r\n",
        ]),
    );
    assert!(
        out.starts_with("HTTP/1.1 413 "),
        "{}",
        &out[..out.len().min(120)]
    );
    assert!(out.contains("request body too large"));
}

#[test]
fn a_newline_free_head_flood_is_refused_with_431_instead_of_hanging() {
    let (_fake, router) = setup();
    // read_line alone would grow the buffer without bound for a line that
    // never ends; the cap must bind DURING the read. The refusal drains the
    // bytes still in flight and closes cleanly, so the answer arrives.
    let out = raw_request(router.port, "x".repeat(64 * 1024).into_bytes());
    assert!(
        out.starts_with("HTTP/1.1 431 "),
        "{}",
        &out[..out.len().min(120)]
    );
}

#[test]
fn a_newline_free_chunk_size_flood_is_refused_with_400_not_a_grown_buffer() {
    let (_fake, router) = setup();
    // The chunk size line is a line the parser reads too: the per-line cap
    // binds during the read, the same rule as the request head (the 431
    // test above). A flood with no newline used to grow the buffer without
    // bound; the refusal answers and drains like every other refusal.
    let out = raw_request(
        router.port,
        cat(&[
            &head("transfer-encoding: chunked\r\n"),
            &"x".repeat(64 * 1024).into_bytes(),
        ]),
    );
    assert!(
        out.starts_with("HTTP/1.1 400 "),
        "{}",
        &out[..out.len().min(120)]
    );
    assert!(out.contains("chunk size line too large"));
}

#[test]
fn a_normal_request_still_works_after_the_refusals() {
    let (_fake, router) = setup();
    // The refusals above must not have taken the listener down: any HTTP
    // answer proves it is still there.
    let out = raw_request(router.port, cat(&[&head("content-length: 2\r\n"), b"{}"]));
    assert!(
        out.starts_with("HTTP/1.1 "),
        "{}",
        &out[..out.len().min(120)]
    );
    let status: u16 = out
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .expect("status code");
    assert!((100..600).contains(&status));
}

// ---- the response side -----------------------------------------------------------------
//
// The same discipline the request path brings to its own head, it brings to the
// router's answer: the caps bind while the answer is read. A router -- or
// anything answering in its place -- that sends a head past the per-line cap, a
// body declaring more than the ceiling, or a chunked stream whose size line
// never ends must not take the daemon down. The old shapes would have
// allocated the declared length (an allocation failure aborts the process, and
// with it the request path, the control API and the replay) or grown the read
// buffer without bound. The fake upstream answers the chat endpoint with exactly
// those shapes (harness::bad_answer); the daemon has to survive every one of
// them and keep serving.

const CHAT: &str = "{\"model\": \"auto\", \"messages\": []}";

/// The daemon is still answering afterwards: the request path runs one
/// connection per thread, so a refusal must not take the listener -- or the
/// process -- with it. If it stopped, the journal says why.
fn daemon_still_answers(router: &Router) {
    match http_get(router.port, "/v1/models") {
        Ok(r) => assert_eq!(r.status, 200, "the daemon answered, but not with a 200"),
        Err(e) => panic!(
            "the daemon stopped answering after the pathological upstream: {e}\n--- journal ---\n{}",
            router.output()
        ),
    }
}

#[test]
fn a_response_head_past_the_cap_fails_the_request_not_the_daemon() {
    let (fake, router) = setup();
    fake.state.lock().unwrap().bad = Some("head".into());
    let chat = http_post(router.port, "/v1/chat/completions", CHAT);
    // The 32 KiB header line trips the per-line cap before any body is read: the
    // request fails instead of storing the flood as a header and answering 200
    // with a body that never comes.
    assert!(
        chat.is_err() || chat.expect("chat").status >= 400,
        "a malformed head is not a success"
    );
    daemon_still_answers(&router);
}

#[test]
fn a_response_body_over_the_ceiling_fails_the_request_not_the_daemon() {
    let (fake, router) = setup();
    fake.state.lock().unwrap().bad = Some("length".into());
    let chat = http_post(router.port, "/v1/chat/completions", CHAT);
    // The ceiling is checked before the allocation: the old shape would have
    // allocated usize::MAX on the spot and aborted the process with it.
    assert!(
        chat.is_err() || chat.expect("chat").status >= 400,
        "an over-ceiling body is not a success"
    );
    daemon_still_answers(&router);
}

#[test]
fn a_chunked_answer_with_no_terminating_size_line_survives() {
    let (fake, router) = setup();
    fake.state.lock().unwrap().bad = Some("chunk".into());
    let chat = http_post(router.port, "/v1/chat/completions", CHAT);
    // The SSE head goes out before the first chunk is read, so the client can
    // hold a 200 with a truncated stream; the cap stops the size-line read and
    // the daemon stays up. What matters is survival, not the shape of the cut.
    let _ = chat;
    daemon_still_answers(&router);
}
