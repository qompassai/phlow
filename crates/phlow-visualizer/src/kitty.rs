//! Kitty graphics protocol rendering: the shared pixel route for
//! the terminals of record (ghostty AND foot — Owner ruling
//! 2026-12-20; terminal surfaces are built and tested on both, the
//! kitty graphics protocol is the shared pixel route, the half-block
//! renderer in `term` stays as the cell-block fallback).
//!
//! The scene frame's PNG bytes are transmitted and displayed with
//! `a=T,f=100` (PNG payload, direct transmission), base64-chunked at
//! 4096 bytes per APC chunk with the `m` continuation flag, exactly
//! as the protocol specifies. No terminal-specific behaviour is
//! assumed: one stream, both terminals, differences are measured by
//! capture, not hidden by branching.

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 (the protocol's alphabet), no line breaks.
pub fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Encode PNG bytes as a kitty graphics transmit-and-display stream.
pub fn transmit_png(png_bytes: &[u8]) -> String {
    let encoded = base64(png_bytes);
    let mut out = String::new();
    let bytes = encoded.as_bytes();
    let chunks: Vec<&[u8]> = bytes.chunks(4096).collect();
    let total = chunks.len();
    for (i, chunk) in chunks.iter().enumerate() {
        let more = if i + 1 < total { 1 } else { 0 };
        if i == 0 {
            out.push_str(&format!("\x1b_Ga=T,f=100,m={more};"));
        } else {
            out.push_str(&format!("\x1b_Gm={more};"));
        }
        out.push_str(std::str::from_utf8(chunk).expect("base64 is ascii"));
        out.push_str("\x1b\\");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
    }

    #[test]
    fn stream_is_chunked_and_terminated() {
        let png = vec![7u8; 10_000]; // forces multiple chunks once encoded
        let stream = transmit_png(&png);
        assert!(stream.starts_with("\x1b_Ga=T,f=100,m=1;"));
        assert!(stream.ends_with("\x1b\\"));
        assert_eq!(
            stream.matches("\x1b_G").count(),
            stream.matches("m=").count()
        );
    }
}
