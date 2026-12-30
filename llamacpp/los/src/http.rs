// A minimal HTTP/1.1 client over std::net::TcpStream. The router is loopback
// (or LAN) plain HTTP, so no TLS, no pooling: one request, one response,
// Connection: close -- except for request_stream, which holds the connection
// open for the router's SSE feed (/models/sse) and hands the live stream to
// the caller. That keeps the binary's dependency list at
// serde + serde_json + ratatui.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: String,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// The response ceiling. What the daemon reads through this client is metadata
/// -- the model list is tens of KiB, metrics and load/unload acks smaller
/// still -- so the cap is generous; it exists only so a router (or anything
/// answering in its place) that sends a body past it cannot grow the daemon's
/// memory without bound. The cap binds DURING the read, the same rule the
/// request path and the SSE feed follow.
const MAX_RESPONSE: usize = 16 * 1024 * 1024;

fn parse_url(url: &str) -> Option<(String, u16, String)> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{}", p)),
        None => (rest, "/".to_string()),
    };
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().ok()?),
        None => (authority.to_string(), 80),
    };
    Some((host, port, path))
}

pub fn request(
    method: &str,
    url: &str,
    body: Option<&str>,
    timeout: Duration,
) -> std::io::Result<Response> {
    request_with_headers(method, url, body, timeout, &[])
}

/// Like [`request`], but sends extra headers. Callers use it to mark their own
/// request so the proxy treats it differently: the namer marks its calls with
/// `X-Los-Namer` so the monitor does not capture them as chats.
pub fn request_with_headers(
    method: &str,
    url: &str,
    body: Option<&str>,
    timeout: Duration,
    extra_headers: &[(&str, &str)],
) -> std::io::Result<Response> {
    let (host, port, path) = parse_url(url).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("bad url: {url}"))
    })?;
    let addr = (host.as_str(), port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AddrNotAvailable,
                format!("cannot resolve {host}"),
            )
        })?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let body = body.unwrap_or("");
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\n"
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    ));
    req.push_str(body);
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    // take() stops at the cap, so a response past it is refused below rather
    // than read whole into memory.
    (&mut stream)
        .take(MAX_RESPONSE as u64 + 1)
        .read_to_end(&mut raw)?;
    if raw.len() > MAX_RESPONSE {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("the response is over the {MAX_RESPONSE} byte cap"),
        ));
    }

    // Split headers from body at the first blank line.
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "malformed http response")
        })?;
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    let payload = &raw[split..];

    let mut status = 0u16;
    let mut headers: Vec<(String, String)> = Vec::new();
    for (i, line) in head.lines().enumerate() {
        if i == 0 {
            // "HTTP/1.1 200 OK"
            let mut it = line.split_whitespace();
            it.next();
            if let Some(code) = it.next() {
                status = code.parse().unwrap_or(0);
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }

    let body = if is_chunked(&headers) {
        decode_chunked(payload)?
    } else {
        String::from_utf8_lossy(payload).into_owned()
    };
    Ok(Response { status, body })
}

/// Open a streaming GET (the router's SSE feed): send the request, wait for the
/// response headers, and hand back the live stream. No read timeout on the
/// stream: an idle SSE connection is normal, and a dead one fails on read. The
/// caller reads frames from the returned BufReader.
pub fn request_stream(
    url: &str,
    accept: &str,
    timeout: Duration,
) -> std::io::Result<BufReader<TcpStream>> {
    let (host, port, path) = parse_url(url).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("bad url: {url}"))
    })?;
    let addr = (host.as_str(), port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AddrNotAvailable,
                format!("cannot resolve {host}"),
            )
        })?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    // The connect and the request headers are bounded; the response stream is not.
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let req = format!("GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: {accept}\r\n\r\n",);
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    // Read the status line and headers, then drop the timeout: everything after
    // this point is the event stream, and silence on it means "no events", not
    // "the connection is dead".
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = reader.read_until(b'\n', &mut line)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed before the response headers",
            ));
        }
        let blank = line == b"\r\n" || line == b"\n";
        head.extend_from_slice(&line);
        if blank {
            break;
        }
        if head.len() > 64 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "response headers too large",
            ));
        }
    }
    let head = String::from_utf8_lossy(&head);
    let mut status = 0u16;
    if let Some(code) = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
    {
        status = code.parse().unwrap_or(0);
    }
    if !(200..300).contains(&status) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "the stream endpoint answered HTTP {status}: {}",
                head.lines().next().unwrap_or("")
            ),
        ));
    }
    // Drop the timeout on the inner stream, keeping this same BufReader: bytes
    // it already buffered past the headers are the start of the event stream,
    // and discarding them would lose the first events.
    reader.get_mut().set_read_timeout(None)?;
    Ok(reader)
}

// ---- the one header vocabulary ---------------------------------------------------

/// HTTP header names are case-insensitive (RFC 9110 §5.1). One lookup for the
/// proxy's request side, its upstream side, and this client, so the three can
/// never drift into different match rules.
pub fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// Chunked framing. transfer-encoding is a list ("chunked", "gzip, chunked")
/// and the token can sit anywhere in it, in any case -- so this is a
/// case-insensitive contains, not an equality check.
pub fn is_chunked(headers: &[(String, String)]) -> bool {
    header(headers, "transfer-encoding")
        .map(|v| v.to_lowercase().contains("chunked"))
        .unwrap_or(false)
}

pub fn content_length(headers: &[(String, String)]) -> Option<usize> {
    header(headers, "content-length").and_then(|v| v.parse().ok())
}

/// Read a chunked transfer body: "<hex-len>\r\n<data>\r\n" ... "0\r\n\r\n".
fn decode_chunked(mut data: &[u8]) -> std::io::Result<String> {
    let mut out = Vec::new();
    // Each round: the CRLF ends the size line, the size says how much data
    // follows; a zero size (or a truncated tail) ends the body.
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let len_line = String::from_utf8_lossy(&data[..pos]).into_owned();
        // Chunk extensions (;...) are not used by llama-server; take the first token.
        let size = usize::from_str_radix(len_line.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad chunk size"))?;
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        // saturating: a size near usize::MAX must not wrap size + 2 into a
        // small number (the check would pass and the slice below panic). A
        // size that cannot fit the buffer is a truncated tail: stop.
        if data.len() < size.saturating_add(2) {
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- parse_url ---------------------------------------------------------

    #[test]
    fn a_url_with_port_and_path_splits_into_its_three_parts() {
        assert_eq!(
            parse_url("http://10.0.0.215:7070/v1/models"),
            Some(("10.0.0.215".to_string(), 7070, "/v1/models".to_string()))
        );
    }

    #[test]
    fn a_bare_host_gets_port_80_and_the_root_path() {
        assert_eq!(
            parse_url("http://host"),
            Some(("host".to_string(), 80, "/".to_string()))
        );
        assert_eq!(
            parse_url("http://host/"),
            Some(("host".to_string(), 80, "/".to_string()))
        );
    }

    #[test]
    fn anything_but_a_plain_http_url_is_refused() {
        assert_eq!(parse_url("https://host"), None); // no TLS, by design
        assert_eq!(parse_url("http://host:notaport"), None);
        assert_eq!(parse_url("ftp://host"), None);
        assert_eq!(parse_url(""), None);
    }

    // ---- decode_chunked ------------------------------------------------------

    #[test]
    fn chunks_concatenate_until_the_zero_size() {
        assert_eq!(
            decode_chunked(b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n").unwrap(),
            "hello world"
        );
    }

    #[test]
    fn a_chunk_extension_is_ignored() {
        assert_eq!(
            decode_chunked(b"5;ext=1\r\nhello\r\n0\r\n\r\n").unwrap(),
            "hello"
        );
    }

    #[test]
    fn a_zero_size_or_a_truncated_tail_ends_the_body() {
        assert_eq!(decode_chunked(b"0\r\n\r\n").unwrap(), "");
        // A size that cannot fit what is left: stop, keep what came before.
        assert_eq!(decode_chunked(b"5\r\nhello\r\n99\r\nab").unwrap(), "hello");
        assert_eq!(decode_chunked(b"5\r\nhel").unwrap(), "");
    }

    #[test]
    fn a_chunk_size_near_usize_max_does_not_wrap_the_fit_check() {
        // saturating_add: a size that wraps size + 2 into a small number
        // would pass the fit check and panic on the slice below it.
        assert_eq!(decode_chunked(b"ffffffffffffffff\r\n").unwrap(), "");
        assert_eq!(decode_chunked(b"fffffffffffffffe\r\n").unwrap(), "");
    }

    #[test]
    fn a_size_that_is_not_hex_is_an_error() {
        assert!(decode_chunked(b"zz\r\nhello\r\n").is_err());
    }

    // ---- the header vocabulary ----------------------------------------------

    #[test]
    fn header_names_are_case_insensitive() {
        let headers = vec![
            ("CoNtEnT-LeNgTh".to_string(), "42".to_string()),
            ("Transfer-Encoding".to_string(), "gzip, chunked".to_string()),
        ];
        assert_eq!(header(&headers, "content-length"), Some("42"));
        assert_eq!(header(&headers, "CONTENT-LENGTH"), Some("42"));
        assert_eq!(header(&headers, "accept"), None);
    }

    #[test]
    fn chunked_matches_the_token_anywhere_in_the_list() {
        let h = |v: &str| vec![("transfer-encoding".to_string(), v.to_string())];
        assert!(is_chunked(&h("chunked")));
        assert!(is_chunked(&h("Chunked")));
        assert!(is_chunked(&h("gzip, chunked")));
        assert!(!is_chunked(&h("gzip")));
        assert!(!is_chunked(&[]));
    }

    #[test]
    fn content_length_parses_or_is_absent() {
        let h = |v: &str| vec![("content-length".to_string(), v.to_string())];
        assert_eq!(content_length(&h("42")), Some(42));
        assert_eq!(content_length(&h("not-a-number")), None);
        assert_eq!(content_length(&[]), None);
    }

    /// The response cap: a body past MAX_RESPONSE is refused, not read whole.
    /// The server streams the body in chunks, so only the client's bounded
    /// buffer (the cap itself) is ever held in memory.
    #[test]
    fn a_response_over_the_cap_is_refused_not_read_whole() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            // Drain the request before answering. Closing a connection with
            // unread received data makes the kernel send RST instead of FIN,
            // and the RST can land on the client mid-read: the client would
            // then see ECONNRESET instead of the response bytes it has not
            // read yet. That race made this test flaky on a loaded runner.
            let mut head = Vec::new();
            let mut buf = [0u8; 256];
            while !head.ends_with(b"\r\n\r\n") {
                match stream.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => head.extend_from_slice(&buf[..n]),
                    Err(_) => break,
                }
            }
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: application/octet-stream\r\n\r\n");
            // Stream past the cap; the client stops reading at the cap and
            // drops the connection, so later writes fail and are ignored.
            let chunk = vec![b'x'; 1024 * 1024];
            let mut sent = 0usize;
            while sent <= MAX_RESPONSE {
                if stream.write_all(&chunk).is_err() {
                    break;
                }
                sent += chunk.len();
            }
            let _ = stream.flush();
        });

        let err = request(
            "GET",
            &format!("http://{addr}/x"),
            None,
            Duration::from_secs(60),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("cap"),
            "expected the cap refusal, got: {err}"
        );
    }
}
