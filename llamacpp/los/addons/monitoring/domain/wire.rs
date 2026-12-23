//! Reading the wire: JSON shape detection, the thread identity a client
//! declares, and the HTTP framing rules the capture tee hands over.
//!
//! The direction/shape detection rules are ported from sniff_llms and pinned by
//! the spec suite (domain/spec.rs), but los does not wire them yet: the proxy
//! already knows the direction of every exchange. The per-item
//! `allow(dead_code)` marks that staging and goes away with the first caller.

use super::json::str_field;
use super::text::last_chars;
use serde_json::Value;

#[allow(dead_code)] // staged: spec-pinned, unwired (module header)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dir {
    Request,
    Response,
}

pub(crate) fn is_request(v: &Value) -> bool {
    v.get("messages").is_some_and(Value::is_array) || v.get("prompt").is_some_and(Value::is_string)
}

pub(crate) fn is_llm_response(v: &Value) -> bool {
    v.get("id").is_some_and(|v| v.is_string())
        && (v.get("choices").is_some_and(Value::is_array)
            || v.get("completion").is_some()
            || v.get("prompt").is_some_and(Value::is_array))
}

/// Guess the serving backend from response-only signals. `None` means
/// "plain OpenAI-compatible, no distinguishing marker".
pub(crate) fn detect_backend(v: &Value) -> Option<&'static str> {
    if v.get("timings").is_some() {
        return Some("llama.cpp");
    }
    if v.get("prompt_eval_count").is_some()
        || v.get("eval_count").is_some()
        || v.get("done_reason").is_some()
    {
        return Some("ollama");
    }
    if v.get("provider_name").is_some() {
        return Some("openrouter");
    }
    if let Some(id) = str_field(v, "id") {
        if id.starts_with("gen-") {
            return Some("openrouter");
        }
        if id.starts_with("msg_") {
            return Some("anthropic");
        }
    }
    None
}

/// Cheap pre-filter so all-port capture does not spin up flows for non-LLM HTTP.
#[allow(dead_code)] // staged: spec-pinned, unwired (module header)
pub(crate) fn looks_like_llm(payload: &str) -> bool {
    let p = payload.to_ascii_lowercase();
    p.contains("/completions")
        || p.contains("\"choices\"")
        || p.contains("\"messages\"")
        || p.contains("\"completion\"")
        || p.contains("\"tool_calls\"")
        || p.contains("/systemone")
}

// ------------------------------------------------------- HTTP line reading

/// The HTTP methods a request line can start with.
#[allow(dead_code)] // staged: only the classify chain reads it (module header)
const HTTP_METHODS: [&str; 7] = ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"];

/// The first non-empty line of the payload, trimmed: the request line of a
/// request, or the status line of a response. `None` when every line is empty.
#[allow(dead_code)] // staged: only the classify chain reads it (module header)
fn first_line(payload: &str) -> Option<&str> {
    payload.lines().map(str::trim).find(|line| !line.is_empty())
}

/// The `name: value` lines of a request's header block, up to the empty line
/// that ends the block. Lines without a colon are skipped.
fn header_lines(payload: &str) -> impl Iterator<Item = (&str, &str)> {
    payload
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
}

/// Headers a client uses to declare a stable conversation identity. The value
/// is the same on every request of one thread, unlike response ids.
const THREAD_HEADERS: &[&str] = &[
    "x-session-id",
    "x-session-affinity",
    "session-id",
    "session_id",
    "x-conversation-id",
    "conversation-id",
    "conversation_id",
    "x-thread-id",
    "thread-id",
    "thread_id",
    "x-chat-id",
    "chat-id",
    "chat_id",
];

/// Body fields some clients use for the same purpose.
const THREAD_BODY_FIELDS: &[&str] = &[
    "prompt_cache_key",
    "conversation_id",
    "session_id",
    "thread_id",
];

/// Shorter values are too generic to identify a thread (`1`, `default`) and
/// are ignored, leaving the content heuristics in charge.
const MIN_THREAD_KEY_LEN: usize = 8;

pub(crate) fn thread_key_from_headers(payload: &str) -> Option<String> {
    header_lines(payload).find_map(|(name, value)| {
        let name = name.trim().to_ascii_lowercase();
        if !THREAD_HEADERS.contains(&name.as_str()) {
            return None;
        }
        let value = value.trim();
        // Source-agnostic: a client that switches between a header and a
        // body field mid-thread keeps the same key.
        (value.len() >= MIN_THREAD_KEY_LEN).then(|| format!("thread:{value}"))
    })
}

/// The request's User-Agent, when the header was captured. Identifies the
/// calling client (pi version, other agents) without decoding the body.
pub(crate) fn user_agent_from_headers(payload: &str) -> Option<String> {
    // The first User-Agent header wins, even when its value is empty.
    let (_, value) =
        header_lines(payload).find(|(name, _)| name.trim().eq_ignore_ascii_case("user-agent"))?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub(crate) fn thread_key_from_body(body: &Value) -> Option<String> {
    fn usable(value: &str) -> Option<String> {
        (value.len() >= MIN_THREAD_KEY_LEN).then(|| format!("thread:{value}"))
    }
    for field in THREAD_BODY_FIELDS {
        if let Some(key) = str_field(body, field).and_then(usable) {
            return Some(key);
        }
    }
    let metadata = body.get("metadata")?;
    THREAD_BODY_FIELDS
        .iter()
        .find_map(|field| str_field(metadata, field).and_then(usable))
}

/// First balanced JSON object in `s`, scanning past SSE `data:` prefixes.
/// A second copy of `extract_objects`' scanner, kept separate on purpose: this
/// one reads one object out of a payload that is already complete, while
/// `extract_objects` drains a growing buffer and keeps the incomplete tail for
/// the next packet. One caller each, and the two fail differently.
#[allow(dead_code)] // staged: only classify reads it (module header)
fn first_json(s: &str) -> Option<Value> {
    let start = s.find('{')?;
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for i in start..bytes.len() {
        let b = bytes[i];
        if quoted {
            if escaped {
                escaped = false
            } else if b == b'\\' {
                escaped = true
            } else if b == b'"' {
                quoted = false
            }
        } else {
            match b {
                b'"' => quoted = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return serde_json::from_str(&s[start..=i]).ok();
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Direction from HTTP framing alone: a status line means the packet comes
/// from the server, a request line means it comes from the client. `None`
/// when the first non-empty line is body data.
#[allow(dead_code)] // staged: spec-pinned, unwired (module header)
pub(crate) fn framed_direction(payload: &str) -> Option<Dir> {
    let line = first_line(payload)?;
    if line.starts_with("HTTP/") {
        return Some(Dir::Response); // status line
    }
    let method = line.split_whitespace().next().unwrap_or("");
    HTTP_METHODS.contains(&method).then_some(Dir::Request) // request line
}

/// Decide the direction of a packet from its HTTP framing or JSON shape.
#[allow(dead_code)] // staged: spec-pinned, unwired (module header)
pub(crate) fn classify(payload: &str) -> Option<Dir> {
    if let Some(d) = framed_direction(payload) {
        return Some(d);
    }
    let v = first_json(payload)?;
    if v.get("choices").is_some() || v.get("completion").is_some() {
        Some(Dir::Response)
    } else if v.get("messages").is_some() || v.get("prompt").is_some() {
        Some(Dir::Request)
    } else {
        None
    }
}

// Why hand-rolled: streamed SSE chunks split JSON objects across packet
// boundaries, so serde_json's StreamDeserializer cannot be used incrementally
// here — objects are only complete once brace depth returns to zero inside
// this growing buffer. The tail cap keeps a long non-JSON prefix from growing
// the buffer without bound.
const NON_JSON_TAIL_CHARS: usize = 4096;

pub(crate) fn extract_objects(buffer: &mut String) -> Vec<Value> {
    let mut out = vec![];
    let mut start = None;
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    let mut consumed = 0;
    for (i, b) in buffer.as_bytes().iter().copied().enumerate() {
        if start.is_none() {
            if b == b'{' {
                start = Some(i);
                depth = 1;
            }
            continue;
        }
        if quoted {
            if escaped {
                escaped = false
            } else if b == b'\\' {
                escaped = true
            } else if b == b'"' {
                quoted = false
            };
            continue;
        }
        match b {
            b'"' => quoted = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    if let Ok(v) = serde_json::from_str(&buffer[start.unwrap()..=i]) {
                        out.push(v)
                    }
                    consumed = i + 1;
                    start = None;
                }
            }
            _ => {}
        }
    }
    *buffer = if let Some(i) = start {
        buffer[i..].to_owned()
    } else {
        last_chars(&buffer[consumed..], NON_JSON_TAIL_CHARS)
    };
    out
}
