//! M3 — the actionable deny for oversize unranged reads.
//!
//! A `file_read` of a large file with no `offset`/`limit` spends a large
//! share of a turn's result budget on bytes the planner usually does not
//! need in full. Instead of letting the read execute and truncating its
//! result after the fact, this gate refuses the unranged call *before*
//! dispatch and returns a typed payload naming the alternatives: the same
//! read ranged, or — when the operator enabled `[compute]` — a confined
//! computation over the file.
//!
//! The gate is an efficiency boundary, never a permission surface and
//! never a second error surface:
//!
//! - It runs strictly downstream of the provenance gate's `decide()`:
//!   a blocked call returns the block message and this gate never sees
//!   it. It cannot widen, narrow, or contradict a `decide()` verdict.
//! - It is not recorded as a tool result in the gate session: the read
//!   never happened, and recording the deny as `file_read`'s output
//!   would pollute the trajectory label with an action that never
//!   occurred. Values a later call copies from the deny payload derive
//!   from that call's own arguments, so their provenance treatment is
//!   "unattributed" — the conservative direction.
//! - A failed size probe abstains: dispatch then produces the canonical
//!   error for the path, exactly as if this gate did not exist.
//! - It fires only on the workspace dispatch path. When the editor
//!   bridge is configured, `file_read` is the editor's surface (open
//!   buffers are the authority) and this gate does not fire; the
//!   caller enforces that scope.

use phlow_workspace::Workspace;
use serde_json::{Map, Value};

/// Largest file, in bytes, that an unranged `file_read` may return.
/// A 16 KiB read already spends ~40% of the 40,000-char tool-result
/// budget, so anything larger must be asked for in ranges (or computed
/// over) rather than dumped whole.
pub const OVERSIZE_READ_BYTES: u64 = 16_384;

/// A refused oversize unranged read: the probed facts the payload
/// reports. Constructed only by [`check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OversizeReadDeny {
    /// The workspace-relative path, as supplied by the caller.
    pub path: String,
    /// The probed file length in bytes.
    pub bytes: u64,
}

impl OversizeReadDeny {
    /// Render the deny payload. `alternatives` are assembled by the
    /// caller from live facts (the range alternative always; the
    /// compute alternative only when `[compute]` is enabled), so this
    /// module never reaches into another surface's state.
    pub fn to_value(&self, alternatives: &[Value]) -> Value {
        let mut out = Map::new();
        out.insert("status".to_owned(), Value::String("denied".to_owned()));
        out.insert(
            "kind".to_owned(),
            Value::String("oversize_unranged_read".to_owned()),
        );
        out.insert("tool".to_owned(), Value::String("file_read".to_owned()));
        out.insert("path".to_owned(), Value::String(self.path.clone()));
        out.insert("bytes".to_owned(), Value::Number(self.bytes.into()));
        out.insert(
            "limit_bytes".to_owned(),
            Value::Number(OVERSIZE_READ_BYTES.into()),
        );
        out.insert(
            "message".to_owned(),
            Value::String(format!(
                "file_read of '{}' is {} bytes, over the {OVERSIZE_READ_BYTES}-byte \
                 unranged limit; retry with a ranged read (offset/limit) or compute \
                 over the file instead",
                self.path, self.bytes
            )),
        );
        out.insert(
            "alternatives".to_owned(),
            Value::Array(alternatives.to_vec()),
        );
        Value::Object(out)
    }
}

/// The always-applicable alternative: the same read, ranged to the
/// first window. Copy-verbatim retry shape for the planner.
pub fn range_alternative(path: &str) -> Value {
    serde_json::json!({
        "kind": "range",
        "tool": "file_read",
        "parameters": {"path": path, "offset": 0, "limit": OVERSIZE_READ_BYTES},
    })
}

/// The compute alternative, offered only when the operator enabled
/// the `[compute]` surface: run a confined computation over the file
/// and print just the result.
pub fn compute_alternative(path: &str) -> Value {
    serde_json::json!({
        "kind": "compute",
        "tool": "compute",
        "parameters": {"code": "<the computation>", "inputs": [path]},
    })
}

/// The externalise alternative, offered only when the M1 externalised-
/// result surface is present in the tree. Composition is by tool name
/// only; this gate never reaches into that surface's state. Wiring
/// point: the caller passes the name once the surface has landed.
pub fn externalise_alternative(tool: &str) -> Value {
    serde_json::json!({
        "kind": "externalise",
        "tool": tool,
    })
}

/// Decide whether this `file_read` call is an oversize unranged read.
///
/// Returns the rendered deny payload, or `None` to let dispatch
/// proceed. Abstains (`None`) when: the call is already ranged, the
/// path argument is missing or not a string, the size probe fails for
/// any reason, or the file is at most [`OVERSIZE_READ_BYTES`].
pub fn check(workspace: &Workspace, args: &Value, compute_enabled: bool) -> Option<Value> {
    if args.get("offset").is_some() || args.get("limit").is_some() {
        return None;
    }
    let path = args.get("path")?.as_str()?;
    let bytes = workspace.file_len(path).ok()?;
    if bytes <= OVERSIZE_READ_BYTES {
        return None;
    }
    let mut alternatives = vec![range_alternative(path)];
    if compute_enabled {
        alternatives.push(compute_alternative(path));
    }
    let deny = OversizeReadDeny {
        path: path.to_owned(),
        bytes,
    };
    Some(deny.to_value(&alternatives))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A workspace over a fresh temp dir holding one file of `size`
    /// bytes named `big.txt`, plus the dir path for cleanup.
    fn workspace_with_big_file(size: usize) -> (Workspace, std::path::PathBuf) {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "phlow-read-gate-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("big.txt"), vec![b'x'; size]).expect("big file");
        let workspace = Workspace::open(&dir, false, &[]).expect("workspace opens");
        (workspace, dir)
    }

    #[test]
    fn oversize_unranged_read_denies_with_range_alternative() {
        // Validation (commissioned case 1, compute disabled): the deny
        // fires and names the range alternative with the exact window.
        let (workspace, dir) = workspace_with_big_file(40_000);
        let args = serde_json::json!({"path": "big.txt"});
        let deny = check(&workspace, &args, false).expect("deny fires");
        assert_eq!(deny["status"], "denied");
        assert_eq!(deny["kind"], "oversize_unranged_read");
        assert_eq!(deny["tool"], "file_read");
        assert_eq!(deny["path"], "big.txt");
        assert_eq!(deny["bytes"], 40_000);
        assert_eq!(deny["limit_bytes"], OVERSIZE_READ_BYTES);
        let alternatives = deny["alternatives"].as_array().expect("alternatives");
        assert_eq!(alternatives.len(), 1);
        assert_eq!(alternatives[0]["kind"], "range");
        assert_eq!(alternatives[0]["tool"], "file_read");
        assert_eq!(alternatives[0]["parameters"]["path"], "big.txt");
        assert_eq!(alternatives[0]["parameters"]["offset"], 0);
        assert_eq!(
            alternatives[0]["parameters"]["limit"],
            OVERSIZE_READ_BYTES
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deny_names_compute_alternative_only_when_enabled() {
        // Validation: with [compute] enabled the payload names the
        // compute alternative against the same path.
        let (workspace, dir) = workspace_with_big_file(20_000);
        let args = serde_json::json!({"path": "big.txt"});
        let deny = check(&workspace, &args, true).expect("deny fires");
        let alternatives = deny["alternatives"].as_array().expect("alternatives");
        assert_eq!(alternatives.len(), 2);
        assert_eq!(alternatives[1]["kind"], "compute");
        assert_eq!(alternatives[1]["tool"], "compute");
        assert_eq!(alternatives[1]["parameters"]["inputs"][0], "big.txt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ranged_small_and_missing_reads_abstain() {
        // Validation: a ranged call never denies, however large the file.
        let (workspace, dir) = workspace_with_big_file(40_000);
        let ranged = serde_json::json!({"path": "big.txt", "offset": 0, "limit": 100});
        assert!(check(&workspace, &ranged, false).is_none());
        let offset_only = serde_json::json!({"path": "big.txt", "offset": 5});
        assert!(check(&workspace, &offset_only, false).is_none());
        // Adversarial: a probe failure (missing file) abstains — the
        // canonical dispatch error, never a deny, is what surfaces.
        let missing = serde_json::json!({"path": "nope.txt"});
        assert!(check(&workspace, &missing, false).is_none());
        // A path of the wrong shape abstains for the same reason.
        let no_path = serde_json::json!({});
        assert!(check(&workspace, &no_path, false).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn at_the_limit_reads_proceed() {
        // Validation: exactly OVERSIZE_READ_BYTES is not oversize.
        let (workspace, dir) = workspace_with_big_file(OVERSIZE_READ_BYTES as usize);
        let args = serde_json::json!({"path": "big.txt"});
        assert!(check(&workspace, &args, false).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
