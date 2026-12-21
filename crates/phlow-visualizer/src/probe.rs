//! Startup terminal capability probe.
//!
//! The visualizer has two terminal renderers: the kitty graphics
//! route (true pixels) and the half-block cell route (plain ANSI,
//! works everywhere). Which one a given terminal can actually show
//! is a measured property of that terminal build, not of its name:
//! the 2026-12-20 trials sent one identical kitty stream to both
//! terminals of record and ghostty 1.4 rendered it pixel-exact while
//! foot 1.29 silently consumed it and showed nothing (chunking,
//! payload size and locale each controlled for; see the trial seat's
//! DUAL-TERMINAL.md). So this module never branches on a terminal
//! name or environment variable. It asks the terminal, using the
//! kitty protocol's own query action, and believes the answer:
//!
//! - query:  `ESC _ G i=31,a=q,f=100 ; <base64 of a 1x1 PNG> ESC \`
//!   written to the controlling terminal (`/dev/tty`), raw mode on
//!   so the reply is not line-buffered or echoed;
//! - a reply of `ESC _ G i=31;OK ESC \` within the deadline means
//!   the terminal loaded the probe image: kitty route;
//! - a reply naming the probe id with an error, or no reply at all
//!   within the deadline, means the cell-block route.
//!
//! Bounds: one query, one fixed deadline, raw mode restored on every
//! path (guard + Drop). With no controlling terminal there is
//! nothing to probe and the answer is cell-block with the reason
//! stated — the probe never guesses kitty.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Image id the probe query carries; the reply names it back.
pub const PROBE_IMAGE_ID: u32 = 31;
/// How long the probe waits for the terminal to answer. Local
/// terminals answer in milliseconds; the deadline only bounds the
/// silent case (foot's measured behaviour is to say nothing).
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(750);

/// The renderer the terminal surface will use.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    /// Kitty graphics protocol: true pixels.
    Kitty,
    /// Half-block cells: plain ANSI, the universal fallback.
    CellBlock,
}

impl Route {
    pub fn as_str(&self) -> &'static str {
        match self {
            Route::Kitty => "kitty",
            Route::CellBlock => "cell-block",
        }
    }
}

/// What the probe decided, and why — the reason is always stated so
/// a wrong route is diagnosable from the surface's own output.
#[derive(Clone, Debug)]
pub struct ProbeOutcome {
    pub route: Route,
    pub reason: String,
    /// The terminal's raw reply, when it sent one (lossy UTF-8).
    pub response: Option<String>,
}

/// The kitty graphics query stream for a PNG payload: action `a=q`
/// asks the terminal to load the image and report status without
/// displaying it.
pub fn query_stream(png_bytes: &[u8]) -> String {
    format!(
        "\x1b_Gi={PROBE_IMAGE_ID},a=q,f=100;{}\x1b\\",
        crate::kitty::base64(png_bytes)
    )
}

/// Decide the route from a (possibly partial) reply buffer.
/// Returns `None` while no graphics reply naming the probe id has
/// arrived yet — the caller keeps waiting until the deadline.
pub fn route_for_response(response: &[u8]) -> Option<Route> {
    let text = String::from_utf8_lossy(response);
    if text.contains(&format!("i={PROBE_IMAGE_ID};OK")) {
        Some(Route::Kitty)
    } else if text.contains(&format!("i={PROBE_IMAGE_ID};")) {
        // The terminal answered and refused (an error status names
        // the id but is not OK): it speaks enough of the protocol to
        // say no, so believe the no.
        Some(Route::CellBlock)
    } else {
        None
    }
}

/// RAII raw-mode guard: restores the terminal on every exit path.
struct RawMode;

impl RawMode {
    fn enable() -> Result<RawMode, String> {
        crossterm::terminal::enable_raw_mode().map_err(|e| format!("raw mode: {e}"))?;
        Ok(RawMode)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

/// Probe the controlling terminal and choose the route. Designed to
/// run once at surface startup in a short-lived process: the reader
/// thread is detached and, in the silent case, stays blocked on the
/// terminal until the next byte arrives or the process exits.
pub fn probe_terminal() -> ProbeOutcome {
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut tty = match OpenOptions::new().read(true).write(true).open("/dev/tty") {
        Ok(f) => f,
        Err(e) => {
            return ProbeOutcome {
                route: Route::CellBlock,
                reason: format!("no controlling terminal to probe (/dev/tty: {e})"),
                response: None,
            };
        }
    };
    let _raw = match RawMode::enable() {
        Ok(g) => g,
        Err(e) => {
            return ProbeOutcome {
                route: Route::CellBlock,
                reason: format!("could not take the terminal raw ({e}); not probing"),
                response: None,
            };
        }
    };

    // A 1x1 opaque pixel: the smallest honest image for the query.
    let mut img = crate::sprites::Image::new(1, 1);
    img.set(0, 0, [255, 0, 255, 255]);
    let query = query_stream(&crate::png::encode(&img));
    if let Err(e) = tty.write_all(query.as_bytes()).and_then(|()| tty.flush()) {
        return ProbeOutcome {
            route: Route::CellBlock,
            reason: format!("could not write the probe query ({e})"),
            response: None,
        };
    }

    let mut reader = match tty.try_clone() {
        Ok(f) => f,
        Err(e) => {
            return ProbeOutcome {
                route: Route::CellBlock,
                reason: format!("could not clone the terminal handle ({e})"),
                response: None,
            };
        }
    };
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 512];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    let mut received: Vec<u8> = Vec::new();
    loop {
        if let Some(route) = route_for_response(&received) {
            let response = String::from_utf8_lossy(&received).into_owned();
            let reason = match route {
                Route::Kitty => "terminal answered the kitty query (i=31;OK)",
                Route::CellBlock => "terminal answered the kitty query with an error status",
            };
            return ProbeOutcome {
                route,
                reason: reason.to_owned(),
                response: Some(response),
            };
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match rx.recv_timeout(remaining) {
            Ok(chunk) => received.extend_from_slice(&chunk),
            Err(_) => break,
        }
    }
    ProbeOutcome {
        route: Route::CellBlock,
        reason: format!(
            "no answer to the kitty query within {} ms (measured foot behaviour: the stream is consumed silently)",
            PROBE_TIMEOUT.as_millis()
        ),
        response: if received.is_empty() {
            None
        } else {
            Some(String::from_utf8_lossy(&received).into_owned())
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_stream_is_a_kitty_query() {
        let q = query_stream(&[1, 2, 3]);
        assert!(q.starts_with("\x1b_Gi=31,a=q,f=100;"));
        assert!(q.ends_with("\x1b\\"));
    }

    #[test]
    fn ok_reply_selects_kitty() {
        let reply = b"\x1b_Gi=31;OK\x1b\\";
        assert_eq!(route_for_response(reply), Some(Route::Kitty));
    }

    #[test]
    fn error_reply_selects_cell_block() {
        let reply = b"\x1b_Gi=31;EINVAL:unsupported\x1b\\";
        assert_eq!(route_for_response(reply), Some(Route::CellBlock));
    }

    #[test]
    fn unrelated_input_is_not_an_answer() {
        assert_eq!(route_for_response(b"\x1b[1;2R"), None);
        assert_eq!(route_for_response(b""), None);
        assert_eq!(route_for_response(b"typed by the user"), None);
    }
}
