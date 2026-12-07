//! Shared test doubles: a one-shot mock chat route and a raw
//! HTTP GET, both std-only over loopback. The mock optionally
//! appends the request bodies it receives to a file (its "route
//! log") and answers with a caller-chosen response body.
//!
//! Each integration-test crate compiles this module separately and
//! uses a different subset of the helpers.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::thread::JoinHandle;

/// Spawn a mock route that serves exactly one chat POST and exits.
/// Returns `(base_url, handle)`. If `sink` is set, the request body
/// is appended to that file before responding.
pub fn mock_route(response_body: String, sink: Option<PathBuf>) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock route");
    let port = listener.local_addr().expect("mock addr").port();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).expect("read request");
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&raw);
            if let Some(at) = text.find("\r\n\r\n") {
                let head = text[..at].to_lowercase();
                let length: usize = head
                    .lines()
                    .find(|l| l.starts_with("content-length:"))
                    .and_then(|l| l.split(':').nth(1))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                if text.len() >= at + 4 + length {
                    if let Some(path) = &sink {
                        let mut file = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)
                            .expect("open sink");
                        writeln!(file, "{}", &text[at + 4..]).expect("write sink");
                    }
                    break;
                }
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        stream
            .write_all(response.as_bytes())
            .expect("write response");
    });
    (format!("http://127.0.0.1:{port}"), handle)
}

/// One raw HTTP/1.1 GET with a chosen User-Agent.
pub fn raw_get(addr: &str, path: &str, user_agent: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect");
    let request = format!(
        "GET {path} HTTP/1.1\r\nhost: {addr}\r\nuser-agent: {user_agent}\r\nconnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).expect("write request");
    let mut out = String::new();
    stream.read_to_string(&mut out).expect("read response");
    out
}

/// A registry minted from a fixed seed — the twin-run baseline.
pub fn fixed_registry() -> phlow_canarytokens::Registry {
    phlow_canarytokens::mint::mint(&[7u8; 32], "rose-local", "http://canary.test", 2)
        .expect("mint fixed registry")
}
