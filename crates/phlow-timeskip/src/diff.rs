//! Bounded unified diff for the Time-Skip compare surface.
//!
//! Pure function over two texts. Work is capped three ways: lines per
//! side ([`DIFF_LINES_MAX`]), LCS table cells ([`DIFF_CELLS_MAX`], past
//! which the changed middle degrades to a replace block), and output
//! bytes ([`DIFF_OUTPUT_BYTES_MAX`], truncated with an explicit marker
//! rather than silently).

/// Context lines carried around each change hunk.
const CONTEXT_LINES: usize = 3;
/// Maximum lines accepted from either side of a text diff.
pub const DIFF_LINES_MAX: usize = 20_000;
/// Maximum LCS dynamic-programming cells (middle lines squared).
const DIFF_CELLS_MAX: usize = 4_000_000;
/// Maximum bytes of diff text returned for one file.
pub const DIFF_OUTPUT_BYTES_MAX: usize = 256 * 1024;

/// One line of a computed diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// Present in both, unchanged.
    Context,
    /// Present only in the original.
    Delete,
    /// Present only in the current text.
    Add,
}

/// Whether bytes read as diffable text: valid UTF-8 with no NUL in the
/// first block. Anything else is compared as binary (hash/size only).
pub fn looks_like_text(bytes: &[u8]) -> bool {
    let probe = &bytes[..bytes.len().min(8192)];
    !probe.contains(&0) && std::str::from_utf8(bytes).is_ok()
}

/// Unified diff of `old` against `new` for display under `path`.
///
/// Returns an empty string when the texts are identical. Line endings
/// are normalized by `str::lines`; a trailing-newline-only difference
/// is not reported (documented, deliberate).
pub fn unified_diff(path: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    if old_lines.len() > DIFF_LINES_MAX || new_lines.len() > DIFF_LINES_MAX {
        return format!(
            "--- a/{path}\n+++ b/{path}\n@@ too large to diff: {} -> {} lines @@\n",
            old_lines.len(),
            new_lines.len()
        );
    }
    let ops = diff_ops(&old_lines, &new_lines);
    render_hunks(path, &ops)
}

/// Compute the edit script between the two line slices: trim the common
/// prefix/suffix, then LCS over the changed middle (or a replace block
/// when the middle exceeds the cell budget).
fn diff_ops<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Op, &'a str)> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old.len() - prefix
        && suffix < new.len() - prefix
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_mid = &old[prefix..old.len() - suffix];
    let new_mid = &new[prefix..new.len() - suffix];
    let mut ops: Vec<(Op, &str)> = Vec::with_capacity(old.len() + new.len());
    for line in &old[..prefix] {
        ops.push((Op::Context, line));
    }
    if old_mid.len().saturating_mul(new_mid.len()) <= DIFF_CELLS_MAX {
        ops.extend(lcs_ops(old_mid, new_mid));
    } else {
        // Bounded fallback: the whole middle is one replace block.
        for line in old_mid {
            ops.push((Op::Delete, line));
        }
        for line in new_mid {
            ops.push((Op::Add, line));
        }
    }
    for line in &old[old.len() - suffix..] {
        ops.push((Op::Context, line));
    }
    ops
}

/// LCS edit script for two slices whose cell count the caller bounded.
fn lcs_ops<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Op, &'a str)> {
    let rows = old.len() + 1;
    let cols = new.len() + 1;
    // lengths[i][j] = LCS length of old[i..] against new[j..], filled
    // back to front so the forward walk is a plain greedy descent.
    let mut lengths = vec![0u32; rows * cols];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            lengths[i * cols + j] = if old[i] == new[j] {
                lengths[(i + 1) * cols + (j + 1)] + 1
            } else {
                lengths[(i + 1) * cols + j].max(lengths[i * cols + (j + 1)])
            };
        }
    }
    let mut ops = Vec::with_capacity(old.len() + new.len());
    let (mut i, mut j) = (0, 0);
    while i < old.len() && j < new.len() {
        if old[i] == new[j] {
            ops.push((Op::Context, old[i]));
            i += 1;
            j += 1;
        } else if lengths[(i + 1) * cols + j] >= lengths[i * cols + (j + 1)] {
            ops.push((Op::Delete, old[i]));
            i += 1;
        } else {
            ops.push((Op::Add, new[j]));
            j += 1;
        }
    }
    while i < old.len() {
        ops.push((Op::Delete, old[i]));
        i += 1;
    }
    while j < new.len() {
        ops.push((Op::Add, new[j]));
        j += 1;
    }
    ops
}

/// The op ranges of the diff's hunks: each hunk covers a change cluster
/// plus up to [`CONTEXT_LINES`] of context on both sides; clusters
/// separated by more than twice the context merge into separate hunks.
fn hunk_ranges(ops: &[(Op, &str)]) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut index = 0;
    while index < ops.len() {
        // Find the next change at or after `index`.
        let mut first = index;
        while first < ops.len() && ops[first].0 == Op::Context {
            first += 1;
        }
        if first == ops.len() {
            break;
        }
        let start = first.saturating_sub(CONTEXT_LINES).max(index);
        // Extend while changes are separated by at most 2*CONTEXT.
        let mut last_change = first;
        let mut scan = first;
        while scan < ops.len() {
            if ops[scan].0 != Op::Context {
                last_change = scan;
            } else if scan - last_change > CONTEXT_LINES * 2 {
                break;
            }
            scan += 1;
        }
        let end = (last_change + 1 + CONTEXT_LINES).min(ops.len());
        ranges.push(start..end);
        index = end;
    }
    ranges
}

/// Render the hunks with `@@` headers; line numbers are counted from
/// the op stream, so headers are exact by construction.
fn render_hunks(path: &str, ops: &[(Op, &str)]) -> String {
    let ranges = hunk_ranges(ops);
    if ranges.is_empty() {
        return String::new();
    }
    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    for range in ranges {
        out.push_str(&hunk_header(ops, &range));
        for (op, line) in &ops[range] {
            let marker = match op {
                Op::Context => ' ',
                Op::Delete => '-',
                Op::Add => '+',
            };
            out.push(marker);
            out.push_str(line);
            out.push('\n');
            if out.len() > DIFF_OUTPUT_BYTES_MAX {
                out.push_str("... diff truncated ...\n");
                return out;
            }
        }
    }
    out
}

/// The `@@ -a,b +c,d @@` header for one hunk: starts are the 1-based
/// line numbers of the hunk's first op on each side (counted over all
/// preceding ops); a zero-count side reports the line before, per the
/// unified-diff convention.
fn hunk_header(ops: &[(Op, &str)], hunk: &std::ops::Range<usize>) -> String {
    let (mut old_no, mut new_no) = (1usize, 1usize);
    for (op, _) in &ops[..hunk.start] {
        match op {
            Op::Context => {
                old_no += 1;
                new_no += 1;
            }
            Op::Delete => old_no += 1,
            Op::Add => new_no += 1,
        }
    }
    let (mut old_count, mut new_count) = (0usize, 0usize);
    for (op, _) in &ops[hunk.clone()] {
        match op {
            Op::Context => {
                old_count += 1;
                new_count += 1;
            }
            Op::Delete => old_count += 1,
            Op::Add => new_count += 1,
        }
    }
    if old_count == 0 {
        old_no = old_no.saturating_sub(1);
    }
    if new_count == 0 {
        new_no = new_no.saturating_sub(1);
    }
    format!("@@ -{old_no},{old_count} +{new_no},{new_count} @@\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_texts_diff_empty() {
        assert_eq!(unified_diff("a.txt", "x\ny\n", "x\ny\n"), "");
    }

    #[test]
    fn single_line_change_is_one_hunk() {
        let out = unified_diff("a.txt", "one\ntwo\nthree\n", "one\nTWO\nthree\n");
        assert!(out.contains("--- a/a.txt"), "{out}");
        assert!(out.contains("-two"), "{out}");
        assert!(out.contains("+TWO"), "{out}");
        assert!(out.contains(" three"), "{out}");
        assert!(out.contains("@@ -1,3 +1,3 @@"), "{out}");
    }

    #[test]
    fn distant_changes_make_two_hunks() {
        let mut old = String::new();
        for i in 0..30 {
            old.push_str(&format!("line{i}\n"));
        }
        let new = old
            .replacen("line2\n", "CHANGED2\n", 1)
            .replacen("line27\n", "CHANGED27\n", 1);
        let out = unified_diff("f", &old, &new);
        assert_eq!(out.matches("@@ -").count(), 2, "{out}");
        assert!(out.contains("CHANGED2"), "{out}");
        assert!(out.contains("CHANGED27"), "{out}");
    }

    #[test]
    fn insert_and_delete_at_edges() {
        let out = unified_diff("f", "b\nc\n", "a\nb\nc\nd\n");
        assert!(out.contains("+a"), "{out}");
        assert!(out.contains("+d"), "{out}");
        let out = unified_diff("f", "a\nb\nc\n", "b\n");
        assert!(out.contains("-a"), "{out}");
        assert!(out.contains("-c"), "{out}");
    }

    #[test]
    fn pure_insertion_header_counts_both_sides() {
        let out = unified_diff("f", "a\nb\n", "a\nx\nb\n");
        assert!(out.contains("@@ -1,2 +1,3 @@"), "{out}");
    }

    #[test]
    fn binary_probe_rejects_nul_and_invalid_utf8() {
        assert!(looks_like_text(b"plain text\n"));
        assert!(!looks_like_text(b"a\0b"));
        assert!(!looks_like_text(&[0xff, 0xfe, 0x00]));
    }
}
