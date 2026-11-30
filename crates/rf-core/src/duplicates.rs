//! Duplicate finder core: group files by size, then by a first-chunk
//! hash, then by full SHA-256. Pure file reading — no Windows APIs —
//! so it is testable on any platform. The caller (rf-win) walks the
//! folder and hands over the candidate paths; the UI (rf-app) shows
//! the groups and deletes only what the user confirms.
//!
//! Cost: a file is read fully only when another file shares its size
//! AND its first chunk. `FIRST_CHUNK` is 4 KiB: enough to separate
//! same-size files that merely share a header (e.g. photos from one
//! camera), cheap enough to read for every candidate.

use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// Bytes hashed in the cheap second pass.
pub const FIRST_CHUNK: usize = 4096;

/// One set of files with identical content.
#[derive(Debug, Clone)]
pub struct DuplicateGroup {
    /// Shared size in bytes.
    pub size: u64,
    /// Full SHA-256 of the content, lowercase hex.
    pub sha256: String,
    /// The files, sorted by path.
    pub files: Vec<PathBuf>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_first_chunk(path: &Path) -> io::Result<[u8; 32]> {
    let mut f = std::fs::File::open(path)?;
    let mut buf = [0u8; FIRST_CHUNK];
    let mut hasher = Sha256::new();
    // A short file hashes its whole content here; the full pass below
    // then agrees, so no group is lost (and none is invented: equal
    // first chunks still go through the full hash).
    let mut read = 0usize;
    while read < buf.len() {
        match f.read(&mut buf[read..])? {
            0 => break,
            n => read += n,
        }
    }
    hasher.update(&buf[..read]);
    Ok(hasher.finalize().into())
}

fn hash_full(path: &Path) -> io::Result<[u8; 32]> {
    let mut f = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 1 << 20];
    loop {
        match f.read(&mut buf)? {
            0 => break,
            n => hasher.update(&buf[..n]),
        }
    }
    Ok(hasher.finalize().into())
}

/// Find the duplicate groups among `paths`. Directories, unreadable
/// files and files that vanish mid-scan are skipped silently (the
/// caller walks live folders; a file deleted during the scan is not
/// an error). Groups come back largest first, files sorted by path;
/// a group always holds at least two files.
pub fn find_duplicates(paths: &[PathBuf]) -> Vec<DuplicateGroup> {
    // Pass 1: group by size.
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    for p in paths {
        let Ok(m) = std::fs::metadata(p) else {
            continue;
        };
        if !m.is_file() {
            continue;
        }
        by_size.entry(m.len()).or_default().push(p.clone());
    }
    let mut groups = Vec::new();
    for (size, mut candidates) in by_size.into_iter().filter(|(_, v)| v.len() > 1) {
        candidates.sort();
        // Pass 2: group by first-chunk hash.
        let mut by_chunk: HashMap<[u8; 32], Vec<PathBuf>> = HashMap::new();
        for p in candidates {
            let Ok(h) = hash_first_chunk(&p) else {
                continue;
            };
            by_chunk.entry(h).or_default().push(p);
        }
        for mut chunk_group in by_chunk.into_values().filter(|v| v.len() > 1) {
            chunk_group.sort();
            // Pass 3: group by full SHA-256.
            let mut by_full: HashMap<[u8; 32], Vec<PathBuf>> = HashMap::new();
            for p in chunk_group {
                let Ok(h) = hash_full(&p) else { continue };
                by_full.entry(h).or_default().push(p);
            }
            for (hash, mut files) in by_full.into_iter().filter(|(_, v)| v.len() > 1) {
                files.sort();
                groups.push(DuplicateGroup {
                    size,
                    sha256: hex(&hash),
                    files,
                });
            }
        }
    }
    // Largest first (the space to reclaim), then by first file name.
    groups.sort_by(|a, b| {
        b.size
            .cmp(&a.size)
            .then_with(|| a.files[0].cmp(&b.files[0]))
    });
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rf-dup-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::File::create(&p).unwrap().write_all(bytes).unwrap();
        p
    }

    #[test]
    fn groups_identical_files_only() {
        let d = tmpdir("basic");
        let a = write_file(&d, "a.txt", b"hello world");
        let b = write_file(&d, "b.txt", b"hello world");
        let c = write_file(&d, "c.txt", b"hello worle"); // same size, different content
        let e = write_file(&d, "e.txt", b"short");
        let f = write_file(&d, "f.txt", b"short");
        let _ = std::fs::create_dir(d.join("sub"));
        let groups = find_duplicates(&[
            a.clone(),
            b.clone(),
            c,
            e.clone(),
            f.clone(),
            d.join("sub"),
            d.join("missing.txt"),
        ]);
        assert_eq!(
            groups.len(),
            2,
            "two duplicate pairs, dirs and missing files skipped"
        );
        // Largest first: "hello world" (11) before "short" (5).
        assert_eq!(groups[0].files, vec![a, b]);
        assert_eq!(groups[0].size, 11);
        assert_eq!(groups[1].files, vec![e, f]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn same_size_same_prefix_differ_later() {
        // Same size AND same first 4 KiB, different tail: the full
        // hash must separate them (a first-chunk-only finder would
        // wrongly call them duplicates).
        let d = tmpdir("prefix");
        let mut head = vec![b'x'; FIRST_CHUNK];
        head.extend_from_slice(b"AAAA");
        let mut tail = vec![b'x'; FIRST_CHUNK];
        tail.extend_from_slice(b"BBBB");
        let a = write_file(&d, "a.bin", &head);
        let b = write_file(&d, "b.bin", &tail);
        let c = write_file(&d, "c.bin", &head);
        let groups = find_duplicates(&[a.clone(), b, c.clone()]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files, vec![a, c]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn empty_files_are_duplicates() {
        let d = tmpdir("empty");
        let a = write_file(&d, "a.txt", b"");
        let b = write_file(&d, "b.txt", b"");
        let c = write_file(&d, "c.txt", b"x");
        let groups = find_duplicates(&[a.clone(), b.clone(), c]);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files, vec![a, b]);
        assert_eq!(groups[0].size, 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn no_duplicates_no_groups() {
        let d = tmpdir("none");
        let a = write_file(&d, "a.txt", b"one");
        let b = write_file(&d, "b.txt", b"two!");
        let groups = find_duplicates(&[a, b]);
        assert!(groups.is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }
}
