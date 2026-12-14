//! Time-Skip transactions: the lifecycle and the on-disk manifest.
//!
//! A transaction preserves the original bytes of a set of workspace
//! files *before* an agent edits them, optionally runs the operator's
//! configured check suite over the result, and closes with a human (or
//! driving-agent) decision: **keep** the edits or **restore** the
//! originals. All state lives in the manifest on disk — nothing is held
//! in memory — so a crashed process leaves a fully recoverable open
//! transaction behind.
//!
//! The store is deliberately dumb about version control: it works the
//! same in a tree with no git, a dirty git tree, and a clean one, and
//! never reads or writes git state.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use phlow_checks::CheckRunner;
use phlow_config::FlowConfig;
use phlow_workspace::Workspace;
use serde::{Deserialize, Serialize};

use crate::diff::{looks_like_text, unified_diff};
use crate::error::TimeskipError;
use crate::store::{
    RootDir, create_tx_dir, dir_file_bytes, now_unix_ms, read_store_file, sha256_hex, subdir_names,
    validate_relative_path, write_store_file_atomic,
};
use crate::{
    DIFF_TOTAL_BYTES_MAX, FILE_BYTES_MAX, MANIFEST_BYTES_MAX, RETENTION_MS, STORE_BYTES_MAX,
    STORE_DIR_NAME, TX_FILES_MAX, TX_SCAN_MAX, TX_TOTAL_BYTES_MAX, UNJUDGED_DISCLOSURE,
};

/// Lifecycle state of a transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TxState {
    /// Originals preserved; edits in progress or awaiting a decision.
    Open,
    /// Closed: the edits were accepted.
    Kept,
    /// Closed: the originals were written back.
    Restored,
}

impl TxState {
    /// Wire/display string for this state.
    pub fn as_str(self) -> &'static str {
        match self {
            TxState::Open => "open",
            TxState::Kept => "kept",
            TxState::Restored => "restored",
        }
    }
}

/// Verdict of a recorded check run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    /// At least one required check was configured and all required
    /// checks passed (phlow-checks' `verified`).
    Passed,
    /// The suite ran and verification did not hold.
    Failed,
    /// No checks were configured, so nothing judged the result.
    Unjudged,
}

/// One configured check's recorded outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResultRecord {
    /// Configured check name.
    pub name: String,
    /// phlow-checks status string (`ok`, `failed`, `timeout`, ...).
    pub status: String,
    /// Whether verification required this check to pass.
    pub required: bool,
    /// Process exit code; `None` when no process ran.
    pub returncode: Option<i32>,
    /// Wall-clock duration of the check in milliseconds.
    pub duration_ms: u64,
}

/// A check-suite run recorded into the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckRun {
    /// When the run happened (Unix milliseconds).
    pub ran_unix_ms: u64,
    /// How many checks were configured at run time.
    pub configured: usize,
    /// The run's verdict.
    pub verdict: Verdict,
    /// One record per check that ran.
    pub results: Vec<CheckResultRecord>,
}

/// One preserved file's manifest entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TxEntry {
    /// Workspace-relative path (validated, `/`-separated).
    pub path: String,
    /// Whether the file existed when the transaction began.
    pub existed: bool,
    /// Content address of the preserved original; `None` iff `!existed`.
    pub sha256: Option<String>,
    /// Byte length of the preserved original (0 when `!existed`).
    pub bytes: u64,
    /// Hash of the file's content just before a restore overwrote it;
    /// recorded by `restore` for audit, `None` until then.
    pub pre_restore_sha256: Option<String>,
}

/// The transaction manifest (`tx/<id>/tx.json`). Language-neutral JSON
/// so other estate surfaces can read the same store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Manifest format version (1).
    pub version: u32,
    /// Transaction id (`t` + 16 lowercase hex characters).
    pub id: String,
    /// Lifecycle state.
    pub state: TxState,
    /// Who began the transaction (a label, not an authenticated identity).
    pub actor: String,
    /// Begin time (Unix milliseconds).
    pub created_unix_ms: u64,
    /// Close time (Unix milliseconds); `None` while open.
    pub closed_unix_ms: Option<u64>,
    /// Checks configured when the transaction began (refreshed by
    /// `check`); 0 is what makes a summary disclose an unjudged result.
    pub checks_configured: usize,
    /// Preserved files, sorted by path.
    pub entries: Vec<TxEntry>,
    /// The latest check run, if any.
    pub check_run: Option<CheckRun>,
}

/// The judgment a summary reports for a transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Judgment {
    /// Checks ran and verification held.
    Passed,
    /// Checks ran and verification did not hold.
    Failed,
    /// No checks are configured: the result is unjudged, and the
    /// summary must say so in plain copy.
    Unjudged,
    /// Checks are configured but have not run yet.
    NotRun,
}

/// A read-only summary of one transaction, for status/list surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxSummary {
    /// Transaction id.
    pub id: String,
    /// Lifecycle state.
    pub state: TxState,
    /// Who began the transaction.
    pub actor: String,
    /// Begin time (Unix milliseconds).
    pub created_unix_ms: u64,
    /// Close time (Unix milliseconds); `None` while open.
    pub closed_unix_ms: Option<u64>,
    /// Number of files in the transaction.
    pub files: usize,
    /// Total preserved bytes across all entries.
    pub total_bytes: u64,
    /// The transaction's judgment.
    pub judgment: Judgment,
}

impl TxSummary {
    /// The one-line judgment statement every summary carries. When no
    /// checks are configured this is exactly [`UNJUDGED_DISCLOSURE`] —
    /// an unjudged result is disclosed, never silently passed.
    pub fn judgment_line(&self) -> String {
        match self.judgment {
            Judgment::Passed => "checks passed (all required checks ok)".to_string(),
            Judgment::Failed => "checks failed — the result did not pass verification".to_string(),
            Judgment::Unjudged => UNJUDGED_DISCLOSURE.to_string(),
            Judgment::NotRun => "checks configured — not yet run".to_string(),
        }
    }
}

/// Outcome of a store garbage-collection pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcReport {
    /// Closed transactions evicted (retention or byte cap).
    pub evicted: Vec<String>,
    /// Incomplete transaction directories removed (aborted begins).
    pub incomplete_removed: usize,
    /// Unreferenced blobs swept after eviction.
    pub blobs_swept: usize,
    /// Approximate bytes freed (evicted manifests + swept blobs).
    pub bytes_freed: u64,
    /// Open transactions left untouched, always.
    pub open_untouched: usize,
}

/// The Time-Skip store bound to one workspace root.
pub struct Timeskip {
    root: PathBuf,
    store: PathBuf,
}

impl Timeskip {
    /// Open (creating if needed) the store for `workspace_root`.
    ///
    /// The root must be an existing directory; it is canonicalized and
    /// pinned for every later operation. The store lives at
    /// `<root>/.phlow-timeskip/` with `blobs/`, `tx/`, and `tmp/`
    /// subdirectories.
    pub fn open(workspace_root: &Path) -> Result<Timeskip, TimeskipError> {
        let root = workspace_root.canonicalize()?;
        if !root.is_dir() {
            return Err(TimeskipError::InvalidPath(format!(
                "{} is not a directory",
                root.display()
            )));
        }
        let store = root.join(STORE_DIR_NAME);
        for sub in ["blobs", "tx", "tmp"] {
            std::fs::create_dir_all(store.join(sub))?;
        }
        Ok(Timeskip { root, store })
    }

    /// The canonical workspace root this store serves.
    pub fn workspace_root(&self) -> &Path {
        &self.root
    }

    /// The store directory (`<root>/.phlow-timeskip`).
    pub fn store_root(&self) -> &Path {
        &self.store
    }

    /// Begin a transaction: preserve the current bytes of `files`
    /// (workspace-relative paths) before any edit happens.
    ///
    /// Refuses when another open transaction already covers any of the
    /// paths, when a path is a symlink or escapes validation, and when
    /// the file-count or byte caps would be exceeded. A file that does
    /// not exist is recorded as absent; restoring the transaction then
    /// removes whatever the edit created at that path.
    pub fn begin(
        &self,
        files: &[&str],
        actor: &str,
        checks_configured: usize,
    ) -> Result<TxSummary, TimeskipError> {
        if files.len() > TX_FILES_MAX {
            return Err(TimeskipError::TooManyFiles {
                limit: TX_FILES_MAX,
            });
        }
        let mut paths: Vec<Vec<String>> = Vec::with_capacity(files.len());
        let mut seen = BTreeSet::new();
        for file in files {
            let components = validate_relative_path(file)?;
            if seen.insert(components.join("/")) {
                paths.push(components);
            }
        }
        self.assert_no_open_overlap(&paths)?;
        let root_dir = RootDir::open(&self.root)?;
        let mut entries = Vec::with_capacity(paths.len());
        let mut total_bytes = 0u64;
        for components in &paths {
            let path = components.join("/");
            match root_dir.read_file(components)? {
                Some(bytes) => {
                    total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                    if total_bytes > TX_TOTAL_BYTES_MAX {
                        return Err(TimeskipError::TotalTooLarge {
                            limit_bytes: TX_TOTAL_BYTES_MAX,
                        });
                    }
                    let sha256 = sha256_hex(&bytes);
                    self.put_blob(&sha256, &bytes)?;
                    entries.push(TxEntry {
                        path,
                        existed: true,
                        sha256: Some(sha256),
                        bytes: bytes.len() as u64,
                        pre_restore_sha256: None,
                    });
                }
                None => entries.push(TxEntry {
                    path,
                    existed: false,
                    sha256: None,
                    bytes: 0,
                    pre_restore_sha256: None,
                }),
            }
        }
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let created_unix_ms = now_unix_ms()?;
        let manifest = Manifest {
            version: 1,
            id: self.fresh_id(created_unix_ms)?,
            state: TxState::Open,
            actor: actor.to_string(),
            created_unix_ms,
            closed_unix_ms: None,
            checks_configured,
            entries,
            check_run: None,
        };
        create_tx_dir(&self.store.join("tx"), &manifest.id)?;
        self.save_manifest(&manifest)?;
        Ok(summary_of(&manifest))
    }

    /// Summary of one transaction.
    pub fn status(&self, id: &str) -> Result<TxSummary, TimeskipError> {
        Ok(summary_of(&self.load_manifest(id)?))
    }

    /// The full manifest of one transaction.
    pub fn manifest(&self, id: &str) -> Result<Manifest, TimeskipError> {
        self.load_manifest(id)
    }

    /// Summaries of every transaction in the store, oldest first.
    /// Directories without a manifest are aborted begins and are
    /// skipped here (gc removes them).
    pub fn list(&self) -> Result<Vec<TxSummary>, TimeskipError> {
        let mut summaries = Vec::new();
        for id in self.tx_ids()? {
            if self.manifest_path(&id).exists() {
                summaries.push(summary_of(&self.load_manifest(&id)?));
            }
        }
        summaries.sort_by_key(|summary| summary.created_unix_ms);
        Ok(summaries)
    }

    /// Unified compare view: preserved original vs current content for
    /// every changed file in the transaction. Binary files are
    /// reported by size and hash, never dumped. Total output is
    /// bounded by [`DIFF_TOTAL_BYTES_MAX`].
    pub fn diff(&self, id: &str) -> Result<String, TimeskipError> {
        let manifest = self.load_manifest(id)?;
        let root_dir = RootDir::open(&self.root)?;
        let mut out = String::new();
        for entry in &manifest.entries {
            let section = self.diff_entry(&root_dir, entry)?;
            if out.len() + section.len() > DIFF_TOTAL_BYTES_MAX {
                out.push_str("... compare output truncated ...\n");
                break;
            }
            out.push_str(&section);
        }
        Ok(out)
    }

    /// Run the operator's configured check suite over the workspace and
    /// record the run into the manifest.
    ///
    /// The suite is phlow's `[checks]` config, executed by phlow-checks
    /// with its own trust, pinning, and timeout discipline. With no
    /// checks configured nothing runs and the recorded verdict is
    /// [`Verdict::Unjudged`] — the summary discloses that in plain copy.
    pub fn check(
        &self,
        id: &str,
        workspace: &Workspace,
        config: &FlowConfig,
    ) -> Result<TxSummary, TimeskipError> {
        let mut manifest = self.load_manifest(id)?;
        if manifest.state != TxState::Open {
            return Err(TimeskipError::AlreadyClosed(id.to_string()));
        }
        let configured = config.checks().len();
        manifest.checks_configured = configured;
        let run = if configured == 0 {
            CheckRun {
                ran_unix_ms: now_unix_ms()?,
                configured: 0,
                verdict: Verdict::Unjudged,
                results: Vec::new(),
            }
        } else {
            let runner = CheckRunner::from_config(workspace, config);
            let report = runner.run_all(None);
            let results = report
                .checks
                .iter()
                .map(|check| CheckResultRecord {
                    name: check.name.clone(),
                    status: check.status.as_str().to_string(),
                    required: check.required,
                    returncode: check.returncode,
                    duration_ms: check.duration_ms,
                })
                .collect();
            CheckRun {
                ran_unix_ms: now_unix_ms()?,
                configured,
                verdict: if report.verified {
                    Verdict::Passed
                } else {
                    Verdict::Failed
                },
                results,
            }
        };
        manifest.check_run = Some(run);
        self.save_manifest(&manifest)?;
        Ok(summary_of(&manifest))
    }

    /// Close the transaction, keeping the edits. Always the caller's
    /// decision: a failed or unjudged check run does not block keep —
    /// the summary states the judgment either way.
    pub fn keep(&self, id: &str) -> Result<TxSummary, TimeskipError> {
        self.close(id, TxState::Kept)
    }

    /// Close the transaction, restoring every preserved original.
    ///
    /// All blobs are hash-verified *before* anything is written: a
    /// missing or corrupt original aborts the restore with the tree
    /// untouched. Writes are atomic per file, so a crash mid-restore
    /// leaves each file at either its edited or its original bytes,
    /// and re-running restore converges (it is idempotent).
    pub fn restore(&self, id: &str) -> Result<TxSummary, TimeskipError> {
        let mut manifest = self.load_manifest(id)?;
        if manifest.state != TxState::Open {
            return Err(TimeskipError::AlreadyClosed(id.to_string()));
        }
        // Phase 1: load and verify every original before any write.
        let mut originals: Vec<Option<Vec<u8>>> = Vec::with_capacity(manifest.entries.len());
        for entry in &manifest.entries {
            match (&entry.sha256, entry.existed) {
                (Some(sha256), true) => {
                    let bytes = self.read_blob(sha256)?;
                    if sha256_hex(&bytes) != *sha256 {
                        return Err(TimeskipError::BlobCorrupt {
                            sha256: sha256.clone(),
                        });
                    }
                    originals.push(Some(bytes));
                }
                _ => originals.push(None),
            }
        }
        // Phase 2: write back, recording what each write replaced.
        let root_dir = RootDir::open(&self.root)?;
        for (entry, original) in manifest.entries.iter_mut().zip(originals.iter()) {
            let components = validate_relative_path(&entry.path)?;
            let current = root_dir.read_file(&components)?;
            entry.pre_restore_sha256 = current.as_ref().map(|bytes| sha256_hex(bytes));
            match original {
                Some(bytes) => root_dir.write_file_atomic(&components, bytes)?,
                None => root_dir.remove_file(&components)?,
            }
        }
        manifest.state = TxState::Restored;
        manifest.closed_unix_ms = Some(now_unix_ms()?);
        self.save_manifest(&manifest)?;
        Ok(summary_of(&manifest))
    }

    /// Garbage-collect the store under the stated retention rule:
    ///
    /// - a **closed** transaction is evicted once it has been closed
    ///   for [`RETENTION_MS`] (30 days), or — oldest-closed first —
    ///   while the store exceeds [`STORE_BYTES_MAX`];
    /// - an **open** transaction is never evicted;
    /// - directories without a manifest (aborted begins) are removed;
    /// - blobs no surviving manifest references are swept.
    pub fn gc(&self, now: u64) -> Result<GcReport, TimeskipError> {
        let mut report = GcReport {
            evicted: Vec::new(),
            incomplete_removed: 0,
            blobs_swept: 0,
            bytes_freed: 0,
            open_untouched: 0,
        };
        let mut surviving: Vec<Manifest> = Vec::new();
        for id in self.tx_ids()? {
            if !self.manifest_path(&id).exists() {
                std::fs::remove_dir_all(self.store.join("tx").join(&id))?;
                report.incomplete_removed += 1;
                continue;
            }
            let manifest = self.load_manifest(&id)?;
            if manifest.state == TxState::Open {
                report.open_untouched += 1;
            }
            surviving.push(manifest);
        }
        let retention_cutoff = now.saturating_sub(RETENTION_MS);
        let mut closed: Vec<&Manifest> = surviving
            .iter()
            .filter(|manifest| manifest.state != TxState::Open)
            .collect();
        closed.sort_by_key(|manifest| manifest.closed_unix_ms.unwrap_or(0));
        let mut evict: BTreeSet<String> = BTreeSet::new();
        for manifest in &closed {
            if manifest.closed_unix_ms.unwrap_or(0) < retention_cutoff {
                evict.insert(manifest.id.clone());
            }
        }
        // Byte-cap pass: evict oldest-closed until the store fits.
        let mut store_bytes = self.store_bytes(&surviving, &evict)?;
        for manifest in &closed {
            if store_bytes <= STORE_BYTES_MAX {
                break;
            }
            if evict.insert(manifest.id.clone()) {
                store_bytes = self.store_bytes(&surviving, &evict)?;
            }
        }
        for id in &evict {
            let dir = self.store.join("tx").join(id);
            report.bytes_freed = report
                .bytes_freed
                .saturating_add(dir_file_bytes(&dir).unwrap_or(0));
            std::fs::remove_dir_all(&dir)?;
            report.evicted.push(id.clone());
        }
        report.evicted.sort();
        self.sweep_blobs(&surviving, &evict, &mut report)?;
        Ok(report)
    }

    /// One file's compare section (empty when unchanged).
    fn diff_entry(&self, root_dir: &RootDir, entry: &TxEntry) -> Result<String, TimeskipError> {
        let components = validate_relative_path(&entry.path)?;
        let current = root_dir.read_file(&components)?;
        let original = match (&entry.sha256, entry.existed) {
            (Some(sha256), true) => Some(self.read_blob(sha256)?),
            _ => None,
        };
        match (original, current) {
            (None, None) => Ok(String::new()),
            (Some(old), Some(new)) => {
                if old == new {
                    return Ok(String::new());
                }
                if looks_like_text(&old) && looks_like_text(&new) {
                    let old_text = String::from_utf8(old).expect("text probe passed");
                    let new_text = String::from_utf8(new).expect("text probe passed");
                    Ok(unified_diff(&entry.path, &old_text, &new_text))
                } else {
                    Ok(format!(
                        "Binary file {} changed ({} -> {} bytes)\n",
                        entry.path,
                        old.len(),
                        new.len()
                    ))
                }
            }
            (Some(old), None) => {
                if looks_like_text(&old) {
                    let old_text = String::from_utf8(old).expect("text probe passed");
                    Ok(unified_diff(&entry.path, &old_text, ""))
                } else {
                    Ok(format!(
                        "Binary file {} deleted ({} bytes)\n",
                        entry.path,
                        old.len()
                    ))
                }
            }
            (None, Some(new)) => {
                if looks_like_text(&new) {
                    let new_text = String::from_utf8(new).expect("text probe passed");
                    Ok(unified_diff(&entry.path, "", &new_text))
                } else {
                    Ok(format!(
                        "Binary file {} created ({} bytes)\n",
                        entry.path,
                        new.len()
                    ))
                }
            }
        }
    }

    /// Refuse `begin` when an open transaction already covers a path.
    fn assert_no_open_overlap(&self, paths: &[Vec<String>]) -> Result<(), TimeskipError> {
        let wanted: BTreeSet<String> = paths.iter().map(|c| c.join("/")).collect();
        for id in self.tx_ids()? {
            if !self.manifest_path(&id).exists() {
                continue;
            }
            let manifest = self.load_manifest(&id)?;
            if manifest.state != TxState::Open {
                continue;
            }
            for entry in &manifest.entries {
                if wanted.contains(&entry.path) {
                    return Err(TimeskipError::AlreadyOpen {
                        path: entry.path.clone(),
                        tx: id,
                    });
                }
            }
        }
        Ok(())
    }

    /// Store bytes attributable to the surviving manifests' blobs plus
    /// the manifests themselves, ignoring evicted transactions.
    fn store_bytes(
        &self,
        surviving: &[Manifest],
        evict: &BTreeSet<String>,
    ) -> Result<u64, TimeskipError> {
        // Manifest bytes: one directory per transaction under tx/.
        let mut total = 0u64;
        for id in self.tx_ids()? {
            if !evict.contains(&id) {
                total = total
                    .saturating_add(dir_file_bytes(&self.store.join("tx").join(&id)).unwrap_or(0));
            }
        }
        let mut seen = BTreeSet::new();
        for manifest in surviving {
            if evict.contains(&manifest.id) {
                continue;
            }
            for entry in &manifest.entries {
                if let Some(sha256) = &entry.sha256
                    && seen.insert(sha256.clone())
                {
                    total = total.saturating_add(entry.bytes);
                }
            }
        }
        Ok(total)
    }

    /// Remove blobs no surviving manifest references.
    fn sweep_blobs(
        &self,
        surviving: &[Manifest],
        evict: &BTreeSet<String>,
        report: &mut GcReport,
    ) -> Result<(), TimeskipError> {
        let mut referenced = BTreeSet::new();
        for manifest in surviving {
            if evict.contains(&manifest.id) {
                continue;
            }
            for entry in &manifest.entries {
                if let Some(sha256) = &entry.sha256 {
                    referenced.insert(sha256.clone());
                }
            }
        }
        let blobs = self.store.join("blobs");
        for entry in std::fs::read_dir(&blobs)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_file() && !referenced.contains(&name) {
                report.bytes_freed = report.bytes_freed.saturating_add(entry.metadata()?.len());
                std::fs::remove_file(entry.path())?;
                report.blobs_swept += 1;
            }
        }
        Ok(())
    }

    /// All transaction ids present in the store (directory names).
    fn tx_ids(&self) -> Result<Vec<String>, TimeskipError> {
        subdir_names(&self.store.join("tx"), TX_SCAN_MAX)
    }

    /// Path of a transaction's manifest; the id is validated first so a
    /// hostile id can never escape the store.
    fn manifest_path(&self, id: &str) -> PathBuf {
        self.store.join("tx").join(id).join("tx.json")
    }

    /// Load and validate one manifest.
    fn load_manifest(&self, id: &str) -> Result<Manifest, TimeskipError> {
        validate_tx_id(id)?;
        let bytes = read_store_file(&self.manifest_path(id), MANIFEST_BYTES_MAX)?
            .ok_or_else(|| TimeskipError::NotFound(id.to_string()))?;
        let manifest: Manifest =
            serde_json::from_slice(&bytes).map_err(|err| TimeskipError::ManifestCorrupt {
                tx: id.to_string(),
                reason: err.to_string(),
            })?;
        if manifest.id != id || manifest.version != 1 {
            return Err(TimeskipError::ManifestCorrupt {
                tx: id.to_string(),
                reason: "manifest id or version does not match its location".to_string(),
            });
        }
        Ok(manifest)
    }

    /// Persist a manifest atomically.
    fn save_manifest(&self, manifest: &Manifest) -> Result<(), TimeskipError> {
        let bytes =
            serde_json::to_vec_pretty(manifest).map_err(|err| TimeskipError::ManifestCorrupt {
                tx: manifest.id.clone(),
                reason: err.to_string(),
            })?;
        assert!(
            u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MANIFEST_BYTES_MAX,
            "manifest exceeds its own byte cap by construction"
        );
        write_store_file_atomic(&self.manifest_path(&manifest.id), &bytes)
    }

    /// Write a blob if absent (content-addressed: presence is proof).
    fn put_blob(&self, sha256: &str, bytes: &[u8]) -> Result<(), TimeskipError> {
        let path = self.store.join("blobs").join(sha256);
        if path.exists() {
            return Ok(());
        }
        write_store_file_atomic(&path, bytes)
    }

    /// Read a blob, bounded by the per-file cap.
    fn read_blob(&self, sha256: &str) -> Result<Vec<u8>, TimeskipError> {
        read_store_file(&self.store.join("blobs").join(sha256), FILE_BYTES_MAX)?.ok_or_else(|| {
            TimeskipError::BlobMissing {
                sha256: sha256.to_string(),
            }
        })
    }

    /// A fresh transaction id: `t` + 16 hex chars of a hash over the
    /// root, the timestamp, the pid, and a process counter. The
    /// directory create is the commit point; collisions retry bounded.
    fn fresh_id(&self, created_unix_ms: u64) -> Result<String, TimeskipError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        for _ in 0..8 {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let seed = format!(
                "{}:{}:{}:{}",
                self.root.display(),
                created_unix_ms,
                std::process::id(),
                seq
            );
            let id = format!("t{}", &sha256_hex(seed.as_bytes())[..16]);
            if !self.store.join("tx").join(&id).exists() {
                return Ok(id);
            }
        }
        Err(TimeskipError::Io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not allocate a unique transaction id in 8 attempts",
        )))
    }

    /// Close a transaction without touching the tree (keep).
    fn close(&self, id: &str, state: TxState) -> Result<TxSummary, TimeskipError> {
        let mut manifest = self.load_manifest(id)?;
        if manifest.state != TxState::Open {
            return Err(TimeskipError::AlreadyClosed(id.to_string()));
        }
        manifest.state = state;
        manifest.closed_unix_ms = Some(now_unix_ms()?);
        self.save_manifest(&manifest)?;
        Ok(summary_of(&manifest))
    }
}

/// Validate a transaction id's shape (`t` + 16 lowercase hex chars).
/// Ids arrive from callers (CLI arguments), so this is a trust boundary:
/// anything else is refused before it touches a path.
fn validate_tx_id(id: &str) -> Result<(), TimeskipError> {
    let valid = id.len() == 17
        && id.starts_with('t')
        && id[1..]
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase());
    if valid {
        Ok(())
    } else {
        Err(TimeskipError::InvalidPath(format!(
            "{id} is not a transaction id"
        )))
    }
}

/// Derive a summary (including its judgment) from a manifest.
fn summary_of(manifest: &Manifest) -> TxSummary {
    let judgment = match &manifest.check_run {
        Some(run) => match run.verdict {
            Verdict::Passed => Judgment::Passed,
            Verdict::Failed => Judgment::Failed,
            Verdict::Unjudged => Judgment::Unjudged,
        },
        None => {
            if manifest.checks_configured == 0 {
                Judgment::Unjudged
            } else {
                Judgment::NotRun
            }
        }
    };
    TxSummary {
        id: manifest.id.clone(),
        state: manifest.state,
        actor: manifest.actor.clone(),
        created_unix_ms: manifest.created_unix_ms,
        closed_unix_ms: manifest.closed_unix_ms,
        files: manifest.entries.len(),
        total_bytes: manifest.entries.iter().map(|entry| entry.bytes).sum(),
        judgment,
    }
}
