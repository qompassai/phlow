//! The status store: one JSON file per lane in one directory.
//!
//! Writes are atomic (temp file in the same directory, fsync, rename,
//! directory fsync), so a reader never sees a half-written record and
//! a crash mid-report loses at most that report. Reads are bounded:
//! at most [`LANES_MAX`](crate::LANES_MAX) files, each at most
//! [`STATUS_FILE_MAX_BYTES`](crate::STATUS_FILE_MAX_BYTES), and a file
//! that fails to parse or validate is returned as
//! [`LaneFile::Corrupt`] — the board shows it as `Unknown` with the
//! reason, never silently dropped and never trusted.
//!
//! The store directory is resolved once, by [`StatusStore::default_dir`]:
//! `$PHLOW_LANE_STATUS_DIR` when set, else `$XDG_STATE_HOME/phlow/lanes`,
//! else `$HOME/.local/state/phlow/lanes`. Lane state is runtime state,
//! so it follows the XDG state convention, never a config directory
//! and never `/opt`.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::schema::{LaneStatus, Progress, validate_lane_id};
use crate::{LANES_MAX, STATUS_FILE_MAX_BYTES};

/// Environment variable naming the store directory explicitly.
pub const ENV_DIR: &str = "PHLOW_LANE_STATUS_DIR";

/// One store entry as read: a validated record, or the reason the
/// file could not be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneFile {
    /// A record that parsed and validated. Boxed: a record is far
    /// larger than the corrupt case, and boards hold one per lane.
    Parsed(Box<LaneStatus>),
    /// A file that exists but is not a valid record. `stem` is the
    /// file's stem (the would-be lane id), `error` the refusal.
    Corrupt { stem: String, error: String },
}

/// The status store over one directory.
#[derive(Debug, Clone)]
pub struct StatusStore {
    dir: PathBuf,
}

impl StatusStore {
    /// A store over `dir`. Does not touch the filesystem; reads of a
    /// missing directory yield an empty board, writes create it.
    pub fn at(dir: PathBuf) -> StatusStore {
        StatusStore { dir }
    }

    /// A store at the default directory (see module docs).
    pub fn at_default() -> Result<StatusStore, String> {
        Ok(StatusStore::at(default_dir()?))
    }

    /// The store directory this handle reads and writes.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Resolve the default store directory from the environment.
    pub fn default_dir() -> Result<PathBuf, String> {
        default_dir()
    }

    /// Create the store directory if it does not exist yet.
    pub fn ensure_dir(&self) -> Result<(), String> {
        fs::create_dir_all(&self.dir)
            .map_err(|error| format!("create status dir {}: {error}", self.dir.display()))
    }

    /// The file path for one lane. The lane id is validated first, so
    /// the path is always directly inside the store directory.
    fn path_for(&self, lane_id: &str) -> Result<PathBuf, String> {
        validate_lane_id(lane_id)?;
        Ok(self.dir.join(format!("{lane_id}.json")))
    }

    /// Write `status` as the lane's record, atomically. The record is
    /// validated, serialized, and stamped as-is: stamping policy
    /// (started/heartbeat/progress times) lives in [`StatusStore::report`]
    /// and [`StatusStore::beat`]; this is the raw write they share.
    pub fn write(&self, status: &LaneStatus) -> Result<(), String> {
        status.validate()?;
        let path = self.path_for(&status.lane_id)?;
        let bytes =
            serde_json::to_vec_pretty(status).map_err(|error| format!("serialize: {error}"))?;
        self.ensure_dir()?;
        write_atomic(&path, &bytes)
    }

    /// Report a lane's status: the lane-side write at a phase
    /// boundary. `status.heartbeat_unix_ms` is set to `now_ms` here;
    /// `started_unix_ms` is preserved from the existing record when
    /// the lane already has one, so a re-report never rewrites the
    /// lane's birth. Progress movement is detected against the
    /// existing record and stamps `last_progress_unix_ms`.
    pub fn report(&self, status: &LaneStatus, now_ms: u64) -> Result<LaneStatus, String> {
        let mut next = status.clone();
        next.heartbeat_unix_ms = now_ms;
        if let Some(existing) = self.read(&next.lane_id)? {
            next.started_unix_ms = existing.started_unix_ms;
            if next.progress.moved_over(&existing.progress) {
                next.last_progress_unix_ms = Some(now_ms);
            } else {
                next.last_progress_unix_ms = existing.last_progress_unix_ms;
            }
        } else if next.progress.bytes_done.is_some() || next.progress.items_done.is_some() {
            next.last_progress_unix_ms = Some(now_ms);
        }
        self.write(&next)?;
        Ok(next)
    }

    /// Beat: refresh one lane's heartbeat (and optionally its step
    /// and progress) without restating the whole record. This is the
    /// wrapper/heartbeat call — cheap enough to run every minute from
    /// a shell loop. Refuses a lane with no record: a beat is proof of
    /// a life that a `report` began.
    pub fn beat(
        &self,
        lane_id: &str,
        step: Option<&str>,
        progress: Option<Progress>,
        now_ms: u64,
    ) -> Result<LaneStatus, String> {
        let mut status = self
            .read(lane_id)?
            .ok_or_else(|| format!("no status record for lane {lane_id:?}; report first"))?;
        if status.phase.is_terminal() {
            return Err(format!(
                "lane {lane_id:?} is terminal ({}); a beat cannot revive it",
                status.phase.as_str()
            ));
        }
        if let Some(step) = step {
            status.step = step.to_string();
        }
        if let Some(progress) = progress {
            if progress.moved_over(&status.progress) {
                status.last_progress_unix_ms = Some(now_ms);
            }
            status.progress = progress;
        }
        status.heartbeat_unix_ms = now_ms;
        self.write(&status)?;
        Ok(status)
    }

    /// Read and validate one lane's record; `None` when the lane has
    /// no file. A corrupt file is an error here (the caller asked for
    /// one lane by name), unlike `read_all`, which reports corruption
    /// per-file.
    pub fn read(&self, lane_id: &str) -> Result<Option<LaneStatus>, String> {
        let path = self.path_for(lane_id)?;
        match read_bounded(&path)? {
            None => Ok(None),
            Some(bytes) => {
                let status: LaneStatus = serde_json::from_slice(&bytes)
                    .map_err(|error| format!("parse {}: {error}", path.display()))?;
                status.validate()?;
                if status.lane_id != lane_id {
                    return Err(format!(
                        "{} records lane {:?}, not {lane_id:?}",
                        path.display(),
                        status.lane_id
                    ));
                }
                Ok(Some(status))
            }
        }
    }

    /// Read every lane file in the store, sorted by file name. A
    /// missing directory reads as empty. Non-`.json` files and the
    /// classifier's observation log are not lane files and are skipped.
    pub fn read_all(&self) -> Result<Vec<LaneFile>, String> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(format!("read status dir {}: {error}", self.dir.display()));
            }
        };
        let mut names: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| format!("read status dir entry: {error}"))?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                names.push(path);
            }
        }
        names.sort();
        if names.len() > LANES_MAX {
            return Err(format!(
                "status dir holds {} lane files, over the {LANES_MAX} cap",
                names.len()
            ));
        }
        let mut files = Vec::with_capacity(names.len());
        for path in names {
            files.push(read_lane_file(&path));
        }
        Ok(files)
    }
}

/// Read one lane file for the board: parsed+validated, or corrupt
/// with the reason.
fn read_lane_file(path: &Path) -> LaneFile {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let corrupt = |error: String| LaneFile::Corrupt {
        stem: stem.clone(),
        error,
    };
    match read_bounded(path) {
        Ok(None) => corrupt("file vanished during read".to_string()),
        Ok(Some(bytes)) => match serde_json::from_slice::<LaneStatus>(&bytes) {
            Ok(status) => match status.validate() {
                Ok(()) if status.lane_id == stem => LaneFile::Parsed(Box::new(status)),
                Ok(()) => corrupt(format!(
                    "records lane {:?}, not the file name {stem:?}",
                    status.lane_id
                )),
                Err(error) => corrupt(error),
            },
            Err(error) => corrupt(format!("parse: {error}")),
        },
        Err(error) => corrupt(error),
    }
}

/// Read a file with a size cap; `None` when it does not exist. The
/// cap is checked on the metadata before reading and on the bytes
/// after, so a file growing under the read is still refused.
fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("stat {}: {error}", path.display())),
    };
    if metadata.len() > STATUS_FILE_MAX_BYTES {
        return Err(format!(
            "{} is {} bytes, over the {STATUS_FILE_MAX_BYTES}-byte cap",
            path.display(),
            metadata.len()
        ));
    }
    let bytes = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    if bytes.len() as u64 > STATUS_FILE_MAX_BYTES {
        return Err(format!(
            "{} grew past the size cap during read",
            path.display()
        ));
    }
    Ok(Some(bytes))
}

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Write `bytes` to `path` atomically: temp file in the same
/// directory, fsync, rename over the target, best-effort directory
/// fsync (durability of the rename, not a gate).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("status path has no parent directory")?;
    let name = path
        .file_name()
        .ok_or("status path has no file name")?
        .to_string_lossy();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
    let temp = dir.join(format!(
        ".{name}.lanestatus-tmp-{}-{seq}",
        std::process::id()
    ));
    let write = (|| -> Result<(), String> {
        let mut file = fs::File::create(&temp)
            .map_err(|error| format!("create {}: {error}", temp.display()))?;
        file.write_all(bytes)
            .map_err(|error| format!("write {}: {error}", temp.display()))?;
        file.sync_all()
            .map_err(|error| format!("fsync {}: {error}", temp.display()))?;
        drop(file);
        fs::rename(&temp, path)
            .map_err(|error| format!("rename to {}: {error}", path.display()))?;
        Ok(())
    })();
    if write.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write?;
    if let Ok(dir_file) = fs::File::open(dir) {
        let _ = dir_file.sync_all();
    }
    Ok(())
}

/// Resolve the default store directory: `$PHLOW_LANE_STATUS_DIR`,
/// else `$XDG_STATE_HOME/phlow/lanes`, else
/// `$HOME/.local/state/phlow/lanes`.
fn default_dir() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os(ENV_DIR)
        && !dir.is_empty()
    {
        return Ok(PathBuf::from(dir));
    }
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME")
        && !xdg.is_empty()
    {
        return Ok(PathBuf::from(xdg).join("phlow").join("lanes"));
    }
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .ok_or(
            "no PHLOW_LANE_STATUS_DIR, XDG_STATE_HOME, or HOME to resolve the status dir from",
        )?;
    Ok(PathBuf::from(home)
        .join(".local")
        .join("state")
        .join("phlow")
        .join("lanes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::Phase;

    fn test_store(name: &str) -> StatusStore {
        let id = TEMP_SEQ.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "phlow-lanestatus-test-{}-{name}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        StatusStore::at(dir)
    }

    fn running(lane: &str, now: u64) -> LaneStatus {
        LaneStatus::new(lane, "commission", Phase::Running, "step one", now)
    }

    #[test]
    fn report_read_round_trip() {
        let store = test_store("roundtrip");
        let written = store
            .report(&running("lane-a", 1_000), 1_000)
            .expect("report");
        assert_eq!(written.started_unix_ms, 1_000);
        let read = store.read("lane-a").expect("read").expect("present");
        assert_eq!(read, written);
        let _ = fs::remove_dir_all(store.dir());
    }

    #[test]
    fn report_preserves_start_and_stamps_progress() {
        let store = test_store("preserve");
        store
            .report(&running("lane-a", 1_000), 1_000)
            .expect("first");
        let mut second = running("lane-a", 9_999);
        second.progress.bytes_done = Some(50);
        let written = store.report(&second, 2_000).expect("second");
        assert_eq!(written.started_unix_ms, 1_000, "birth is preserved");
        assert_eq!(written.heartbeat_unix_ms, 2_000);
        assert_eq!(written.last_progress_unix_ms, Some(2_000));
        let _ = fs::remove_dir_all(store.dir());
    }

    #[test]
    fn beat_updates_heartbeat_and_refuses_unknown_or_terminal() {
        let store = test_store("beat");
        assert!(store.beat("ghost", None, None, 1_000).is_err());
        store
            .report(&running("lane-a", 1_000), 1_000)
            .expect("report");
        let beaten = store
            .beat("lane-a", Some("step two"), None, 5_000)
            .expect("beat");
        assert_eq!(beaten.heartbeat_unix_ms, 5_000);
        assert_eq!(beaten.step, "step two");
        let mut done = running("lane-a", 1_000);
        done.phase = Phase::Done;
        done.outcome = Some(crate::schema::Outcome {
            kind: "completed".to_string(),
            summary: "ok".to_string(),
        });
        store.report(&done, 6_000).expect("terminal report");
        assert!(
            store.beat("lane-a", None, None, 7_000).is_err(),
            "terminal lanes do not beat"
        );
        let _ = fs::remove_dir_all(store.dir());
    }

    #[test]
    fn read_all_surfaces_corrupt_files() {
        let store = test_store("corrupt");
        store.ensure_dir().expect("dir");
        store
            .report(&running("lane-a", 1_000), 1_000)
            .expect("report");
        fs::write(store.dir().join("lane-b.json"), b"{not json").expect("plant corrupt");
        fs::write(store.dir().join("notes.txt"), b"not a lane file").expect("plant other");
        let files = store.read_all().expect("read_all");
        assert_eq!(files.len(), 2, "only .json lane files are read");
        assert!(matches!(files[0], LaneFile::Parsed(_)));
        assert!(matches!(files[1], LaneFile::Corrupt { .. }));
        let _ = fs::remove_dir_all(store.dir());
    }

    #[test]
    fn missing_dir_reads_empty() {
        let store = test_store("missing");
        assert_eq!(store.read_all().expect("read_all").len(), 0);
        assert!(store.read("lane-a").expect("read").is_none());
    }
}
