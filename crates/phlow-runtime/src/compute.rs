//! M2 — the code-mode pattern: a `compute` tool that runs a small
//! model-authored computation over named workspace inputs and returns
//! only what it prints, instead of dumping the inputs into the
//! context.
//!
//! Execution is confined by the sandbox of record,
//! [`phlow_seccomp::confined_command`] (Landlock, a private mount
//! namespace, and the estate egress filter), following the
//! `phlow-trainlab` executor's established pattern: the operator's
//! `[compute]` section is the acknowledgement of agent-code execution
//! (its `enabled` flag is the trainlab `acknowledge_code_execution`
//! in config form), the interpreter is an operator-configured argv,
//! the program and its named inputs are staged into a fresh per-call
//! directory bound at `/work`, stdout/stderr are drained on threads
//! into capped buffers, and a deadline kills the whole process
//! group. There is no unconfined fallback: off Linux, or wherever
//! confinement cannot be installed, the call fails closed as a tool
//! error.
//!
//! The tool is read-class: the workspace is never writable to it.
//! Inputs are admitted one by one through [`Workspace::read`], so
//! each staged byte passed the workspace's path validation and size
//! cap. Staging is text-oriented (the workspace read is UTF-8-lossy)
//! — a named limit of this surface.

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use phlow_config::ComputeConfig;
use phlow_workspace::Workspace;
use serde_json::{Map, Value};

use crate::error::RuntimeError;

/// Longest submitted program, in bytes. A computation is a small
/// script over staged data, not a source file drop.
pub const CODE_BYTES_MAX: usize = 64 * 1024;
/// Most inputs one call may stage.
pub const INPUTS_MAX: usize = 32;
/// Most bytes one call may stage in total (program + inputs).
pub const STAGED_BYTES_MAX: usize = 4 * 1024 * 1024;
/// The staged program's file name inside `/work`. Cosmetic —
/// interpreters execute by path.
const PROGRAM_NAME: &str = "program.py";

/// Per-process counter making staging directory names unique.
static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A staging directory that removes itself on drop, on every path.
struct StageDir(PathBuf);

impl StageDir {
    fn create() -> Result<StageDir, RuntimeError> {
        let seq = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mut path = std::env::temp_dir();
        path.push(format!("phlow-compute-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&path).map_err(|error| {
            RuntimeError::Invalid(format!("compute: cannot create the staging directory: {error}"))
        })?;
        Ok(StageDir(path))
    }
}

impl Drop for StageDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The `compute` tool's schema. Hand-built: the scalar schema helper
/// cannot express the string-array `inputs` property.
pub fn compute_schema() -> Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": "compute",
            "description": "Run a confined computation over named workspace files and return only what it prints",
            "parameters": {
                "type": "object",
                "properties": {
                    "code": {"type": "string"},
                    "inputs": {"type": "array", "items": {"type": "string"}},
                },
                "required": ["code"],
                "additionalProperties": false,
            },
        },
    })
}

/// Execute one `compute` call. Infrastructure failures (bad
/// arguments, staging, spawn, timeout, confinement unavailable) are
/// `Err`; any completed run — including a nonzero exit, which is the
/// computation's own outcome — is an `Ok` result value.
pub fn run_compute(
    workspace: &Workspace,
    config: &ComputeConfig,
    args: &Value,
) -> Result<Value, RuntimeError> {
    let code = args
        .get("code")
        .and_then(Value::as_str)
        .ok_or_else(|| RuntimeError::Invalid("compute requires a 'code' string".to_owned()))?;
    if code.len() > CODE_BYTES_MAX {
        return Err(RuntimeError::Invalid(format!(
            "compute code is {} bytes, over the {CODE_BYTES_MAX}-byte bound",
            code.len()
        )));
    }
    let inputs = parse_inputs(args)?;
    assert!(
        inputs.len() <= INPUTS_MAX,
        "compute inputs bound slipped past validation"
    );

    // Stage: a fresh directory holding the program plus each named
    // input at its workspace-relative path.
    let stage = StageDir::create()?;
    let mut staged_bytes = code.len();
    std::fs::write(stage.0.join(PROGRAM_NAME), code).map_err(|error| {
        RuntimeError::Invalid(format!("compute: cannot stage the program: {error}"))
    })?;
    for input in &inputs {
        let result = workspace.read(input)?;
        staged_bytes += result.content.len();
        if staged_bytes > STAGED_BYTES_MAX {
            return Err(RuntimeError::Invalid(format!(
                "compute inputs exceed the {STAGED_BYTES_MAX}-byte staging bound"
            )));
        }
        let target = staged_path(&stage.0, input)?;
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|error| {
                RuntimeError::Invalid(format!(
                    "compute: cannot stage input '{input}': {error}"
                ))
            })?;
        }
        std::fs::write(&target, result.content).map_err(|error| {
            RuntimeError::Invalid(format!("compute: cannot stage input '{input}': {error}"))
        })?;
    }

    // Execute under confinement, exactly the trainlab shape.
    let (program, leading) = config
        .interpreter()
        .split_first()
        .expect("an enabled [compute] config names a nonempty interpreter argv");
    let mut command = phlow_seccomp::confined_command(
        Command::new(program),
        phlow_seccomp::RunDirectory::Writable(&stage.0),
    )
    .map_err(|error| {
        RuntimeError::Invalid(format!("compute: confinement is unavailable: {error}"))
    })?;
    command
        .args(leading)
        .arg(PROGRAM_NAME)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group, so the deadline kill takes the whole
        // tree (the phlow-checks pattern), never just the leader.
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|error| {
        RuntimeError::Invalid(format!("compute: cannot spawn the interpreter: {error}"))
    })?;
    let cap = usize::try_from(config.output_bytes_max()).unwrap_or(usize::MAX);
    let stdout = drain_pipe(child.stdout.take(), cap);
    let stderr = drain_pipe(child.stderr.take(), cap);

    let deadline = Duration::from_millis(config.timeout_ms());
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if started.elapsed() >= deadline {
                    kill_process_group(&mut child);
                    let _ = child.wait();
                    let _ = stdout.join();
                    let _ = stderr.join();
                    return Err(RuntimeError::Invalid(format!(
                        "compute exceeded its {} ms deadline; the process group was killed",
                        config.timeout_ms()
                    )));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => {
                return Err(RuntimeError::Invalid(format!(
                    "compute: failed waiting on the child: {error}"
                )));
            }
        }
    };
    let (stdout_bytes, stdout_truncated) = stdout.join().unwrap_or_default();
    let (stderr_bytes, _) = stderr.join().unwrap_or_default();

    let mut out = Map::new();
    out.insert("status".to_owned(), Value::String("ok".to_owned()));
    out.insert(
        "stdout".to_owned(),
        Value::String(String::from_utf8_lossy(&stdout_bytes).into_owned()),
    );
    out.insert(
        "stderr".to_owned(),
        Value::String(String::from_utf8_lossy(&stderr_bytes).into_owned()),
    );
    out.insert(
        "exit_code".to_owned(),
        serde_json::json!(status.code()),
    );
    out.insert(
        "stdout_truncated".to_owned(),
        Value::Bool(stdout_truncated),
    );
    Ok(Value::Object(out))
}

/// Parse and bound the optional `inputs` array: workspace-relative
/// path strings, at most [`INPUTS_MAX`] of them.
fn parse_inputs(args: &Value) -> Result<Vec<String>, RuntimeError> {
    let Some(raw) = args.get("inputs") else {
        return Ok(Vec::new());
    };
    let items = raw.as_array().ok_or_else(|| {
        RuntimeError::Invalid("compute 'inputs' must be an array of path strings".to_owned())
    })?;
    if items.len() > INPUTS_MAX {
        return Err(RuntimeError::Invalid(format!(
            "compute names {} inputs, over the {INPUTS_MAX}-input bound",
            items.len()
        )));
    }
    items
        .iter()
        .map(|item| {
            item.as_str().map(str::to_owned).ok_or_else(|| {
                RuntimeError::Invalid(
                    "compute 'inputs' must be an array of path strings".to_owned(),
                )
            })
        })
        .collect()
}

/// Resolve an input's staged path. The workspace read has already
/// validated the path for the source side; this guards the staging
/// side: every component must be a plain name, so the staged file
/// cannot escape the staging directory.
fn staged_path(stage: &Path, input: &str) -> Result<PathBuf, RuntimeError> {
    let mut target = stage.to_path_buf();
    for component in Path::new(input).components() {
        match component {
            Component::Normal(name) => target.push(name),
            _ => {
                return Err(RuntimeError::Invalid(format!(
                    "compute input '{input}' is not a plain relative path"
                )));
            }
        }
    }
    Ok(target)
}

/// Drain a pipe on a thread into a capped buffer. Excess bytes are
/// read and discarded (a full pipe must never block the child); the
/// returned flag reports that truncation happened.
fn drain_pipe<R: Read + Send + 'static>(
    pipe: Option<R>,
    cap: usize,
) -> std::thread::JoinHandle<(Vec<u8>, bool)> {
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let mut total: usize = 0;
        if let Some(mut pipe) = pipe {
            let mut chunk = [0_u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        total = total.saturating_add(read);
                        if buffer.len() < cap {
                            let keep = (cap - buffer.len()).min(read);
                            buffer.extend_from_slice(&chunk[..keep]);
                        }
                    }
                }
            }
        }
        (buffer, total > cap)
    })
}

/// Kill the compute child's process group (best-effort: an
/// already-reaped group reports ESRCH, which is the outcome we
/// wanted anyway). The child leads its own group (`process_group(0)`
/// at spawn), so this kills the compute tree, never ours.
#[cfg(unix)]
fn kill_process_group(child: &mut std::process::Child) {
    use rustix::process::{Pid, Signal, kill_process_group};
    let pid = i32::try_from(child.id()).ok().and_then(Pid::from_raw);
    if let Some(pid) = pid {
        let _ = kill_process_group(pid, Signal::KILL);
    }
}

/// Non-POSIX fallback: kill just the child; no process groups exist.
/// (Unreachable in practice — confinement is Linux-only, so the
/// spawn already failed closed — but the deadline path stays total.)
#[cfg(not(unix))]
fn kill_process_group(child: &mut std::process::Child) {
    let _ = child.kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An enabled `[compute]` config, built through the real loader
    /// (the validated constructor is crate-private to phlow-config).
    fn test_config(dir: &Path) -> ComputeConfig {
        std::fs::write(
            dir.join("config.toml"),
            "[compute]\nenabled = true\ninterpreter = [\"python3\"]\n",
        )
        .expect("config.toml");
        let config = phlow_config::load_config(&phlow_config::LoadOptions {
            config_path: Some(dir.join("config.toml")),
            workspace: Some(dir.to_path_buf()),
            trusted: false,
            model: None,
        })
        .expect("test config loads");
        config.compute().clone()
    }

    fn workspace_with_file() -> (Workspace, PathBuf) {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "phlow-compute-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("data.txt"), "1 2 3\n").expect("data file");
        let workspace = Workspace::open(&dir, false, &[]).expect("workspace opens");
        (workspace, dir)
    }

    #[test]
    fn argument_bounds_reject_before_any_spawn() {
        // Adversarial: malformed calls fail as tool errors before
        // staging or spawn — no code, oversize code, too many
        // inputs, non-string inputs.
        let (workspace, dir) = workspace_with_file();
        let config = test_config(&dir);
        assert!(run_compute(&workspace, &config, &serde_json::json!({})).is_err());
        let big_code = "x".repeat(CODE_BYTES_MAX + 1);
        assert!(
            run_compute(&workspace, &config, &serde_json::json!({"code": big_code})).is_err()
        );
        let many: Vec<String> = (0..=INPUTS_MAX).map(|i| format!("f{i}.txt")).collect();
        assert!(
            run_compute(
                &workspace,
                &config,
                &serde_json::json!({"code": "pass", "inputs": many})
            )
            .is_err()
        );
        assert!(
            run_compute(
                &workspace,
                &config,
                &serde_json::json!({"code": "pass", "inputs": [42]})
            )
            .is_err()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn escaping_input_paths_are_rejected() {
        // Adversarial: an input that climbs out of the workspace is
        // refused by the workspace read before anything is staged.
        let (workspace, dir) = workspace_with_file();
        let config = test_config(&dir);
        let result = run_compute(
            &workspace,
            &config,
            &serde_json::json!({"code": "pass", "inputs": ["../outside.txt"]}),
        );
        assert!(result.is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
