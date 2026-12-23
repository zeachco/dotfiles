//! Plain HTTP/1.1 over `std::net`: the small client the llama.cpp plugin and
//! the namer share. The crate needs no HTTP dependency because these are
//! local servers on one port.
//!
//! Two rules keep the client safe to point at anything:
//!
//! * Only plain http is spoken; there is no TLS.
//! * A response is read up to `MAX_BODY_BYTES` and parsed tolerantly, so a
//!   malformed or truncated answer is an error sentence, never a crash.
//!
//! The whole module is staged: the namer and the agent tails (specs/
//! monitoring.md) are its first callers. The module-level allow marks that
//! staging and comes off with the first caller.
#![allow(dead_code)]

use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Response bodies are read up to this size. `/props` carries a chat template,
/// which stays well below it.
pub(crate) const MAX_BODY_BYTES: usize = 512 * 1024;

// ---------------------------------------------------------------- endpoints

/// `127.0.0.1:7080` or `[::1]:7080` into host (without brackets) and port.
pub(crate) fn split_host_port(endpoint: &str) -> Option<(&str, u16)> {
    let (host, port) = match endpoint.strip_prefix('[') {
        Some(bracketed) => bracketed.split_once("]:")?,
        None => endpoint.rsplit_once(':')?,
    };
    let port = port.parse().ok()?;
    (!host.is_empty()).then_some((host, port))
}

/// Percent-encode a value for a query string: values carry `/`, `:` and
/// spaces, and a raw `/` in the value would be read as a path separator.
pub(crate) fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------- connection

/// Resolve `authority` (`host:port`) and connect, with the two timeouts a
/// caller needs: one for connecting, one for the read and write of the
/// exchange itself.
pub(crate) fn connect(
    authority: &str,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<TcpStream, String> {
    let (host, port) =
        split_host_port(authority).ok_or_else(|| format!("{authority} has no port"))?;
    let address = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {authority}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address for {authority}"))?;
    let stream = TcpStream::connect_timeout(&address, connect_timeout)
        .map_err(|e| format!("{authority}: {e}"))?;
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));
    Ok(stream)
}

/// Read a response to its end, up to `MAX_BODY_BYTES`.
pub(crate) fn read_to_end(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                bytes.extend_from_slice(&buffer[..read]);
                if bytes.len() >= MAX_BODY_BYTES {
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(format!("read: {err}")),
        }
    }
    Ok(bytes)
}

// ------------------------------------------------------------------- parsing

pub(crate) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The body of an HTTP/1.1 response: status checked, headers dropped, chunked
/// framing undone. `None` on a non-2xx answer or a malformed head.
pub(crate) fn response_body(raw: &[u8]) -> Option<Vec<u8>> {
    response_parts(raw).map(|(_, body)| body)
}

/// The head and the body of an HTTP/1.1 response, split and status-checked,
/// chunked framing undone. `None` on a non-2xx answer or a malformed head.
pub(crate) fn response_parts(raw: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let head_end = find(raw, b"\r\n\r\n")?;
    let head = &raw[..head_end];
    let status_line = head.split(|&byte| byte == b'\n').next().unwrap_or_default();
    let status = core::str::from_utf8(status_line)
        .ok()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let body = &raw[head_end + 4..];
    let chunked = head.split(|&byte| byte == b'\n').any(|line| {
        let text = core::str::from_utf8(line).unwrap_or_default();
        let (name, value) = text.split_once(':').unwrap_or_default();
        name.trim().eq_ignore_ascii_case("transfer-encoding") && value.contains("chunked")
    });
    Some((
        head.to_vec(),
        if chunked {
            dechunk(body)
        } else {
            body.to_vec()
        },
    ))
}

/// Undo `Transfer-Encoding: chunked`, which llama.cpp uses for these replies.
/// Framing is byte-oriented, so this runs on bytes and stops as soon as the
/// stream ends or the framing stops looking like framing.
pub(crate) fn dechunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut rest = body;
    while let Some(end) = find(rest, b"\r\n") {
        let line = core::str::from_utf8(&rest[..end]).unwrap_or("");
        let Ok(size) = usize::from_str_radix(line.split(';').next().unwrap_or(line).trim(), 16)
        else {
            break;
        };
        if size == 0 {
            break;
        }
        let start = end + 2;
        let taken = size.min(rest.len().saturating_sub(start));
        out.extend_from_slice(&rest[start..start + taken]);
        rest = rest.get(start + taken + 2..).unwrap_or_default();
        if rest.is_empty() {
            break;
        }
    }
    out
}

/// The first complete JSON value in `text`, ignoring whatever trails it.
/// Tolerant of a body whose tail was cut by `MAX_BODY_BYTES`.
pub(crate) fn json_value(text: &str) -> Option<Value> {
    let bytes = text.as_bytes();
    let start = bytes.iter().position(|&b| b == b'{' || b == b'[')?;
    let mut depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;
    for index in start..bytes.len() {
        let byte = bytes[index];
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
            }
            continue;
        }
        match byte {
            b'"' => quoted = true,
            b'{' | b'[' => depth += 1,
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return serde_json::from_str(&text[start..=index]).ok();
                }
            }
            _ => {}
        }
    }
    None
}

// The write half of the exchange, for callers that build their own request
// line (the plugin GETs, the namer POSTs).
pub(crate) fn write_request(stream: &mut TcpStream, request: &str) -> Result<(), String> {
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("send: {e}"))
}
