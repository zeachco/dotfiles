// A minimal HTTP/1.1 client over std::net::TcpStream. The router is loopback
// (or LAN) plain HTTP, so no TLS, no pooling: one request, one response,
// Connection: close -- except for request_stream, which holds the connection
// open for the router's SSE feed (/models/sse) and hands the live stream to
// the caller. That keeps the binary's dependency list at
// serde + serde_json + ratatui.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub struct Response {
    pub status: u16,
    pub body: String,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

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
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: application/json\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    req.push_str(body);
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;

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
    let mut chunked = false;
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
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("transfer-encoding")
            && v.trim().eq_ignore_ascii_case("chunked")
        {
            chunked = true;
        }
    }

    let body = if chunked {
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
