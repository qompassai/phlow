//! Bloch attention-lease issuance: the export path from phlow's
//! coordination surface to bloch's serve policy.
//!
//! Bloch's `memory_propose` gate verifies an attention lease
//! (policy-as-data: `lease <repo> <holder> <generation>
//! <expires_epoch>` lines in the file bloch's `--leases` names —
//! "the attention board export"). Bloch verifies leases; it does
//! not issue them (its SPEC §9.2 names the board — MATE — as the
//! issuer). This module is that issuer: the `phlow_attention_lease`
//! tool mints one lease for the caller's own authenticated
//! identity, bound to the repo's fencing generation read live
//! from bloch's `tracker_state` at issuance time, with an
//! hours-bounded expiry, and rewrites the export file atomically.
//!
//! Issuance is an explicit act (this tool), never a side effect
//! of a board read, and the holder is always the transport's
//! caller identity — the same anti-spoofing law as
//! `FocusBoard::publish`: identity never comes from the payload,
//! so no caller can mint a lease for another agent.
//!
//! The generation read spawns bloch through [`McpClient`], which
//! owns a private tokio runtime; issuance therefore runs on a
//! dedicated OS thread (see [`LeaseExport::issue`]) so the
//! client's runtime never nests inside the server's.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::client::{McpClient, McpServerConfig};

/// Default lease lifetime when the caller names none: four
/// hours — a work session, not a standing grant.
pub const LEASE_TTL_DEFAULT_SECONDS: i64 = 4 * 3600;
/// Longest lease this issuer will mint: twelve hours. Hours,
/// never days — a lease is a scoped write permit for work in
/// flight, and anything longer belongs to the Owner, not a tool.
pub const LEASE_TTL_MAX_SECONDS: i64 = 12 * 3600;
/// Shortest accepted lease: one minute. Below that the lease is
/// dead before it can be presented.
pub const LEASE_TTL_MIN_SECONDS: i64 = 60;
/// Longest accepted repo / holder token, in bytes (mirrors the
/// attention board's agent-id bound).
pub const LEASE_TOKEN_MAX_BYTES: usize = 128;
/// Wait bound for the `tracker_state` call against bloch.
const TRACKER_STATE_TIMEOUT: Duration = Duration::from_secs(30);

/// The configured lease export: where bloch lives, which repo
/// roots it may be read through, and the export file bloch's
/// serve policy points `--leases` at. Configured by the operator
/// (phlow-cli `serve`, from the environment); with no export
/// configured the tool refuses, exactly as the attention tools
/// refuse an unidentified caller.
#[derive(Debug, Clone)]
pub struct LeaseExport {
    /// The bloch binary (spawned per issuance to read
    /// `tracker_state`).
    bloch_command: PathBuf,
    /// The export file this issuer owns writes to.
    leases_path: PathBuf,
    /// Registered repo roots (the same roots bloch serves).
    roots: Vec<PathBuf>,
}

impl LeaseExport {
    /// Build an export configuration. All validation is at
    /// issuance time (paths are operator configuration; a bad
    /// one fails the tool call, never silently disables it).
    pub fn new(bloch_command: PathBuf, leases_path: PathBuf, roots: Vec<PathBuf>) -> LeaseExport {
        LeaseExport {
            bloch_command,
            leases_path,
            roots,
        }
    }

    /// The export file this configuration writes.
    pub fn leases_path(&self) -> &Path {
        &self.leases_path
    }

    /// Mint a lease for `holder` (the authenticated caller) on
    /// `repo`, expiring `ttl_seconds` from now (default
    /// [`LEASE_TTL_DEFAULT_SECONDS`], bounded by
    /// [`LEASE_TTL_MIN_SECONDS`]..=[`LEASE_TTL_MAX_SECONDS`]).
    ///
    /// Runs the bloch generation read on a dedicated OS thread:
    /// [`McpClient`] builds its own tokio runtime, and the MCP
    /// dispatch that calls this runs inside the server's runtime,
    /// where a nested `block_on` would panic. The thread is
    /// joined before returning, so the call stays synchronous
    /// like every other dispatch in this crate.
    pub fn issue(
        &self,
        holder: &str,
        repo: &str,
        ttl_seconds: Option<i64>,
    ) -> Result<Value, String> {
        validate_token("holder", holder)?;
        validate_token("repo", repo)?;
        let ttl = match ttl_seconds {
            None => LEASE_TTL_DEFAULT_SECONDS,
            Some(ttl) if (LEASE_TTL_MIN_SECONDS..=LEASE_TTL_MAX_SECONDS).contains(&ttl) => ttl,
            Some(ttl) => {
                return Err(format!(
                    "ttl_seconds {ttl} outside the issuable bound \
                     {LEASE_TTL_MIN_SECONDS}..={LEASE_TTL_MAX_SECONDS}"
                ));
            }
        };
        let root = self
            .roots
            .iter()
            .find(|root| repo_name_of(root) == repo)
            .cloned()
            .ok_or_else(|| format!("repo {repo} is not a registered bloch root"))?;
        let export = self.clone();
        let holder = holder.to_owned();
        let repo = repo.to_owned();
        std::thread::scope(|scope| {
            let joined = scope.spawn(move || export.issue_on_thread(&holder, &repo, &root, ttl));
            match joined.join() {
                Ok(result) => result,
                Err(_) => Err("lease issuance thread panicked".to_owned()),
            }
        })
    }

    /// The issuance body, on the dedicated thread (see
    /// [`LeaseExport::issue`]).
    fn issue_on_thread(
        &self,
        holder: &str,
        repo: &str,
        root: &Path,
        ttl_seconds: i64,
    ) -> Result<Value, String> {
        let generation = self.read_generation(root, repo)?;
        let now = now_epoch()?;
        let expires = now + ttl_seconds;
        let line = format!("lease {repo} {holder} {generation} {expires}");
        let existing = match std::fs::read_to_string(&self.leases_path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => {
                return Err(format!(
                    "reading the lease export {}: {err}",
                    self.leases_path.display()
                ));
            }
        };
        let rendered = render_export(&existing, &line, repo, holder, now);
        self.write_atomic(&rendered)?;
        Ok(json!({
            "status": "ok",
            "repo": repo,
            "holder": holder,
            "generation": generation,
            "expires_epoch": expires,
            "ttl_seconds": ttl_seconds,
            "leases_file": self.leases_path.display().to_string(),
        }))
    }

    /// Read the repo's current fencing generation from bloch's
    /// `tracker_state`, spawning bloch over the roots this
    /// issuance covers. A lease is only ever minted against the
    /// generation bloch itself reports at issuance time; if
    /// bloch cannot be read, no lease is written.
    fn read_generation(&self, root: &Path, repo: &str) -> Result<u64, String> {
        let config = McpServerConfig {
            name: "bloch".to_owned(),
            command: self.bloch_command.display().to_string(),
            args: vec![
                "serve".to_owned(),
                "--root".to_owned(),
                root.display().to_string(),
                "--leases".to_owned(),
                self.leases_path.display().to_string(),
            ],
            env: Vec::new(),
        };
        let mut client = McpClient::connect(&config, "phlow-lease-export")
            .map_err(|err| format!("connecting to bloch for tracker_state: {err}"))?;
        let state = client
            .call_tool(
                "tracker_state",
                json!({"repo": repo}),
                TRACKER_STATE_TIMEOUT,
            )
            .map_err(|err| format!("bloch tracker_state for {repo}: {err}"))?;
        state
            .get("generation")
            .and_then(|value| value.as_u64())
            .ok_or_else(|| format!("bloch tracker_state for {repo} carried no generation"))
    }

    /// Replace the export file atomically: write a sibling temp
    /// file, then rename over the target, so a bloch process
    /// reading the file at any moment sees a whole export.
    fn write_atomic(&self, text: &str) -> Result<(), String> {
        if let Some(parent) = self.leases_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "creating the lease export directory {}: {err}",
                    parent.display()
                )
            })?;
        }
        let tmp = self.leases_path.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&tmp, text).map_err(|err| {
            format!("writing the lease export temp file {}: {err}", tmp.display())
        })?;
        std::fs::rename(&tmp, &self.leases_path).map_err(|err| {
            format!(
                "renaming the lease export into place at {}: {err}",
                self.leases_path.display()
            )
        })
    }
}

/// A repo / holder token: non-empty, whitespace-free (the lease
/// line grammar is whitespace-delimited — a token carrying
/// whitespace could smuggle a second statement into the export),
/// and within the byte bound.
fn validate_token(kind: &str, token: &str) -> Result<(), String> {
    if token.is_empty() || token.len() > LEASE_TOKEN_MAX_BYTES || token.chars().any(char::is_whitespace)
    {
        return Err(format!(
            "invalid {kind} token {token:?}: must be 1..={LEASE_TOKEN_MAX_BYTES} bytes of \
             non-whitespace",
        ));
    }
    Ok(())
}

/// The repo name of a root: bloch's own rule (`repo_name_of` in
/// bloch's server — the root's final path component), mirrored
/// so the export names repos exactly as bloch registers them.
fn repo_name_of(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "repo".to_owned())
}

/// Current Unix epoch seconds.
fn now_epoch() -> Result<i64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .map_err(|err| format!("system clock before the epoch: {err}"))
}

/// Render the next export body from the current one: foreign
/// lines (comments, other statements) survive verbatim; lease
/// lines that are expired at `now`, malformed, or superseded by
/// the new (repo, holder) lease are dropped; the new lease line
/// is appended. A fresh export gains the header comment.
fn render_export(existing: &str, new_line: &str, repo: &str, holder: &str, now: i64) -> String {
    let mut out = String::new();
    if existing.trim().is_empty() {
        out.push_str(
            "# bloch attention-lease export — written by phlow's phlow_attention_lease.\n\
             # One lease per line: lease <repo> <holder> <generation> <expires_epoch>.\n\
             # Expired lines are pruned at each issuance; revoke by removing the line.\n",
        );
    }
    for line in existing.lines() {
        let toks: Vec<&str> = line.split_whitespace().collect();
        if toks.len() == 5 && toks[0] == "lease" {
            let (line_repo, line_holder, expires) = (toks[1], toks[2], toks[4]);
            let expired = expires.parse::<i64>().map(|e| e <= now).unwrap_or(true);
            if expired || (line_repo == repo && line_holder == holder) {
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(new_line);
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_export_replaces_same_holder_and_prunes_expired() {
        let existing = "\
# bloch attention-lease export — written by phlow's phlow_attention_lease.
lease repo_a worker-9 3 100
lease repo_a worker-9 3 999999
lease repo_a other 3 999999
lease repo_b worker-9 1 999999
clearance pax all
";
        let rendered = render_export(
            existing,
            "lease repo_a worker-9 4 5000",
            "repo_a",
            "worker-9",
            1000,
        );
        // The expired line (100 <= 1000) and the superseded live
        // line for the same (repo, holder) are gone; other
        // holders, other repos, and foreign lines survive.
        assert_eq!(
            rendered,
            "\
# bloch attention-lease export — written by phlow's phlow_attention_lease.
lease repo_a other 3 999999
lease repo_b worker-9 1 999999
clearance pax all
lease repo_a worker-9 4 5000
"
        );
    }

    #[test]
    fn render_export_seeds_header_on_first_issuance() {
        let rendered = render_export("", "lease r h 1 2000", "r", "h", 1000);
        assert!(rendered.starts_with("# bloch attention-lease export"));
        assert!(rendered.ends_with("lease r h 1 2000\n"));
    }

    #[test]
    fn token_validation_rejects_smuggling() {
        assert!(validate_token("repo", "repo_a").is_ok());
        assert!(validate_token("repo", "").is_err());
        assert!(validate_token("repo", "repo a").is_err());
        // Adversarial: a token carrying a newline + a forged
        // second lease line must never reach the export.
        assert!(validate_token("holder", "x\nlease repo_b x 1 999999").is_err());
        assert!(validate_token("holder", &"x".repeat(LEASE_TOKEN_MAX_BYTES + 1)).is_err());
    }

    #[test]
    fn repo_name_matches_bloch_rule() {
        assert_eq!(repo_name_of(Path::new("/home/x/.GH/Qompass/bloch")), "bloch");
        assert_eq!(repo_name_of(Path::new("/")), "repo");
    }
}
