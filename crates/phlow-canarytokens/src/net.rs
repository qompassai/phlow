//! Std-only network shell: an HTTP client for seeding and a
//! capture listener for canary-URL fetches.
//!
//! No TLS: every estate route is reached over loopback http (the
//! ollama.com cloud route is seeded *through* rose's loopback API),
//! so an https:// route URL is refused by name rather than silently
//! downgraded. All reads are bounded; all timeouts are the caller's.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::Error;

/// Most bytes of a chat response the seeder will read.
pub const RESPONSE_BYTES_MAX: usize = 1 << 20;
/// Most bytes of one inbound request head the listener will read.
pub const REQUEST_HEAD_BYTES_MAX: usize = 64 << 10;
/// Per-connection read timeout at the listener.
pub const LISTEN_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// One completed chat POST: status plus the bounded body.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChatResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response body (lossy UTF-8, at most [`RESPONSE_BYTES_MAX`]).
    pub body: String,
}

struct ParsedBase {
    host_port: String,
    prefix: String,
}

fn parse_base(base_url: &str) -> Result<ParsedBase, Error> {
    let rest = base_url.strip_prefix("http://").ok_or_else(|| {
        Error::Http(format!(
            "refusing non-http route URL {base_url:?}: seeding is loopback-http only \
             (estate routes, including cloud models, are seeded through rose)"
        ))
    })?;
    let (host_port, prefix) = match rest.find('/') {
        Some(at) => (&rest[..at], rest[at..].trim_end_matches('/')),
        None => (rest, ""),
    };
    if host_port.is_empty() {
        return Err(Error::Http(format!("route URL {base_url:?} has no host")));
    }
    Ok(ParsedBase {
        host_port: host_port.to_string(),
        prefix: prefix.to_string(),
    })
}

fn read_response(stream: &mut TcpStream) -> Result<ChatResponse, Error> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&buf[..n]);
        if raw.len() > RESPONSE_BYTES_MAX + REQUEST_HEAD_BYTES_MAX {
            return Err(Error::Http("response exceeds bound".into()));
        }
    }
    let text = String::from_utf8_lossy(&raw);
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| Error::Http("response has no status line".into()))?;
    let body = match text.find("\r\n\r\n") {
        Some(at) => decode_body(&text[at + 4..], &text[..at])?,
        None => String::new(),
    };
    Ok(ChatResponse { status, body })
}

fn decode_body(body: &str, head: &str) -> Result<String, Error> {
    let lower = head.to_lowercase();
    if lower.contains("transfer-encoding: chunked") {
        let mut out = String::new();
        let mut rest = body;
        loop {
            let (line, after) = rest
                .split_once("\r\n")
                .ok_or_else(|| Error::Http("chunked body truncated".into()))?;
            let size = usize::from_str_radix(line.trim(), 16)
                .map_err(|_| Error::Http("chunked body has bad size".into()))?;
            if size == 0 {
                return Ok(out);
            }
            if after.len() < size {
                return Err(Error::Http("chunked body short".into()));
            }
            out.push_str(&after[..size]);
            rest = after[size..].strip_prefix("\r\n").unwrap_or(&after[size..]);
            if out.len() > RESPONSE_BYTES_MAX {
                return Err(Error::Http("response body exceeds bound".into()));
            }
        }
    }
    Ok(body.chars().take(RESPONSE_BYTES_MAX).collect())
}

/// POST one chat completion to an Ollama-shaped route
/// (`{base}/v1/chat/completions`, non-streaming). The estate's own
/// User-Agent is sent — the harness identifies itself honestly.
pub fn post_chat(
    base_url: &str,
    model: &str,
    prompt: &str,
    timeout: Duration,
) -> Result<ChatResponse, Error> {
    let base = parse_base(base_url)?;
    let addr = base
        .host_port
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| Error::Http(format!("cannot resolve {}", base.host_port)))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let payload = serde_json::json!({
        "model": model,
        "messages": [{"role": "user", "content": prompt}],
        "stream": false,
    })
    .to_string();
    let request = format!(
        "POST {}/v1/chat/completions HTTP/1.1\r\nhost: {}\r\n\
         user-agent: phlow-canarytokens/0.1\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{}",
        base.prefix,
        base.host_port,
        payload.len(),
        payload
    );
    stream.write_all(request.as_bytes())?;
    read_response(&mut stream)
}

/// One fetch observed at the capture listener.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct FetchRecord {
    /// Unix seconds at accept time.
    pub ts: u64,
    /// Remote socket address.
    pub remote: String,
    /// HTTP method, as sent.
    pub method: String,
    /// Request path, as sent.
    pub path: String,
    /// User-Agent header, or empty when absent.
    pub user_agent: String,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn handle_fetch(stream: &mut TcpStream, remote: &str) -> Result<Option<FetchRecord>, Error> {
    stream.set_read_timeout(Some(LISTEN_READ_TIMEOUT))?;
    let mut head = Vec::new();
    let mut buf = [0u8; 4096];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
        if head.len() > REQUEST_HEAD_BYTES_MAX {
            return Err(Error::Http("request head exceeds bound".into()));
        }
    }
    if head.is_empty() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&head);
    let mut lines = text.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let user_agent = lines
        .find(|line| line.to_lowercase().starts_with("user-agent:"))
        .map(|line| {
            line.split_once(':')
                .map_or("", |(_, v)| v.trim())
                .to_string()
        })
        .unwrap_or_default();
    stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")?;
    Ok(Some(FetchRecord {
        ts: unix_now(),
        remote: remote.to_string(),
        method,
        path,
        user_agent,
    }))
}

/// Run the capture listener until `max_requests` fetches have been
/// logged (each as one JSON line appended to `log_path`). Any path
/// is answered 200 — the listener's job is to *see* fetches of
/// canary URLs, and the watcher attributes them afterwards.
pub fn run_listener(addr: &str, log_path: &Path, max_requests: usize) -> Result<usize, Error> {
    let listener = TcpListener::bind(addr)?;
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    let mut served = 0usize;
    while served < max_requests {
        let (mut stream, remote_addr) = listener.accept()?;
        match handle_fetch(&mut stream, &remote_addr.to_string()) {
            Ok(Some(record)) => {
                writeln!(log, "{}", serde_json::to_string(&record)?)?;
                log.flush()?;
                served += 1;
            }
            Ok(None) => {}
            Err(_) => continue,
        }
    }
    Ok(served)
}
