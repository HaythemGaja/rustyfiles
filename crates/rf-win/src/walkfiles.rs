//! Recursive file collection for the duplicate finder and the gallery:
//! every file under a root, via [`crate::listing::list_dir`]
//! (FindFirstFileExW: long-path safe, unlike `std::fs::read_dir`).
//! Reparse points (junctions, symlinks) are listed but never followed,
//! so a junction loop cannot recurse forever; unreadable folders are
//! skipped, not fatal (their count comes back for the caller's status
//! line). Pure collection: hashing/grouping lives in
//! `rf_core::duplicates`, the UI in rf-app.

use std::path::{Path, PathBuf};

use rf_core::{Entry, attrs};

/// Max recursion depth (a hostile junction loop is already stopped by
/// the reparse check; this caps genuinely deep trees).
pub const MAX_DEPTH: usize = 64;

/// Collect file paths under `root`. With `recursive` false only the
/// root's own files come back. `accept` filters files (`None` = all
/// files); directories are always descended into. `cancelled` is
/// polled per folder. Returns `(files, folders_skipped)`.
pub fn collect_files(
    root: &Path,
    recursive: bool,
    accept: Option<&dyn Fn(&Entry) -> bool>,
    cancelled: &dyn Fn() -> bool,
) -> (Vec<PathBuf>, usize) {
    let mut files = Vec::new();
    let mut skipped = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if cancelled() {
            break;
        }
        let mut batch_entries: Vec<Entry> = Vec::new();
        let r = crate::listing::list_dir(&dir, 512, cancelled, &mut |b| batch_entries.extend(b));
        if r.is_err() {
            skipped += 1;
            continue;
        }
        for e in batch_entries {
            if e.is_dir() {
                if recursive && depth < MAX_DEPTH && e.attrs & attrs::REPARSE_POINT == 0 {
                    stack.push((dir.join(&*e.name), depth + 1));
                }
            } else if accept.map_or(true, |f| f(&e)) {
                files.push(dir.join(&*e.name));
            }
        }
    }
    (files, skipped)
}

/// The duplicate finder's collection: every file under `root`
/// (recursive), no filter.
pub fn collect_all(root: &Path, cancelled: &dyn Fn() -> bool) -> (Vec<PathBuf>, usize) {
    collect_files(root, true, None, cancelled)
}
