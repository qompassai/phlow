//! Bounded interactive PTY session management, shaped as MCP tools.
//!
//! Clean-room mechanism build (2026-12-07 intake): the tool shapes were
//! derived by reading the installed `opencode-pty` 0.4.0 package's type
//! declarations on primo; no plugin code was copied. This crate implements
//! the mechanism — a session table of pseudo-terminal child processes,
//! each with a bounded line ring buffer — behind five tool handlers with
//! complete schemas, behaviour annotations, and named refusal codes.
//!
//! Adopted into phlow the same day (proposal P1 of the intake, Owner
//! ruling 2026-12-07): `phlow-mcp` serves the five handlers as the
//! `pty_*` tools, with `pty_spawn` authorised through phlowgard's
//! `decide()` and session ownership enforced at that tool layer. This
//! crate stays mechanism only — it knows no caller identity and no
//! gate; the adopting server owns both.
//!
//! Bounds (Tiger Style: every limit is a named constant):
//! - at most [`SESSIONS_MAX`] live sessions per manager;
//! - each session buffer holds at most [`BUFFER_LINES_MAX`] lines and
//!   [`BUFFER_BYTES_MAX`] bytes (oldest lines evicted first);
//! - writes are capped at [`WRITE_BYTES_MAX`] per call;
//! - reads return at most [`READ_LIMIT_MAX`] lines per call.
//!
//! Deltas from the reference plugin, stated honestly: read-pattern
//! matching is a literal substring (the plugin uses regular expressions),
//! and there is no web UI and no host permission authorizer — spawn
//! gating belongs to the adopting server's gate (in the estate, that is
//! phlowgard's `decide()`), not to this mechanism.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::io::FromRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- bounds

/// Maximum concurrently tracked sessions.
pub const SESSIONS_MAX: usize = 32;
/// Maximum lines retained per session buffer.
pub const BUFFER_LINES_MAX: usize = 4096;
/// Maximum bytes retained per session buffer.
pub const BUFFER_BYTES_MAX: usize = 1 << 20;
/// Maximum bytes accepted by one `pty_write` call.
pub const WRITE_BYTES_MAX: usize = 64 * 1024;
/// Default lines returned by one `pty_read` call.
pub const READ_LIMIT_DEFAULT: usize = 200;
/// Maximum lines returned by one `pty_read` call.
pub const READ_LIMIT_MAX: usize = 2000;
/// Maximum argv entries (excluding argv[0]) per spawn.
pub const ARGS_MAX: usize = 128;
/// Maximum bytes per argv entry.
pub const ARG_BYTES_MAX: usize = 4096;
/// Maximum environment entries per spawn.
pub const ENV_MAX: usize = 64;
/// Maximum characters in a session title.
pub const TITLE_CHARS_MAX: usize = 128;
/// Maximum characters in a session description.
pub const DESCRIPTION_CHARS_MAX: usize = 512;
/// Stack buffer for a slave device path (`/dev/pts/N`); the
/// longest real path is far below this.
pub const PTS_NAME_BYTES_MAX: usize = 128;
/// Default terminal size applied to every spawned PTY.
pub const PTY_ROWS: u16 = 24;
/// Default terminal size applied to every spawned PTY.
pub const PTY_COLS: u16 = 80;

// ---------------------------------------------------------------- errors

/// A named refusal. `code` is stable and machine-checkable; `message`
/// is for humans and is bounded by construction at each raise site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Stable refusal code, e.g. `PTY-SESSION-NOT-FOUND`.
    pub code: &'static str,
    /// Human-readable account of the refusal.
    pub message: String,
}

impl Refusal {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for Refusal {}

/// Result alias for tool handlers.
pub type ToolResult<T> = Result<T, Refusal>;

// ---------------------------------------------------------------- buffer

/// Bounded line ring buffer. Lines are split on `\n`; a trailing partial
/// line is held until its newline arrives or the buffer is read.
#[derive(Debug, Default)]
pub struct RingBuffer {
    lines: std::collections::VecDeque<String>,
    partial: String,
    bytes: usize,
}

impl RingBuffer {
    /// Append raw output bytes (lossy UTF-8; PTY output is a byte stream
    /// and the reference tool surface is text lines).
    pub fn append(&mut self, data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        for ch in text.chars() {
            if ch == '\n' {
                let line = std::mem::take(&mut self.partial);
                let line = line.strip_suffix('\r').unwrap_or(&line).to_owned();
                self.bytes += line.len() + 1;
                self.lines.push_back(line);
            } else {
                self.partial.push(ch);
            }
        }
        while self.lines.len() > BUFFER_LINES_MAX || self.bytes > BUFFER_BYTES_MAX {
            match self.lines.pop_front() {
                Some(evicted) => self.bytes = self.bytes.saturating_sub(evicted.len() + 1),
                None => break,
            }
        }
    }

    /// All retained lines, oldest first, plus the partial line if any.
    pub fn snapshot(&self) -> Vec<String> {
        let mut out: Vec<String> = self.lines.iter().cloned().collect();
        if !self.partial.is_empty() {
            out.push(self.partial.clone());
        }
        out
    }

    /// Number of complete lines retained.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }
}

// ---------------------------------------------------------------- session

/// Lifecycle state of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Child is running.
    Running,
    /// Child exited on its own (or was reaped after exit).
    Exited,
    /// Child was terminated via `pty_kill`.
    Killed,
}

impl Status {
    fn as_str(&self) -> &'static str {
        match self {
            Status::Running => "running",
            Status::Exited => "exited",
            Status::Killed => "killed",
        }
    }
}

/// Public view of one session (what `pty_list` and `pty_spawn` return).
#[derive(Debug, Clone)]
pub struct SessionInfo {
    /// Session id, e.g. `pty-3`.
    pub id: String,
    /// Human title given at spawn.
    pub title: String,
    /// Required human description given at spawn.
    pub description: String,
    /// argv[0] as given.
    pub command: String,
    /// argv[1..] as given.
    pub args: Vec<String>,
    /// Working directory the child was spawned in.
    pub workdir: String,
    /// Current lifecycle state.
    pub status: Status,
    /// Exit code when the child exited normally.
    pub exit_code: Option<i32>,
    /// OS pid of the child.
    pub pid: u32,
    /// Complete lines currently retained in the buffer.
    pub line_count: usize,
    /// True when the session was (or will be) ended by its timeout.
    pub timed_out: bool,
}

struct Session {
    info: Mutex<SessionInfoInner>,
    buffer: Arc<Mutex<RingBuffer>>,
    master: Mutex<std::fs::File>,
    child: Mutex<std::process::Child>,
    started: Instant,
    timeout: Option<Duration>,
    killed: AtomicBool,
}

#[derive(Debug)]
struct SessionInfoInner {
    title: String,
    description: String,
    command: String,
    args: Vec<String>,
    workdir: String,
    status: Status,
    exit_code: Option<i32>,
    pid: u32,
    timed_out: bool,
}

/// Inputs to `pty_spawn`, grouped so the handler signature stays
/// bounded as the contract grows.
#[derive(Debug, Clone, Default)]
pub struct SpawnRequest {
    /// Program to run (argv[0]); must not be empty.
    pub command: String,
    /// Arguments (argv[1..]).
    pub args: Vec<String>,
    /// Working directory; must exist when present.
    pub workdir: Option<String>,
    /// Extra environment entries.
    pub env: Vec<(String, String)>,
    /// Human title; defaults to the command.
    pub title: Option<String>,
    /// Required audit line: what this session is for.
    pub description: String,
    /// Kill the child after this many seconds.
    pub timeout_seconds: Option<u64>,
}

// ---------------------------------------------------------------- manager

/// The session table. One manager per adopting server process.
pub struct Manager {
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
    next_id: AtomicU64,
}

impl Default for Manager {
    fn default() -> Self {
        Self::new()
    }
}

impl Manager {
    /// An empty manager.
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(BTreeMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    fn get(&self, id: &str) -> ToolResult<Arc<Session>> {
        self.sessions
            .lock()
            .expect("session table lock")
            .get(id)
            .cloned()
            .ok_or_else(|| {
                Refusal::new("PTY-SESSION-NOT-FOUND", format!("no session with id {id}"))
            })
    }

    /// `pty_spawn`: start a command on a fresh PTY.
    pub fn spawn(&self, req: &SpawnRequest) -> ToolResult<SessionInfo> {
        let command = req.command.as_str();
        let args: &[String] = &req.args;
        let workdir = req.workdir.as_deref();
        let env: &[(String, String)] = &req.env;
        let title = req.title.as_deref();
        let description = req.description.as_str();
        let timeout_seconds = req.timeout_seconds;
        if command.is_empty() {
            return Err(Refusal::new(
                "PTY-COMMAND-EMPTY",
                "command must not be empty",
            ));
        }
        if args.len() > ARGS_MAX {
            return Err(Refusal::new(
                "PTY-ARGS-OVER-LIMIT",
                format!("args has {} entries; the limit is {ARGS_MAX}", args.len()),
            ));
        }
        for arg in args {
            if arg.len() > ARG_BYTES_MAX {
                return Err(Refusal::new(
                    "PTY-ARGS-OVER-LIMIT",
                    format!("an argument exceeds {ARG_BYTES_MAX} bytes"),
                ));
            }
        }
        if description.is_empty() {
            return Err(Refusal::new(
                "PTY-DESCRIPTION-REQUIRED",
                "description is required (it is the audit line for this session)",
            ));
        }
        if description.chars().count() > DESCRIPTION_CHARS_MAX {
            return Err(Refusal::new(
                "PTY-DESCRIPTION-OVER-LIMIT",
                format!("description exceeds {DESCRIPTION_CHARS_MAX} characters"),
            ));
        }
        let title = title.unwrap_or(command).to_owned();
        if title.chars().count() > TITLE_CHARS_MAX {
            return Err(Refusal::new(
                "PTY-TITLE-OVER-LIMIT",
                format!("title exceeds {TITLE_CHARS_MAX} characters"),
            ));
        }
        if env.len() > ENV_MAX {
            return Err(Refusal::new(
                "PTY-ENV-INVALID",
                format!("env has {} entries; the limit is {ENV_MAX}", env.len()),
            ));
        }
        for (key, value) in env {
            if key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0') {
                return Err(Refusal::new(
                    "PTY-ENV-INVALID",
                    format!("invalid environment entry for key {key:?}"),
                ));
            }
        }
        let workdir_path = match workdir {
            Some(dir) => {
                let path = std::path::PathBuf::from(dir);
                if !path.is_dir() {
                    return Err(Refusal::new(
                        "PTY-WORKDIR-INVALID",
                        format!("workdir {dir} is not an existing directory"),
                    ));
                }
                path
            }
            None => std::env::current_dir()
                .map_err(|e| Refusal::new("PTY-WORKDIR-INVALID", e.to_string()))?,
        };

        {
            let table = self.sessions.lock().expect("session table lock");
            let live = table
                .values()
                .filter(|s| s.info.lock().expect("session lock").status == Status::Running)
                .count();
            if live >= SESSIONS_MAX {
                return Err(Refusal::new(
                    "PTY-SESSIONS-EXHAUSTED",
                    format!("{SESSIONS_MAX} sessions already running"),
                ));
            }
        }

        let (master, slave_path) = open_pty()?;
        let slave = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&slave_path)
            .map_err(|e| Refusal::new("PTY-SPAWN-FAILED", format!("open slave: {e}")))?;
        let slave_out = slave
            .try_clone()
            .map_err(|e| Refusal::new("PTY-SPAWN-FAILED", format!("clone slave: {e}")))?;
        let slave_err = slave
            .try_clone()
            .map_err(|e| Refusal::new("PTY-SPAWN-FAILED", format!("clone slave: {e}")))?;

        let mut cmd = std::process::Command::new(command);
        cmd.args(args)
            .current_dir(&workdir_path)
            .stdin(std::process::Stdio::from(slave))
            .stdout(std::process::Stdio::from(slave_out))
            .stderr(std::process::Stdio::from(slave_err));
        for (key, value) in env {
            cmd.env(key, value);
        }
        // The child must become a session leader with the PTY as its
        // controlling terminal, or job-control programs misbehave.
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(|| {
                if libc_setsid() == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc_tiocsctty(0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .map_err(|e| Refusal::new("PTY-SPAWN-FAILED", format!("spawn {command}: {e}")))?;
        let pid = child.id();

        let id = format!("pty-{}", self.next_id.fetch_add(1, Ordering::SeqCst));
        let buffer = Arc::new(Mutex::new(RingBuffer::default()));
        let session = Arc::new(Session {
            info: Mutex::new(SessionInfoInner {
                title,
                description: description.to_owned(),
                command: command.to_owned(),
                args: args.to_vec(),
                workdir: workdir_path.to_string_lossy().into_owned(),
                status: Status::Running,
                exit_code: None,
                pid,
                timed_out: false,
            }),
            buffer: buffer.clone(),
            master: Mutex::new(master),
            child: Mutex::new(child),
            started: Instant::now(),
            timeout: timeout_seconds.map(Duration::from_secs),
            killed: AtomicBool::new(false),
        });

        // Reader thread: drain the master into the ring buffer until EOF.
        {
            let session = session.clone();
            let mut reader = session
                .master
                .lock()
                .expect("master lock")
                .try_clone()
                .map_err(|e| Refusal::new("PTY-SPAWN-FAILED", format!("clone master: {e}")))?;
            std::thread::spawn(move || {
                let mut chunk = [0u8; 8192];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => session
                            .buffer
                            .lock()
                            .expect("buffer lock")
                            .append(&chunk[..n]),
                        Err(_) => break,
                    }
                }
            });
        }

        // Monitor thread: reap the child; enforce the timeout actively.
        {
            let session = session.clone();
            std::thread::spawn(move || {
                loop {
                    let done = {
                        let mut child = session.child.lock().expect("child lock");
                        match child.try_wait() {
                            Ok(Some(status)) => {
                                let mut info = session.info.lock().expect("session lock");
                                info.exit_code = status.code();
                                info.status = if session.killed.load(Ordering::SeqCst) {
                                    Status::Killed
                                } else {
                                    Status::Exited
                                };
                                true
                            }
                            Ok(None) => false,
                            Err(_) => true,
                        }
                    };
                    if done {
                        break;
                    }
                    if let Some(limit) = session.timeout
                        && session.started.elapsed() > limit
                    {
                        session.info.lock().expect("session lock").timed_out = true;
                        session.killed.store(true, Ordering::SeqCst);
                        let _ = session.child.lock().expect("child lock").kill();
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            });
        }

        let mut info = self.info_of(&session);
        info.id = id.clone();
        self.sessions
            .lock()
            .expect("session table lock")
            .insert(id, session);
        Ok(info)
    }

    fn info_of(&self, session: &Session) -> SessionInfo {
        let inner = session.info.lock().expect("session lock");
        SessionInfo {
            id: String::new(), // filled by callers that know the id
            title: inner.title.clone(),
            description: inner.description.clone(),
            command: inner.command.clone(),
            args: inner.args.clone(),
            workdir: inner.workdir.clone(),
            status: inner.status,
            exit_code: inner.exit_code,
            pid: inner.pid,
            line_count: session.buffer.lock().expect("buffer lock").line_count(),
            timed_out: inner.timed_out,
        }
    }

    /// `pty_write`: send raw input (text or control bytes) to a session.
    pub fn write(&self, id: &str, data: &str) -> ToolResult<()> {
        if data.len() > WRITE_BYTES_MAX {
            return Err(Refusal::new(
                "PTY-DATA-OVER-LIMIT",
                format!("write of {} bytes exceeds {WRITE_BYTES_MAX}", data.len()),
            ));
        }
        let session = self.get(id)?;
        {
            let info = session.info.lock().expect("session lock");
            if info.status != Status::Running {
                return Err(Refusal::new(
                    "PTY-SESSION-NOT-RUNNING",
                    format!("session {id} is {}", info.status.as_str()),
                ));
            }
        }
        let mut master = session.master.lock().expect("master lock");
        master
            .write_all(data.as_bytes())
            .and_then(|_| master.flush())
            .map_err(|e| Refusal::new("PTY-WRITE-FAILED", e.to_string()))
    }

    /// `pty_read`: read buffered output lines, optionally filtered to
    /// lines containing `pattern` as a literal substring.
    pub fn read(
        &self,
        id: &str,
        offset: Option<usize>,
        limit: Option<usize>,
        pattern: Option<&str>,
        ignore_case: bool,
    ) -> ToolResult<ReadResult> {
        let session = self.get(id)?;
        let limit = limit.unwrap_or(READ_LIMIT_DEFAULT).min(READ_LIMIT_MAX);
        let offset = offset.unwrap_or(0);
        let all = session.buffer.lock().expect("buffer lock").snapshot();
        let matched: Vec<String> = match pattern {
            None => all,
            Some(pat) if ignore_case => {
                let needle = pat.to_lowercase();
                all.into_iter()
                    .filter(|line| line.to_lowercase().contains(&needle))
                    .collect()
            }
            Some(pat) => all.into_iter().filter(|line| line.contains(pat)).collect(),
        };
        let total = matched.len();
        let lines: Vec<String> = matched.into_iter().skip(offset).take(limit).collect();
        let has_more = offset + lines.len() < total;
        Ok(ReadResult {
            lines,
            total_lines: total,
            offset,
            has_more,
        })
    }

    /// `pty_list`: every tracked session, oldest first.
    pub fn list(&self) -> Vec<SessionInfo> {
        let table = self.sessions.lock().expect("session table lock");
        table
            .iter()
            .map(|(id, session)| {
                let mut info = self.info_of(session);
                info.id = id.clone();
                info
            })
            .collect()
    }

    /// `pty_kill`: terminate a session. With `cleanup`, the session is
    /// also removed from the table once terminated.
    pub fn kill(&self, id: &str, cleanup: bool) -> ToolResult<SessionInfo> {
        let session = self.get(id)?;
        session.killed.store(true, Ordering::SeqCst);
        {
            let mut child = session.child.lock().expect("child lock");
            let _ = child.kill();
            let _ = child.wait();
        }
        {
            let mut info = session.info.lock().expect("session lock");
            if info.status == Status::Running {
                info.status = Status::Killed;
            }
        }
        let mut info = self.info_of(&session);
        info.id = id.to_owned();
        if cleanup {
            self.sessions.lock().expect("session table lock").remove(id);
        }
        Ok(info)
    }
}

/// Output of `pty_read`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadResult {
    /// The lines returned (at most the requested limit).
    pub lines: Vec<String>,
    /// Total lines matching the filter, before offset/limit.
    pub total_lines: usize,
    /// Offset the read started from.
    pub offset: usize,
    /// True when more matching lines exist past this page.
    pub has_more: bool,
}

// ---------------------------------------------------------------- PTY FFI

// Minimal libc surface, declared directly so the crate stays std-only:
// posix_openpt/grantpt/unlockpt/ptsname are POSIX and live in libc on
// Linux; setsid and the TIOCSCTTY ioctl set the controlling terminal.
mod ffi {
    // Edition 2024: extern blocks are unsafe (the FFI surface is
    // exactly the POSIX calls named here, each wrapped at its call
    // site below).
    unsafe extern "C" {
        pub fn posix_openpt(flags: i32) -> i32;
        pub fn grantpt(fd: i32) -> i32;
        pub fn unlockpt(fd: i32) -> i32;
        pub fn ptsname_r(fd: i32, buf: *mut std::ffi::c_char, buflen: usize) -> i32;
        pub fn setsid() -> i32;
        pub fn ioctl(fd: i32, request: u64, ...) -> i32;
    }
    pub const O_RDWR: i32 = 0o2;
    pub const O_NOCTTY: i32 = 0o400;
    pub const TIOCSCTTY: u64 = 0x540E;
    pub const TIOCSWINSZ: u64 = 0x5414;

    #[repr(C)]
    pub struct Winsize {
        pub ws_row: u16,
        pub ws_col: u16,
        pub ws_xpixel: u16,
        pub ws_ypixel: u16,
    }
}

fn libc_setsid() -> i32 {
    unsafe { ffi::setsid() }
}

fn libc_tiocsctty(fd: i32) -> i32 {
    unsafe { ffi::ioctl(fd, ffi::TIOCSCTTY, 0) }
}

fn open_pty() -> ToolResult<(std::fs::File, String)> {
    let master_fd = unsafe { ffi::posix_openpt(ffi::O_RDWR | ffi::O_NOCTTY) };
    if master_fd < 0 {
        return Err(Refusal::new(
            "PTY-SPAWN-FAILED",
            format!("posix_openpt: {}", std::io::Error::last_os_error()),
        ));
    }
    let master = unsafe { std::fs::File::from_raw_fd(master_fd) };
    if unsafe { ffi::grantpt(master_fd) } != 0 || unsafe { ffi::unlockpt(master_fd) } != 0 {
        return Err(Refusal::new(
            "PTY-SPAWN-FAILED",
            format!("grantpt/unlockpt: {}", std::io::Error::last_os_error()),
        ));
    }
    // ptsname_r, never ptsname: the latter returns a pointer to a
    // process-global static buffer, so concurrent spawns race on
    // it — one spawn can read another's slave path (output lands
    // in the wrong session, TIOCSCTTY refuses a shared terminal,
    // or the path arrives garbled). Found at adoption, on primo:
    // see ADOPTION-P1.md.
    let mut name_buf = [0u8; PTS_NAME_BYTES_MAX];
    let rc = unsafe {
        ffi::ptsname_r(
            master_fd,
            name_buf.as_mut_ptr() as *mut std::ffi::c_char,
            name_buf.len(),
        )
    };
    if rc != 0 {
        return Err(Refusal::new(
            "PTY-SPAWN-FAILED",
            format!("ptsname_r: {}", std::io::Error::last_os_error()),
        ));
    }
    let slave_path = std::ffi::CStr::from_bytes_until_nul(&name_buf)
        .map_err(|_| Refusal::new("PTY-SPAWN-FAILED", "ptsname_r returned no NUL"))?
        .to_string_lossy()
        .into_owned();
    let winsize = ffi::Winsize {
        ws_row: PTY_ROWS,
        ws_col: PTY_COLS,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    unsafe {
        ffi::ioctl(master_fd, ffi::TIOCSWINSZ, &winsize as *const ffi::Winsize);
    }
    Ok((master, slave_path))
}

// ---------------------------------------------------------------- schemas

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// The five tool contracts, as JSON `tools/list` entries: full object
/// input schemas with explicit `properties`, plus behaviour annotations,
/// in the same shape the estate's rmcp servers emit.
pub fn tool_schemas() -> String {
    let spawn = r#"{
      "name": "pty_spawn",
      "description": "Start a command on a fresh pseudo-terminal and track it as a session. The child runs with the PTY as its controlling terminal. Sessions are bounded: at most 32 running, output buffered to 4096 lines / 1 MiB per session.",
      "inputSchema": {
        "type": "object",
        "properties": {
          "command": {"type": "string", "description": "Program to run (argv[0]); must not be empty."},
          "args": {"type": "array", "items": {"type": "string"}, "description": "Arguments (argv[1..]); at most 128, each at most 4096 bytes."},
          "workdir": {"type": "string", "description": "Working directory; must exist. Defaults to the server process directory."},
          "env": {"type": "object", "additionalProperties": {"type": "string"}, "description": "Extra environment entries; at most 64."},
          "title": {"type": "string", "description": "Short human title; defaults to the command. At most 128 characters."},
          "description": {"type": "string", "description": "Required audit line: what this session is for. At most 512 characters."},
          "notify_on_exit": {"type": "boolean", "description": "Accepted for contract compatibility; exit is always visible via pty_list. No effect in this mechanism build."},
          "timeout_seconds": {"type": "integer", "minimum": 1, "description": "Kill the child after this many seconds and mark the session timed_out."}
        },
        "required": ["command", "args", "description"],
        "additionalProperties": false
      },
      "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true}
    }"#;
    let write = r#"{
      "name": "pty_write",
      "description": "Send raw input to a running session: text, newlines, or control bytes (e.g. \"\\u0003\" for Ctrl-C). At most 65536 bytes per call.",
      "inputSchema": {
        "type": "object",
        "properties": {
          "id": {"type": "string", "description": "Session id from pty_spawn."},
          "data": {"type": "string", "description": "Bytes to write to the PTY master."}
        },
        "required": ["id", "data"],
        "additionalProperties": false
      },
      "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true}
    }"#;
    let read = r#"{
      "name": "pty_read",
      "description": "Read buffered output lines from a session, oldest first, with offset/limit paging. pattern filters to lines containing it as a literal substring (not a regular expression in this mechanism build); ignore_case folds case.",
      "inputSchema": {
        "type": "object",
        "properties": {
          "id": {"type": "string", "description": "Session id from pty_spawn."},
          "offset": {"type": "integer", "minimum": 0, "description": "Matching lines to skip. Default 0."},
          "limit": {"type": "integer", "minimum": 1, "maximum": 2000, "description": "Max lines to return. Default 200."},
          "pattern": {"type": "string", "description": "Literal substring filter."},
          "ignore_case": {"type": "boolean", "description": "Case-insensitive pattern match. Default false."}
        },
        "required": ["id"],
        "additionalProperties": false
      },
      "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
    }"#;
    let list = r#"{
      "name": "pty_list",
      "description": "List every tracked session with status, pid, exit code, and buffered line count.",
      "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
      "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
    }"#;
    let kill = r#"{
      "name": "pty_kill",
      "description": "Terminate a session's child process. cleanup=true also removes the session from the table (its buffer is discarded).",
      "inputSchema": {
        "type": "object",
        "properties": {
          "id": {"type": "string", "description": "Session id from pty_spawn."},
          "cleanup": {"type": "boolean", "description": "Remove the session after killing. Default false."}
        },
        "required": ["id"],
        "additionalProperties": false
      },
      "annotations": {"readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": true}
    }"#;
    format!("[\n{spawn},\n{write},\n{read},\n{list},\n{kill}\n]")
}

/// Render one session as a JSON object (the `pty_list` / result shape).
pub fn session_json(info: &SessionInfo) -> String {
    let args: Vec<String> = info
        .args
        .iter()
        .map(|a| format!("\"{}\"", json_escape(a)))
        .collect();
    format!(
        "{{\"id\":\"{}\",\"title\":\"{}\",\"description\":\"{}\",\"command\":\"{}\",\"args\":[{}],\"workdir\":\"{}\",\"status\":\"{}\",\"exit_code\":{},\"pid\":{},\"line_count\":{},\"timed_out\":{}}}",
        json_escape(&info.id),
        json_escape(&info.title),
        json_escape(&info.description),
        json_escape(&info.command),
        args.join(","),
        json_escape(&info.workdir),
        info.status.as_str(),
        info.exit_code
            .map(|c| c.to_string())
            .unwrap_or_else(|| "null".to_owned()),
        info.pid,
        info.line_count,
        info.timed_out,
    )
}
