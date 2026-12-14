//! Store and file I/O for Time-Skip transactions.
//!
//! Two I/O regimes, kept separate on purpose:
//!
//! - **Workspace files** (the operator's tree) are read and written
//!   dirfd-relative with `O_NOFOLLOW` on every component, mirroring
//!   `phlow-workspace`'s containment discipline: a symlinked component
//!   is refused, never followed, and a path can never escape the root
//!   because components are validated before any open.
//! - **Store files** (`.phlow-timeskip/` under the root) are phlow's own
//!   data; plain `std::fs` with atomic temp-file + rename writes is the
//!   right tool there.
//!
//! Everything read is bounded; everything written is atomic, so a crash
//! mid-operation leaves either the old or the new bytes, never a torn
//! file — the property edit-then-crash recovery relies on.

use std::fs;
use std::io::{Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{AtFlags, Mode, OFlags};
use sha2::{Digest as _, Sha256};

use crate::{FILE_BYTES_MAX, TimeskipError};

/// Process-local counter making temp-file names unique per process.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// SHA-256 of `bytes` as lowercase hex (the store's content address).
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Current wall-clock time in milliseconds since the Unix epoch.
pub fn now_unix_ms() -> Result<u64, TimeskipError> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TimeskipError::Clock("system clock is before the Unix epoch"))?;
    u64::try_from(duration.as_millis())
        .map_err(|_| TimeskipError::Clock("timestamp does not fit in u64 milliseconds"))
}

/// Validate a caller-supplied workspace-relative path and split it into
/// components. Rejected: empty paths, absolute paths, `.`/`..`/empty
/// components, and anything under the store directory itself.
pub fn validate_relative_path(path: &str) -> Result<Vec<String>, TimeskipError> {
    if path.is_empty() {
        return Err(TimeskipError::InvalidPath("path is empty".to_string()));
    }
    if path.starts_with('/') {
        return Err(TimeskipError::InvalidPath(format!(
            "{path} is absolute; paths must be workspace-relative"
        )));
    }
    let components: Vec<String> = path.split('/').map(str::to_string).collect();
    for component in &components {
        if component.is_empty() || component == "." || component == ".." {
            return Err(TimeskipError::InvalidPath(format!(
                "{path} contains an empty, '.', or '..' component"
            )));
        }
    }
    if components[0] == crate::STORE_DIR_NAME {
        return Err(TimeskipError::InvalidPath(format!(
            "{path} is inside the Time-Skip store"
        )));
    }
    Ok(components)
}

/// An open directory handle on the workspace root; all workspace file
/// I/O is relative to it (or to fds derived from it), never to paths.
pub struct RootDir {
    fd: OwnedFd,
}

impl RootDir {
    /// Open the (already canonicalized) workspace root directory.
    pub fn open(root: &Path) -> Result<RootDir, TimeskipError> {
        let fd = rustix::fs::open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        Ok(RootDir { fd })
    }

    /// Resolve `components` to (parent directory fd, final component).
    /// Every directory component is opened `O_NOFOLLOW`: a symlinked
    /// directory is refused, not followed.
    fn parent_fd(&self, components: &[String]) -> Result<(OwnedFd, String), TimeskipError> {
        assert!(!components.is_empty(), "validated paths are non-empty");
        let mut current = rustix::fs::openat(
            &self.fd,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        for component in &components[..components.len() - 1] {
            current = rustix::fs::openat(
                &current,
                component.as_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|err| map_open_error(err, &components.join("/")))?;
        }
        Ok((current, components[components.len() - 1].clone()))
    }

    /// Read a workspace file's bytes, bounded by [`FILE_BYTES_MAX`].
    /// `Ok(None)` when the file does not exist.
    pub fn read_file(&self, components: &[String]) -> Result<Option<Vec<u8>>, TimeskipError> {
        let (parent, name) = self.parent_fd(components)?;
        let fd = match rustix::fs::openat(
            &parent,
            name.as_str(),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(err) => return Err(map_open_error(err, &components.join("/"))),
        };
        let mut file = fs::File::from(fd);
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(TimeskipError::InvalidPath(format!(
                "{} is not a regular file",
                components.join("/")
            )));
        }
        if metadata.len() > FILE_BYTES_MAX {
            return Err(TimeskipError::FileTooLarge {
                path: components.join("/"),
                limit_bytes: FILE_BYTES_MAX,
            });
        }
        let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
        // Read one byte past the cap so growth between stat and read is
        // caught instead of silently truncated.
        let limit = FILE_BYTES_MAX.checked_add(1).expect("cap plus one");
        std::io::Read::by_ref(&mut file)
            .take(limit)
            .read_to_end(&mut bytes)?;
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > FILE_BYTES_MAX {
            return Err(TimeskipError::FileTooLarge {
                path: components.join("/"),
                limit_bytes: FILE_BYTES_MAX,
            });
        }
        Ok(Some(bytes))
    }

    /// Atomically replace a workspace file's bytes: temp file in the
    /// same directory, fsync, rename over the target, fsync the
    /// directory. A crash leaves the old or the new bytes, never a mix.
    pub fn write_file_atomic(
        &self,
        components: &[String],
        bytes: &[u8],
    ) -> Result<(), TimeskipError> {
        let (parent, name) = self.parent_fd(components)?;
        let temp_name = temp_file_name(&name);
        let fd = rustix::fs::openat(
            &parent,
            temp_name.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o644),
        )?;
        let mut file = fs::File::from(fd);
        let written = file.write_all(bytes).and_then(|()| file.sync_all());
        if let Err(err) = written {
            let _ = rustix::fs::unlinkat(&parent, temp_name.as_str(), AtFlags::empty());
            return Err(TimeskipError::Io(err));
        }
        drop(file);
        rustix::fs::renameat(&parent, temp_name.as_str(), &parent, name.as_str())?;
        sync_dir(&parent);
        Ok(())
    }

    /// Remove a workspace file; absence is success (restore of a file
    /// the transaction created must tolerate it already being gone).
    pub fn remove_file(&self, components: &[String]) -> Result<(), TimeskipError> {
        let (parent, name) = self.parent_fd(components)?;
        match rustix::fs::unlinkat(&parent, name.as_str(), AtFlags::empty()) {
            Ok(()) => {
                sync_dir(&parent);
                Ok(())
            }
            Err(rustix::io::Errno::NOENT) => Ok(()),
            Err(err) => Err(TimeskipError::Io(err.into())),
        }
    }
}

/// Map a rustix open error onto the typed surface: a symlink component
/// (`ELOOP`) is a refusal, anything else is I/O.
fn map_open_error(err: rustix::io::Errno, path: &str) -> TimeskipError {
    if err == rustix::io::Errno::LOOP {
        TimeskipError::SymlinkRefused {
            path: path.to_string(),
        }
    } else {
        TimeskipError::Io(err.into())
    }
}

/// A unique temp-file name beside `name`, unique per process and call.
fn temp_file_name(name: &str) -> String {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(".{name}.timeskip-tmp-{}-{seq}", std::process::id())
}

/// Best-effort directory fsync: durability of the rename, not a gate —
/// a filesystem that refuses dir sync still has correct bytes.
fn sync_dir<Fd: std::os::fd::AsFd>(fd: Fd) {
    let _ = rustix::fs::fsync(fd);
}

/// Write `bytes` to `path` atomically (temp file in the same directory,
/// fsync, rename). Used for store files: manifests and blobs.
pub fn write_store_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), TimeskipError> {
    let parent = path.parent().ok_or_else(|| {
        TimeskipError::InvalidPath(format!("{} has no parent directory", path.display()))
    })?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| TimeskipError::InvalidPath(format!("bad file name: {}", path.display())))?;
    let temp = parent.join(temp_file_name(name));
    let result = (|| -> Result<(), TimeskipError> {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Read a store file bounded by `limit_bytes`; `Ok(None)` when absent.
pub fn read_store_file(path: &Path, limit_bytes: u64) -> Result<Option<Vec<u8>>, TimeskipError> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(TimeskipError::Io(err)),
    };
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(limit_bytes.checked_add(1).expect("cap plus one"))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit_bytes {
        return Err(TimeskipError::ManifestCorrupt {
            tx: path.display().to_string(),
            reason: format!("exceeds the {limit_bytes} byte limit"),
        });
    }
    Ok(Some(bytes))
}

/// Total bytes of regular files directly inside `dir` (one level).
pub fn dir_file_bytes(dir: &Path) -> Result<u64, TimeskipError> {
    let mut total = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if metadata.is_file() {
            total = total.saturating_add(metadata.len());
        }
    }
    Ok(total)
}

/// Subdirectory names of `dir`, sorted (bounded by the caller's cap).
pub fn subdir_names(dir: &Path, cap: usize) -> Result<Vec<String>, TimeskipError> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            names.push(entry.file_name().to_string_lossy().into_owned());
            if names.len() > cap {
                return Err(TimeskipError::ManifestCorrupt {
                    tx: dir.display().to_string(),
                    reason: format!("more than {cap} transaction directories"),
                });
            }
        }
    }
    names.sort();
    Ok(names)
}

/// A fresh empty directory path for a new transaction: `tx/<id>` must
/// not already exist; `create_dir` failing on existence is the commit
/// point that makes concurrent begins safe.
pub fn create_tx_dir(tx_root: &Path, id: &str) -> Result<PathBuf, TimeskipError> {
    let dir = tx_root.join(id);
    fs::create_dir(&dir)?;
    Ok(dir)
}
