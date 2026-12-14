//! Integration tests for Time-Skip transactions.
//!
//! Half validation (the lifecycle works as specified), half adversarial
//! (partial writes, timeouts, concurrent coverage, binary payloads,
//! store attacks, crash recovery) per the estate's standing test rule.
//!
//! Check suites are loaded through `phlow_config::load_config` from a
//! TOML fixture — the same path the CLI uses — because `CheckConfig`
//! is only constructible by the config loader.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use phlow_config::{FlowConfig, LoadOptions, load_config};
use phlow_timeskip::{
    Judgment, RETENTION_MS, Timeskip, TimeskipError, TxState, UNJUDGED_DISCLOSURE, Verdict,
};
use phlow_workspace::Workspace;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A unique temp workspace tree, removed on drop.
struct TestTree {
    dir: PathBuf,
}

impl TestTree {
    fn new(prefix: &str) -> TestTree {
        let dir = std::env::temp_dir().join(format!(
            "phlow-timeskip-test-{prefix}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("test setup: create temp tree");
        TestTree { dir }
    }

    fn path(&self) -> &Path {
        &self.dir
    }

    fn write(&self, relative: &str, bytes: &[u8]) {
        let path = self.dir.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("test setup: create parent");
        }
        std::fs::write(path, bytes).expect("test setup: write file");
    }

    fn read(&self, relative: &str) -> Vec<u8> {
        std::fs::read(self.dir.join(relative)).expect("test read")
    }

    fn exists(&self, relative: &str) -> bool {
        self.dir.join(relative).exists()
    }

    /// Load an operator config whose checks are `checks_toml` (the
    /// `[checks.*]` tables), trusted, rooted at this tree.
    fn config(&self, checks_toml: &str) -> FlowConfig {
        let config_path = self.dir.join("operator.toml");
        std::fs::write(&config_path, checks_toml).expect("test setup: write config");
        load_config(&LoadOptions {
            config_path: Some(config_path),
            workspace: Some(self.dir.clone()),
            trusted: true,
            model: None,
        })
        .expect("test setup: load config")
    }

    fn workspace(&self) -> Workspace {
        Workspace::open(&self.dir, true, &[]).expect("test setup: open workspace")
    }

    fn timeskip(&self) -> Timeskip {
        Timeskip::open(&self.dir).expect("test setup: open store")
    }
}

impl Drop for TestTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const NO_CHECKS: &str = "";
const PASSING_CHECK: &str = r#"
[checks.always_ok]
cmd = ["/bin/true"]
timeout = 5000
required = true
kind = "check"
"#;
const FAILING_CHECK: &str = r#"
[checks.always_bad]
cmd = ["/bin/false"]
timeout = 5000
required = true
kind = "check"
"#;
const SLEEPING_CHECK: &str = r#"
[checks.sleeper]
cmd = ["/bin/sleep", "30"]
timeout = 100
required = true
kind = "check"
"#;

// ---------------------------------------------------------------------
// Validation: the lifecycle as specified.
// ---------------------------------------------------------------------

#[test]
fn begin_preserves_and_diff_shows_the_edit() {
    let tree = TestTree::new("diff");
    tree.write("a.txt", b"one\ntwo\nthree\n");
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.txt"], "test", 0).expect("begin");
    assert_eq!(summary.state, TxState::Open);
    assert_eq!(summary.files, 1);
    tree.write("a.txt", b"one\nTWO\nthree\n");
    let diff = skip.diff(&summary.id).expect("diff");
    assert!(diff.contains("-two"), "{diff}");
    assert!(diff.contains("+TWO"), "{diff}");
    // No checks configured: the summary must disclose the unjudged
    // result in the exact plain copy.
    assert_eq!(summary.judgment, Judgment::Unjudged);
    assert_eq!(summary.judgment_line(), UNJUDGED_DISCLOSURE);
}

#[test]
fn diff_of_unchanged_file_is_empty() {
    let tree = TestTree::new("unchanged");
    tree.write("a.txt", b"same\n");
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.txt"], "test", 0).expect("begin");
    assert_eq!(skip.diff(&summary.id).expect("diff"), "");
}

#[test]
fn keep_closes_and_blocks_further_ops() {
    let tree = TestTree::new("keep");
    tree.write("a.txt", b"v1\n");
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.txt"], "test", 0).expect("begin");
    tree.write("a.txt", b"v2\n");
    let kept = skip.keep(&summary.id).expect("keep");
    assert_eq!(kept.state, TxState::Kept);
    assert!(kept.closed_unix_ms.is_some());
    assert!(matches!(
        skip.restore(&summary.id),
        Err(TimeskipError::AlreadyClosed(_))
    ));
    assert!(matches!(
        skip.keep(&summary.id),
        Err(TimeskipError::AlreadyClosed(_))
    ));
    // The kept edit stays in the tree.
    assert_eq!(tree.read("a.txt"), b"v2\n");
}

#[test]
fn restore_returns_original_bytes_exactly() {
    let tree = TestTree::new("restore");
    let original = "héllo\nwörld — ünïcode\n".as_bytes().to_vec();
    tree.write("sub/dir/a.txt", &original);
    let skip = tree.timeskip();
    let summary = skip.begin(&["sub/dir/a.txt"], "test", 0).expect("begin");
    tree.write("sub/dir/a.txt", b"edited\n");
    let restored = skip.restore(&summary.id).expect("restore");
    assert_eq!(restored.state, TxState::Restored);
    assert_eq!(tree.read("sub/dir/a.txt"), original);
    // The manifest records what the restore replaced, for audit.
    let manifest = skip.manifest(&summary.id).expect("manifest");
    assert!(manifest.entries[0].pre_restore_sha256.is_some());
}

#[test]
fn restore_removes_file_created_after_begin() {
    let tree = TestTree::new("created");
    let skip = tree.timeskip();
    let summary = skip.begin(&["new.txt"], "test", 0).expect("begin");
    tree.write("new.txt", b"agent created this\n");
    skip.restore(&summary.id).expect("restore");
    assert!(!tree.exists("new.txt"));
}

#[test]
fn check_with_no_configured_checks_records_unjudged() {
    let tree = TestTree::new("unjudged");
    tree.write("a.txt", b"v1\n");
    let config = tree.config(NO_CHECKS);
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.txt"], "test", 0).expect("begin");
    let checked = skip
        .check(&summary.id, &tree.workspace(), &config)
        .expect("check");
    assert_eq!(checked.judgment, Judgment::Unjudged);
    assert_eq!(checked.judgment_line(), UNJUDGED_DISCLOSURE);
    let manifest = skip.manifest(&summary.id).expect("manifest");
    let run = manifest.check_run.expect("a run is recorded");
    assert_eq!(run.verdict, Verdict::Unjudged);
    assert_eq!(run.configured, 0);
    assert!(run.results.is_empty());
}

#[test]
fn check_passing_suite_judges_passed() {
    let tree = TestTree::new("passing");
    tree.write("a.txt", b"v1\n");
    let config = tree.config(PASSING_CHECK);
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.txt"], "test", 1).expect("begin");
    let checked = skip
        .check(&summary.id, &tree.workspace(), &config)
        .expect("check");
    assert_eq!(checked.judgment, Judgment::Passed);
    let manifest = skip.manifest(&summary.id).expect("manifest");
    let run = manifest.check_run.expect("run recorded");
    assert_eq!(run.verdict, Verdict::Passed);
    assert_eq!(run.results.len(), 1);
    assert_eq!(run.results[0].status, "ok");
}

#[test]
fn check_failing_suite_judges_failed_but_keep_still_works() {
    let tree = TestTree::new("failing");
    tree.write("a.txt", b"v1\n");
    let config = tree.config(FAILING_CHECK);
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.txt"], "test", 1).expect("begin");
    let checked = skip
        .check(&summary.id, &tree.workspace(), &config)
        .expect("check");
    assert_eq!(checked.judgment, Judgment::Failed);
    // Keep is the human's decision; a failed judgment informs it, it
    // does not veto it.
    let kept = skip.keep(&summary.id).expect("keep after failed checks");
    assert_eq!(kept.state, TxState::Kept);
    assert_eq!(kept.judgment, Judgment::Failed);
}

#[test]
fn list_and_status_roundtrip() {
    let tree = TestTree::new("list");
    tree.write("a.txt", b"a\n");
    tree.write("b.txt", b"b\n");
    let skip = tree.timeskip();
    let first = skip.begin(&["a.txt"], "test", 0).expect("begin a");
    let second = skip.begin(&["b.txt"], "test", 0).expect("begin b");
    let listed = skip.list().expect("list");
    assert_eq!(listed.len(), 2);
    // Both were begun in the same millisecond, so list order between
    // them is not a contract; the id set is.
    let mut listed_ids: Vec<&str> = listed.iter().map(|summary| summary.id.as_str()).collect();
    listed_ids.sort();
    let mut begun_ids = vec![first.id.as_str(), second.id.as_str()];
    begun_ids.sort();
    assert_eq!(listed_ids, begun_ids);
    assert_eq!(skip.status(&first.id).expect("status").files, 1);
}

#[test]
fn gc_evicts_old_closed_and_sweeps_blobs() {
    let tree = TestTree::new("gc");
    tree.write("a.txt", b"v1\n");
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.txt"], "test", 0).expect("begin");
    let kept = skip.keep(&summary.id).expect("keep");
    let closed = kept.closed_unix_ms.expect("closed time");
    let report = skip.gc(closed + RETENTION_MS + 1).expect("gc");
    assert_eq!(report.evicted, vec![summary.id.clone()]);
    assert_eq!(report.blobs_swept, 1);
    assert!(matches!(
        skip.status(&summary.id),
        Err(TimeskipError::NotFound(_))
    ));
}

// ---------------------------------------------------------------------
// Adversarial: the cases that must not silently do the wrong thing.
// ---------------------------------------------------------------------

#[test]
fn restore_after_partial_write_recovers_original() {
    let tree = TestTree::new("partial");
    let original = b"0123456789abcdef".to_vec();
    tree.write("a.bin", &original);
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.bin"], "test", 0).expect("begin");
    // Simulate a crashed editor: half the bytes, then garbage.
    tree.write("a.bin", b"0123ZZ");
    skip.restore(&summary.id).expect("restore");
    assert_eq!(tree.read("a.bin"), original);
}

#[test]
fn check_suite_timeout_is_bounded_and_judged_failed() {
    let tree = TestTree::new("timeout");
    tree.write("a.txt", b"v1\n");
    let config = tree.config(SLEEPING_CHECK);
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.txt"], "test", 1).expect("begin");
    let started = Instant::now();
    let checked = skip
        .check(&summary.id, &tree.workspace(), &config)
        .expect("check");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "a 100 ms-timeout check must not hang the transaction"
    );
    assert_eq!(checked.judgment, Judgment::Failed);
    let manifest = skip.manifest(&summary.id).expect("manifest");
    let run = manifest.check_run.expect("run recorded");
    assert_eq!(run.results[0].status, "timeout");
}

#[test]
fn concurrent_transaction_on_same_file_is_refused() {
    let tree = TestTree::new("concurrent");
    tree.write("a.txt", b"a\n");
    tree.write("b.txt", b"b\n");
    let skip = tree.timeskip();
    let first = skip.begin(&["a.txt"], "test", 0).expect("begin a");
    // Same file, second transaction: refused, naming the holder.
    match skip.begin(&["a.txt"], "test", 0) {
        Err(TimeskipError::AlreadyOpen { path, tx }) => {
            assert_eq!(path, "a.txt");
            assert_eq!(tx, first.id);
        }
        other => panic!("expected AlreadyOpen, got {other:?}"),
    }
    // A disjoint file is fine, and closing frees the path.
    skip.begin(&["b.txt"], "test", 0).expect("begin b");
    skip.keep(&first.id).expect("keep");
    skip.begin(&["a.txt"], "test", 0).expect("begin a again");
}

#[test]
fn binary_file_roundtrips_and_diffs_as_binary() {
    let tree = TestTree::new("binary");
    let original: Vec<u8> = (0u8..=255).collect();
    tree.write("blob.bin", &original);
    let skip = tree.timeskip();
    let summary = skip.begin(&["blob.bin"], "test", 0).expect("begin");
    tree.write("blob.bin", &[0xde, 0xad, 0xbe, 0xef]);
    let diff = skip.diff(&summary.id).expect("diff");
    assert!(diff.contains("Binary file blob.bin changed"), "{diff}");
    skip.restore(&summary.id).expect("restore");
    assert_eq!(tree.read("blob.bin"), original);
}

#[test]
fn gc_never_evicts_an_open_transaction() {
    let tree = TestTree::new("gc-open");
    tree.write("a.txt", b"v1\n");
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.txt"], "test", 0).expect("begin");
    // Far past the retention horizon: an open transaction is not
    // evicted, however old — the byte-cap pass shares this filter.
    let future = summary.created_unix_ms + RETENTION_MS * 4;
    let report = skip.gc(future).expect("gc");
    assert!(report.evicted.is_empty());
    assert_eq!(report.open_untouched, 1);
    assert_eq!(
        skip.status(&summary.id).expect("status").state,
        TxState::Open
    );
}

#[test]
fn edit_then_crash_recovery() {
    let tree = TestTree::new("crash");
    tree.write("a.txt", b"original\n");
    let id = {
        let skip = tree.timeskip();
        let summary = skip.begin(&["a.txt"], "test", 0).expect("begin");
        tree.write("a.txt", b"edited by the crashed process\n");
        summary.id
        // `skip` drops here: the "crash". No close, no cleanup.
    };
    // A fresh process reopens the store from disk alone.
    let skip = tree.timeskip();
    let status = skip.status(&id).expect("status after crash");
    assert_eq!(status.state, TxState::Open);
    skip.restore(&id).expect("restore after crash");
    assert_eq!(tree.read("a.txt"), b"original\n");
}

#[test]
fn tampered_blob_aborts_restore_without_touching_the_tree() {
    let tree = TestTree::new("tamper");
    tree.write("a.txt", b"original\n");
    let skip = tree.timeskip();
    let summary = skip.begin(&["a.txt"], "test", 0).expect("begin");
    tree.write("a.txt", b"edited\n");
    // Corrupt the preserved original in the store.
    let manifest = skip.manifest(&summary.id).expect("manifest");
    let sha256 = manifest.entries[0].sha256.clone().expect("hash recorded");
    let blob = tree
        .path()
        .join(".phlow-timeskip")
        .join("blobs")
        .join(&sha256);
    std::fs::write(&blob, b"forged").expect("test setup: corrupt blob");
    match skip.restore(&summary.id) {
        Err(TimeskipError::BlobCorrupt { .. }) => {}
        other => panic!("expected BlobCorrupt, got {other:?}"),
    }
    // Nothing was written: the edited file is exactly as it was.
    assert_eq!(tree.read("a.txt"), b"edited\n");
    assert_eq!(
        skip.status(&summary.id).expect("status").state,
        TxState::Open
    );
}

#[test]
fn path_escape_is_refused() {
    let tree = TestTree::new("escape");
    let skip = tree.timeskip();
    for hostile in [
        "../evil.txt",
        "/etc/passwd",
        "a/../b.txt",
        ".phlow-timeskip/tx",
        "",
        "a//b.txt",
    ] {
        assert!(
            matches!(
                skip.begin(&[hostile], "test", 0),
                Err(TimeskipError::InvalidPath(_))
            ),
            "{hostile:?} must be refused"
        );
    }
}

#[test]
fn hostile_tx_id_is_refused() {
    let tree = TestTree::new("hostile-id");
    let skip = tree.timeskip();
    for hostile in ["../../etc/passwd", "t", "T0123456789abcdef", "t0123"] {
        assert!(
            matches!(skip.status(hostile), Err(TimeskipError::InvalidPath(_))),
            "{hostile:?} must be refused"
        );
    }
    assert!(matches!(
        skip.status("t0123456789abcdef"),
        Err(TimeskipError::NotFound(_))
    ));
}

#[cfg(unix)]
#[test]
fn symlinked_file_is_refused() {
    let tree = TestTree::new("symlink");
    tree.write("real.txt", b"real\n");
    std::os::unix::fs::symlink(tree.path().join("real.txt"), tree.path().join("link.txt"))
        .expect("test setup: symlink");
    let skip = tree.timeskip();
    assert!(matches!(
        skip.begin(&["link.txt"], "test", 0),
        Err(TimeskipError::SymlinkRefused { .. })
    ));
}
