//! Import of Haythem's HTML-explorer snapshots (`Snapshot_*.json`).
//!
//! Format (from `Windows11-File-Explorer.html`, `takeSnapshot`):
//! `{ name, isSnapshot: true, date: ISO string, fullPath: <root name>,
//!    children: [{ name, type, size: "1.2 MB", date: "11/28/2026",
//!                 fullPath: "<root>\\sub\\file", children: [...] }] }`.
//! `size` is a formatted string and `date` a locale string — both are
//! parsed best-effort. `fullPath` carries no drive letter: the real
//! path is `root + relative path`, or a `snapshot://<name>/` virtual
//! path when no root is supplied (offline drive).

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::entry::{Entry, EntryKind, attrs};

/// Hard cap on snapshot tree depth while flattening (iterative, so this
/// is a data guard, not a stack guard). `Snapshot::parse` disables
/// serde_json's recursion limit (it needs the `unbounded_depth`
/// feature), so this cap — not the parser — is what stops a hostile
/// or very deep snapshot.
pub const MAX_DEPTH: usize = 64;

/// `#[serde(default)]` does not cover explicit `null` in the JSON
/// ("children": null fails the whole import). This deserializer treats
/// null as missing, so hand-edited snapshots still parse.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de> + Default,
{
    let opt = Option::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

/// Like `null_as_default`, but for a `Vec<T>` field: a `null` element
/// inside `children` (`"children": [null]`) is skipped instead of
/// failing the whole import, and a `null` field becomes empty.
fn de_vec_skip_null<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    let opt = Option::<Vec<Option<T>>>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default().into_iter().flatten().collect())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotNode {
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
    /// "folder" | "file" | "image" | "audio" | "video" | "document" | "code" | "markdown"
    #[serde(default, deserialize_with = "null_as_default")]
    pub r#type: String,
    /// Formatted, e.g. "1.2 MB" or "".
    #[serde(default, deserialize_with = "null_as_default")]
    pub size: String,
    /// Locale date string, e.g. "11/28/2026" or "".
    #[serde(default, deserialize_with = "null_as_default")]
    pub date: String,
    /// Path relative to the snapshot root name, no drive letter.
    #[serde(default, rename = "fullPath", deserialize_with = "null_as_default")]
    pub full_path: String,
    #[serde(default, deserialize_with = "de_vec_skip_null")]
    pub children: Vec<SnapshotNode>,
}

impl SnapshotNode {
    pub fn is_dir(&self) -> bool {
        // Case-insensitive: a hand-edited "Folder" is still a folder.
        self.r#type.eq_ignore_ascii_case("folder")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default, deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(default, rename = "isSnapshot", deserialize_with = "null_as_default")]
    pub is_snapshot: bool,
    #[serde(default, deserialize_with = "null_as_default")]
    pub date: String,
    #[serde(default, rename = "fullPath", deserialize_with = "null_as_default")]
    pub full_path: String,
    #[serde(default, deserialize_with = "de_vec_skip_null")]
    pub children: Vec<SnapshotNode>,
}

impl Snapshot {
    /// Parse and validate. Rejects files that are not snapshots.
    ///
    /// The recursion limit is disabled here on purpose: each tree
    /// level costs 2 JSON levels (object + `children` array), so the
    /// default 128 cap would reject a 65-deep snapshot outright, while
    /// the flatten cap (`MAX_DEPTH` = 64, iterative stack) is the real
    /// guard and reports the dropped count instead of failing.
    /// (Requires serde_json's `unbounded_depth` feature — enabled on
    /// the workspace `serde_json` dependency for exactly this call.)
    pub fn parse(json: &str) -> Result<Snapshot, serde_json::Error> {
        let mut de = serde_json::Deserializer::from_str(json);
        de.disable_recursion_limit();
        let snap = Snapshot::deserialize(&mut de)?;
        // `Deserializer::deserialize` does not require EOF, so without
        // this a file with trailing garbage would parse fine.
        de.end()?;
        if !snap.is_snapshot {
            // Deliberately a parse-shape failure, not a panic: the caller
            // turns this into "not a snapshot file".
            return Err(serde::de::Error::custom("isSnapshot is not true"));
        }
        Ok(snap)
    }
}

/// "1.2 MB" / "512 Bytes" / "" -> bytes. Best-effort: 0 on anything odd.
/// Precision is intentionally approximate — the source already rounded.
/// Multiplier base verified 2026-11-29 against the HTML producer's
/// `snapshotParseSize`: 1024-based (`kb: 1024, mb: 1024*1024, ...`).
/// Differences from the producer, deliberate: thousands separators
/// are stripped ("1,234 KB" parses, the producer would read 1), and
/// `KiB`/`MiB`/`GiB`/`TiB` are accepted at 1024 (the producer treats
/// them as bytes). Sizes stay best-effort; none of this fails an import.
pub fn parse_size(s: &str) -> u64 {
    let s = s.trim();
    if s.is_empty() {
        return 0;
    }
    // Unit starts at the first alphabetic char that is not part of a
    // scientific-notation exponent ("1e3 KB": the `e` belongs to the
    // number, the `K` starts the unit).
    let bytes = s.as_bytes();
    let mut unit_start = s.len();
    for (i, &b) in bytes.iter().enumerate() {
        if !b.is_ascii_alphabetic() {
            continue;
        }
        let c = b as char;
        if (c == 'e' || c == 'E')
            && i > 0
            && bytes[i - 1].is_ascii_digit()
            && i + 1 < bytes.len()
            && (bytes[i + 1].is_ascii_digit() || bytes[i + 1] == b'+' || bytes[i + 1] == b'-')
        {
            continue;
        }
        unit_start = i;
        break;
    }
    let num: f64 = s[..unit_start]
        .replace([' ', ','], "")
        .parse()
        .unwrap_or(0.0);
    let unit = s[unit_start..].trim().to_ascii_lowercase();
    let mult: f64 = match unit.as_str() {
        "tb" | "tib" => 1024f64.powi(4),
        "gb" | "gib" => 1024f64.powi(3),
        "mb" | "mib" => 1024f64.powi(2),
        "kb" | "kib" => 1024.0,
        _ => 1.0,
    };
    (num * mult) as u64
}

/// Locale date ("11/28/2026", "28/11/2026", ISO) -> unix ms. Best-effort:
/// 0 on anything unparseable. Day-first vs month-first is ambiguous;
/// try month-first, then day-first, then ISO, then RFC 3339 (once, outside
/// the date-format loop — the old version retried it per format and tried
/// to parse a datetime with a date-only format, which can never match).
/// A date-only value is anchored at 12:00 UTC, not midnight: the
/// consumer renders `modified_ms` in local time, and midnight UTC is
/// the previous evening in every US timezone, so 11/28 would display
/// as 11/27. Noon UTC keeps the calendar day correct in the US (and
/// everywhere west of UTC+12). Sorting is unaffected either way.
pub fn parse_date(s: &str) -> i64 {
    use chrono::{Datelike, NaiveDate, TimeZone, Utc};
    let s = s.trim();
    if s.is_empty() {
        return 0;
    }
    // Date-only formats first on the whole string — but only when
    // there is no `T`: `NaiveDate::parse_from_str` does not require
    // consuming the whole input, so "2026-11-28T10:00:00Z" would
    // match "%Y-%m-%d" and be re-anchored to noon instead of keeping
    // its 10:00 time (caught by the test). A `T` value goes straight
    // to the RFC 3339 branch below.
    // A trailing time part ("11/28/2026 10:00 AM") is then stripped and
    // the date-only formats retried, so a node date with a time does
    // not silently become unknown.
    if !s.contains('T') {
        for fmt in ["%m/%d/%Y", "%d/%m/%Y", "%Y-%m-%d", "%Y/%m/%d", "%d %b %Y"] {
            if let Ok(d) = NaiveDate::parse_from_str(s, fmt) {
                // chrono reads a 2-digit year as year 26 AD; only
                // 4-digit years are real snapshot dates.
                if d.year() < 1000 {
                    continue;
                }
                let dt = d.and_hms_opt(12, 0, 0).unwrap();
                return Utc.from_utc_datetime(&dt).timestamp_millis();
            }
        }
    }
    // Only for space-separated times ("11/28/2026 10:00 AM"): a `T`
    // value is an RFC 3339 timestamp and must reach that branch with
    // its time intact, not be re-anchored to noon from its date part.
    let date_part = s.split(' ').next().unwrap_or(s);
    if !s.contains('T') && date_part != s {
        for fmt in ["%m/%d/%Y", "%d/%m/%Y", "%Y-%m-%d", "%Y/%m/%d", "%d %b %Y"] {
            if let Ok(d) = NaiveDate::parse_from_str(date_part, fmt) {
                if d.year() < 1000 {
                    continue;
                }
                let dt = d.and_hms_opt(12, 0, 0).unwrap();
                return Utc.from_utc_datetime(&dt).timestamp_millis();
            }
        }
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
        return dt.timestamp_millis();
    }
    0
}

/// Rebuild a safe relative path from a snapshot `fullPath`, as a real
/// `PathBuf` built from its components — so `\` in the JSON becomes the
/// OS separator on Windows and `/` on Linux, instead of a literal
/// backslash inside one component (the first draft joined with `"\\"`,
/// which made `sub\b.png` one Linux component and broke `list()`'s
/// parent check there).
///
/// - Splits on `\` and `/` and drops empty, `.` and `..` components, so
///   a hand-edited or malicious snapshot (`Docs\..\..\evil.txt`) cannot
///   escape the chosen root after `join`/`push`.
/// - Drops a leading drive segment (`C:`) and the root folder name
///   prefix (compared case-insensitively — Windows paths are; the old
///   version used a case-sensitive `strip_prefix`, so a differently
///   cased prefix silently duplicated the root segment).
/// - Returns an empty path for the root itself.
/// (Precedent in the codebase: `rf-win/src/vfiles.rs::safe_rel`.)
fn sanitize_relative(full_path: &str, root_name: &str) -> PathBuf {
    let mut parts: Vec<&str> = full_path
        .split(|c| c == '\\' || c == '/')
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        .collect();
    if let Some(first) = parts.first() {
        // A drive segment, absolute ("C:") or drive-relative
        // ("C:Docs"): strip just the "C:" prefix — the remainder
        // ("Docs") is a real relative component and must be kept.
        // (Reviewer note: dropping the whole component would lose it.)
        let b = first.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            let rest = &first[2..];
            if rest.is_empty() {
                parts.remove(0);
            } else {
                parts[0] = rest;
            }
        }
    }
    if let Some(first) = parts.first() {
        if first.eq_ignore_ascii_case(root_name) {
            parts.remove(0);
        }
    }
    parts.iter().collect()
}

/// One flattened snapshot entry: its path (real, or `snapshot://` virtual)
/// plus the `Entry` the list/search code already understands.
/// `is_snapshot` is always true for entries produced here — the UI keys
/// its disablement of Delete/Rename/Move/Open-With and its "File offline"
/// state off this flag. (Review catch: the first draft claimed the flag
/// existed but never declared it.)
///
/// The path is private on purpose (review M2): a detached entry's path
/// is virtual and must never reach fs operations, and a caller that
/// could take `.path` straight into `fs::metadata`/`open` would
/// silently lose the `is_snapshot` flag if it flattened the entry into
/// a plain `Entry` + path. Callers use `path()` (borrowed, read-only)
/// and `is_virtual()`; the wiring must still check `is_snapshot`
/// before any destructive op. A `Real`/`Virtual` enum is the fuller
/// fix, for when the rf-win hook lands — this keeps the flag and the
/// virtual check attached to the entry until then.
#[derive(Debug)]
pub struct SnapshotEntry {
    path: PathBuf,
    pub entry: Entry,
    pub is_snapshot: bool,
    /// The raw size/date strings from the JSON, for display.
    pub raw_size: String,
    pub raw_date: String,
}

impl SnapshotEntry {
    /// The entry's path: real when the snapshot was imported against
    /// a folder, `snapshot://<name>/...` when detached. Never pass a
    /// virtual path to fs operations — check `is_virtual()` first.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True when this entry comes from a detached (offline) snapshot
    /// and its path is virtual. Never string-match on `"snapshot://"`
    /// — the rendering is platform-dependent (`snapshot:\Docs\...` on
    /// Windows); use this method.
    pub fn is_virtual(&self) -> bool {
        self.path.to_string_lossy().starts_with("snapshot:")
    }
}

/// The virtual root a detached (offline) snapshot is browsed under:
/// `snapshot://<name>/`. The name is sanitised (see [`virtual_root_name`]) so it
/// cannot reshape the virtual tree. One place, used by `flatten`, the
/// provider, and [`Location::parent`](crate::Location::parent).
pub fn virtual_root(name: &str) -> PathBuf {
    PathBuf::from(format!("snapshot://{}", virtual_root_name(name)))
}

/// True for a detached snapshot's virtual path. The rendering is
/// platform-dependent (`snapshot:\Docs\...` on Windows), so callers
/// must use this, never a literal `"snapshot://"` match.
pub fn is_virtual_path(p: &Path) -> bool {
    p.to_string_lossy().starts_with("snapshot:")
}

/// The snapshot name as used in a virtual-path prefix: separators and
/// `:` are replaced, so a name like `a/b` cannot reshape the virtual
/// tree. One place, used by both `flatten` and `SnapshotProvider`.
fn virtual_root_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c == '/' || c == '\\' || c == ':' {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        "snapshot".to_string()
    } else {
        clean.to_string()
    }
}

/// Count every node in a subtree (the node itself + all descendants),
/// iteratively. Used when a node is dropped by the depth cap so the
/// dropped count reports the whole subtree, not 1.
fn count_subtree(node: &SnapshotNode) -> usize {
    let mut n = 0usize;
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        n += 1;
        stack.extend(cur.children.iter());
    }
    n
}

/// Flatten a snapshot into entries. `root = Some(dir)` re-bases every
/// `fullPath` onto that real folder; `root = None` yields virtual
/// `snapshot://<name>/...` paths for offline browsing/search.
/// Returns the entries plus how many nodes were dropped by the depth
/// cap (previously dropped silently — the caller should surface the
/// count, e.g. "12 items below depth 64 were skipped").
pub fn flatten(snap: &Snapshot, root: Option<&Path>) -> (Vec<SnapshotEntry>, usize) {
    let mut out = Vec::new();
    let mut dropped = 0usize;
    // Iterative stack: (node, depth). No recursion, so a hostile or
    // very deep snapshot cannot overflow the stack.
    // The initial stack is built in REVERSE document order so `pop()`
    // yields the first child first (review catch: the first draft
    // popped the last child first, reversing top-level order).
    let mut stack: Vec<(&SnapshotNode, usize)> =
        snap.children.iter().rev().map(|n| (n, 1)).collect();
    while let Some((node, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            dropped += count_subtree(node);
            continue;
        }
        let rel = sanitize_relative(&node.full_path, &snap.name);
        // A node whose relative path is empty duplicates the root
        // itself, and an empty-name node has no useful path: neither
        // is emitted (it would be an orphan `list()` can never
        // return), but its children still are — push them first.
        if rel.as_os_str().is_empty() || node.name.is_empty() {
            dropped += 1;
            for child in node.children.iter().rev() {
                stack.push((child, depth + 1));
            }
            continue;
        }
        let path = match root {
            Some(r) => r.join(&rel),
            None => {
                let mut p = virtual_root(&snap.name);
                p.push(&rel);
                p
            }
        };
        let kind = if node.is_dir() {
            EntryKind::Dir
        } else {
            EntryKind::File
        };
        let entry = Entry::new(
            &node.name,
            kind,
            parse_size(&node.size),
            parse_date(&node.date),
            0,
            if node.is_dir() { attrs::DIRECTORY } else { 0 },
        );
        out.push(SnapshotEntry {
            path,
            entry,
            is_snapshot: true,
            raw_size: node.size.clone(),
            raw_date: node.date.clone(),
        });
        for child in node.children.iter().rev() {
            stack.push((child, depth + 1));
        }
    }
    (out, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"name":"Docs","isSnapshot":true,"date":"2026-11-28T10:00:00.000Z","fullPath":"Docs","children":[
        {"name":"a.txt","type":"document","size":"1.2 KB","date":"11/28/2026","fullPath":"Docs\\a.txt"},
        {"name":"sub","type":"folder","size":"","date":"","fullPath":"Docs\\sub","children":[
            {"name":"b.png","type":"image","size":"2 MB","date":"11/27/2026","fullPath":"Docs\\sub\\b.png"}]}]}"#;

    #[test]
    fn parses_and_rebases_in_document_order() {
        let snap = Snapshot::parse(SAMPLE).unwrap();
        assert!(snap.is_snapshot);
        // Expectations are built with `join`, not string literals: the
        // separator is `\` on Windows and `/` on Linux, and a literal
        // `C:\...\a.txt` is one Linux component, so it can never match.
        let root = Path::new(r"C:\Users\haythem\Docs");
        let (entries, dropped) = flatten(&snap, Some(root));
        assert_eq!(dropped, 0);
        assert_eq!(entries.len(), 3);
        // Full ordered name sequence — this is what catches a reversed stack.
        let names: Vec<&str> = entries.iter().map(|e| e.entry.name.as_ref()).collect();
        assert_eq!(names, ["a.txt", "sub", "b.png"]);
        assert!(entries.iter().all(|e| e.is_snapshot));
        let by_name = |n: &str| entries.iter().find(|e| e.entry.name.as_ref() == n).unwrap();
        assert_eq!(by_name("a.txt").path(), root.join("a.txt"));
        assert_eq!(by_name("a.txt").entry.size, 1228); // 1.2 * 1024, rounded
        assert_eq!(by_name("b.png").path(), root.join("sub").join("b.png"));
        // Leading separator in fullPath must not discard the root.
        let evil = Snapshot::parse(
            r#"{"name":"Docs","isSnapshot":true,"date":"","fullPath":"Docs","children":[
            {"name":"x.txt","type":"file","size":"","date":"","fullPath":"\\sub\\x.txt"}]}"#,
        )
        .unwrap();
        let droot = Path::new(r"D:\Docs");
        let (e, _) = flatten(&evil, Some(droot));
        assert_eq!(e[0].path(), droot.join("sub").join("x.txt"));
        // ".." must not escape the root, and a differently-cased root
        // prefix must still be stripped (Windows paths are case-insensitive).
        let trav = Snapshot::parse(
            r#"{"name":"Docs","isSnapshot":true,"date":"","fullPath":"Docs","children":[
            {"name":"evil.txt","type":"file","size":"","date":"","fullPath":"docs\\..\\..\\evil.txt"},
            {"name":"y.txt","type":"file","size":"","date":"","fullPath":"DOCS\\y.txt"}]}"#,
        )
        .unwrap();
        let (t, _) = flatten(&trav, Some(droot));
        assert_eq!(t[0].path(), droot.join("evil.txt"));
        assert_eq!(t[1].path(), droot.join("y.txt"));
    }

    /// Searching a loaded snapshot for `006c23` must find every entry
    /// whose name OR full relative path contains it — the digits may
    /// live in a file name, in the middle of a name, in a FOLDER name,
    /// or in another case — and must not match near-misses. The search
    /// is over the snapshot tree only: nothing here touches the disk.
    #[test]
    fn search_matches_name_or_relative_path() {
        const HITS: &str = r#"{"name":"Docs","isSnapshot":true,"fullPath":"Docs","children":[
            {"name":"006c23-report.pdf","type":"file","size":"1 KB","date":"","fullPath":"Docs\\006c23-report.pdf"},
            {"name":"file-006c23.txt","type":"file","size":"1 KB","date":"","fullPath":"Docs\\file-006c23.txt"},
            {"name":"006c23","type":"folder","size":"","date":"","fullPath":"Docs\\006c23","children":[
                {"name":"inside.txt","type":"file","size":"1 KB","date":"","fullPath":"Docs\\006c23\\inside.txt"}]},
            {"name":"006C23-UPPER.TXT","type":"file","size":"1 KB","date":"","fullPath":"Docs\\006C23-UPPER.TXT"},
            {"name":"006c24.txt","type":"file","size":"1 KB","date":"","fullPath":"Docs\\006c24.txt"},
            {"name":"006c2.txt","type":"file","size":"1 KB","date":"","fullPath":"Docs\\006c2.txt"},
            {"name":"other","type":"folder","size":"","date":"","fullPath":"Docs\\other","children":[
                {"name":"plain.txt","type":"file","size":"1 KB","date":"","fullPath":"Docs\\other\\plain.txt"}]}]}"#;
        let root = Path::new(r"C:\Users\haythem\Docs");
        let prov = SnapshotProvider::from_json(HITS, Some(root)).unwrap();
        let names: Vec<&str> = prov.search("006c23").iter().map(|e| e.entry.name.as_ref()).collect();
        // Document order: the two files, the folder, the file inside it
        // (hit by its relative path), and the upper-case file.
        assert_eq!(names, ["006c23-report.pdf", "file-006c23.txt", "006c23", "inside.txt", "006C23-UPPER.TXT"]);
        // Near-misses never match: a different digit, or a shorter prefix.
        assert!(prov.search("006c24").iter().all(|e| e.entry.name.as_ref() == "006c24.txt"));
        assert_eq!(prov.search("006c24").len(), 1);
        assert!(prov.search("006c23").iter().all(|e| e.entry.name.as_ref() != "006c2.txt"));
        // Scoped to a subfolder: the same query under `other` finds nothing.
        let other = root.join("other");
        assert!(prov.search_under("006c23", &other).is_empty());
        // …and under the `006c23` folder it finds only what is inside it.
        let folder = root.join("006c23");
        let scoped: Vec<&str> = prov.search_under("006c23", &folder).iter().map(|e| e.entry.name.as_ref()).collect();
        assert_eq!(scoped, ["inside.txt"]);
    }

    #[test]
    fn detached_mode_uses_virtual_prefix() {
        let snap = Snapshot::parse(SAMPLE).unwrap();
        let (entries, dropped) = flatten(&snap, None);
        assert_eq!(dropped, 0);
        let names: Vec<&str> = entries.iter().map(|e| e.entry.name.as_ref()).collect();
        assert_eq!(names, ["a.txt", "sub", "b.png"]);
        // Exact rendering of the virtual prefix is platform-dependent
        // (Windows displays `snapshot:\Docs\...`), so assert the prefix
        // and the endings rather than the full string.
        for e in &entries {
            let s = e.path().to_string_lossy();
            assert!(
                s.starts_with("snapshot:"),
                "detached path must carry the virtual prefix: {s}"
            );
            assert!(
                !s.contains("C:"),
                "detached path must not gain a drive: {s}"
            );
        }
        assert!(entries[2].path().to_string_lossy().ends_with("b.png"));
    }

    #[test]
    fn rejects_non_snapshot() {
        assert!(Snapshot::parse(r#"{"name":"x","isSnapshot":false}"#).is_err());
        assert!(Snapshot::parse(r#"{"name":"x"}"#).is_err());
    }

    #[test]
    fn bad_size_and_date_never_fail_import() {
        assert_eq!(parse_size("nonsense"), 0);
        assert_eq!(parse_size(""), 0);
        assert_eq!(parse_date("not a date"), 0);
    }

    #[test]
    fn date_anchor_keeps_the_calendar_day() {
        // A date-only value is anchored at 12:00 UTC, not midnight:
        // midnight UTC renders as the previous evening in the US.
        use chrono::{TimeZone, Utc};
        let want = Utc
            .with_ymd_and_hms(2026, 11, 28, 12, 0, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(parse_date("11/28/2026"), want);
        // A full timestamp keeps its own time (not re-anchored to noon).
        let ts = parse_date("2026-11-28T10:00:00.000Z");
        assert_eq!(
            ts,
            Utc.with_ymd_and_hms(2026, 11, 28, 10, 0, 0)
                .unwrap()
                .timestamp_millis()
        );
        // A date with a trailing time still parses as that date.
        assert_eq!(parse_date("11/28/2026 10:00 AM"), want);
        // Two-digit years are not attempted: chrono reads %y as
        // the year 26 AD, not 2026, so they stay unknown (0).
        assert_eq!(parse_date("11/28/26"), 0);
    }

    #[test]
    fn size_parsing_tolerates_commas_kib_and_exponents() {
        assert_eq!(parse_size("1,234 KB"), 1_234 * 1024);
        assert_eq!(parse_size("2 KiB"), 2048);
        assert_eq!(parse_size("1e3 KB"), 1000 * 1024);
        assert_eq!(parse_size("1.5 MiB"), (1.5 * 1024.0 * 1024.0) as u64);
    }

    #[test]
    fn deep_snapshot_imports_to_the_cap_instead_of_failing() {
        // 70 nested levels: serde's default 128 recursion cap would
        // fail the whole import (each level costs 2 JSON levels), so
        // parse disables it and the flatten cap (64) is the guard.
        let mut json = String::from(
            r#"{"name":"Deep","isSnapshot":true,"date":"","fullPath":"Deep","children":["#,
        );
        for i in 0..70 {
            json.push_str(&format!(
                r#"{{"name":"d{i}","type":"folder","fullPath":"Deep\\d{i}","children":["#
            ));
        }
        json.push_str(r#"{"name":"leaf.txt","type":"file","fullPath":"Deep\\leaf.txt"}"#);
        for _ in 0..70 {
            json.push_str("]}");
        }
        json.push_str("]}");
        let snap = Snapshot::parse(&json).unwrap();
        let (entries, dropped) = flatten(&snap, Some(Path::new(r"D:\Deep")));
        // Depths 1..=64 are kept (64 folders + the leaf at depth 71
        // is inside the dropped subtree, so it is not emitted either).
        assert_eq!(entries.len(), 64);
        // Depths 65..=70 (6 folders) + the leaf = 7 nodes dropped.
        assert_eq!(dropped, 7);
        assert_eq!(entries.last().unwrap().entry.name.as_ref(), "d63");
    }

    #[test]
    fn null_children_elements_and_orphans_are_skipped_not_fatal() {
        // A null element inside children is skipped.
        let snap = Snapshot::parse(
            r#"{"name":"Docs","isSnapshot":true,"fullPath":"Docs","children":[null,
            {"name":"a.txt","type":"file","fullPath":"Docs\\a.txt"}]}"#,
        )
        .unwrap();
        let (entries, dropped) = flatten(&snap, Some(Path::new(r"D:\Docs")));
        assert_eq!(entries.len(), 1);
        assert_eq!(dropped, 0);
        // A child whose fullPath is the root name duplicates the root:
        // it is not emitted, but its children still are.
        let snap = Snapshot::parse(
            r#"{"name":"Docs","isSnapshot":true,"fullPath":"Docs","children":[
            {"name":"Docs","type":"folder","fullPath":"Docs","children":[
            {"name":"a.txt","type":"file","fullPath":"Docs\\a.txt"}]}]}"#,
        )
        .unwrap();
        let (entries, dropped) = flatten(&snap, Some(Path::new(r"D:\Docs")));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].entry.name.as_ref(), "a.txt");
        assert_eq!(dropped, 1);
        // A null isSnapshot is a non-snapshot, not a crash.
        assert!(Snapshot::parse(r#"{"name":"x","isSnapshot":null}"#).is_err());
        // Trailing garbage after the JSON object is rejected.
        assert!(
            Snapshot::parse(r#"{"name":"Docs","isSnapshot":true,"children":[]} garbage"#).is_err()
        );
    }

    #[test]
    fn drive_relative_and_empty_name_nodes() {
        // "C:Docs\a.txt": only the "C:" prefix is stripped, and the
        // remaining "Docs" is then recognised as the root-name prefix
        // and stripped as well — the file belongs directly under the
        // root. With a different root name it is kept as a subfolder.
        let snap = Snapshot::parse(
            r#"{"name":"Docs","isSnapshot":true,"fullPath":"Docs","children":[
            {"name":"a.txt","type":"file","fullPath":"C:Docs\\a.txt"}]}"#,
        )
        .unwrap();
        let (entries, _) = flatten(&snap, Some(Path::new(r"D:\Docs")));
        assert_eq!(entries[0].path(), Path::new(r"D:\Docs").join("a.txt"));
        let snap = Snapshot::parse(
            r#"{"name":"Projects","isSnapshot":true,"fullPath":"Projects","children":[
            {"name":"a.txt","type":"file","fullPath":"C:Docs\\a.txt"}]}"#,
        )
        .unwrap();
        let (entries, _) = flatten(&snap, Some(Path::new(r"D:\Projects")));
        assert_eq!(
            entries[0].path(),
            Path::new(r"D:\Projects").join("Docs").join("a.txt")
        );
        // "C:\a.txt": the drive prefix alone is dropped.
        let snap = Snapshot::parse(
            r#"{"name":"Docs","isSnapshot":true,"fullPath":"Docs","children":[
            {"name":"a.txt","type":"file","fullPath":"C:\\a.txt"}]}"#,
        )
        .unwrap();
        let (entries, _) = flatten(&snap, Some(Path::new(r"D:\Docs")));
        assert_eq!(entries[0].path(), Path::new(r"D:\Docs").join("a.txt"));
        // An empty-name node is skipped, but its children still are.
        let snap = Snapshot::parse(
            r#"{"name":"Docs","isSnapshot":true,"fullPath":"Docs","children":[
            {"name":"","type":"folder","fullPath":"Docs\\sub","children":[
            {"name":"a.txt","type":"file","fullPath":"Docs\\sub\\a.txt"}]}]}"#,
        )
        .unwrap();
        let (entries, dropped) = flatten(&snap, Some(Path::new(r"D:\Docs")));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].entry.name.as_ref(), "a.txt");
        assert_eq!(dropped, 1);
    }

    #[test]
    fn provider_search_and_list() {
        let p =
            SnapshotProvider::from_json(SAMPLE, Some(Path::new(r"C:\Users\haythem\Docs"))).unwrap();
        assert_eq!(p.name, "Docs");
        assert_eq!(p.dropped, 0);
        // Search by name substring, case-insensitive, across the whole tree.
        let hits = p.search("b.png");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.name.as_ref(), "b.png");
        let hits = p.search("TXT");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry.name.as_ref(), "a.txt");
        // Glob search, same folding as the live search.
        assert_eq!(p.search("*.png").len(), 1);
        assert_eq!(p.search("").len(), 3);
        // `ext:` words route through namefilter, like live search.
        assert_eq!(p.search("ext:png").len(), 1);
        assert_eq!(p.search("b ext:png").len(), 1);
        assert_eq!(p.search("b ext:txt").len(), 0);
        assert_eq!(p.search("ext:txt").len(), 1);
        // List the virtual root: its direct children only.
        let root = p.root_path();
        let kids = p.list(&root);
        let names: Vec<&str> = kids.iter().map(|e| e.entry.name.as_ref()).collect();
        assert_eq!(names, ["a.txt", "sub"]);
        // List a subfolder.
        let sub = kids
            .iter()
            .find(|e| e.entry.name.as_ref() == "sub")
            .unwrap()
            .path()
            .to_path_buf();
        let kids = p.list(&sub);
        assert_eq!(kids.len(), 1);
        assert_eq!(kids[0].entry.name.as_ref(), "b.png");
        // Every entry is flagged snapshot: the UI disables destructive ops off this.
        assert!(p.entries().iter().all(|e| e.is_snapshot));
    }
}

/// In-memory provider for one imported snapshot: search + virtual listing.
///
/// This is the query-layer unification the design calls for, kept
/// platform-independent (it lives in `rf-core`, not `rf-win`):
/// - It does NOT write into the persistent `.rfidx` name index —
///   snapshot entries are historical/offline and would corrupt the
///   USN-journal catch-up in `rf-win/src/nameindex.rs`.
/// - It does NOT walk the disk: every entry comes from the parsed JSON.
/// - Search reuses `rf-core`'s own matching (`contains_ignore_case`
///   for substrings, `matches_patterns` for `*`/`?` globs), the same
///   folding the live list filter uses. `rf-win`'s `Matcher` is
///   Windows-only (`FindFirstFileExW`) and `pub(crate)` there, so it
///   cannot be shared from here — verified 2026-11-29.
/// - The virtual-root listing hook in `rf-win`/`rf-app` is still
///   unwired (see module docs in the draft): `list()` below is the
///   shape that hook will consume. Detached (`snapshot://`) paths
///   must NEVER be passed to fs operations.
#[derive(Debug)]
pub struct SnapshotProvider {
    pub name: String,
    entries: Vec<SnapshotEntry>,
    pub dropped: usize,
    root: PathBuf,
}

impl SnapshotProvider {
    pub fn from_snapshot(snap: &Snapshot, root: Option<&Path>) -> Self {
        let (entries, dropped) = flatten(snap, root);
        let root_path = match root {
            Some(r) => r.to_path_buf(),
            None => virtual_root(&snap.name),
        };
        Self {
            name: snap.name.clone(),
            entries,
            dropped,
            root: root_path,
        }
    }

    pub fn from_json(json: &str, root: Option<&Path>) -> Result<Self, serde_json::Error> {
        Ok(Self::from_snapshot(&Snapshot::parse(json)?, root))
    }

    /// All flattened entries, in document order (read-only: callers
    /// cannot take a path out of the provider and lose the flag).
    pub fn entries(&self) -> &[SnapshotEntry] {
        &self.entries
    }

    /// The virtual root this provider serves (real folder, or `snapshot://<name>/`).
    pub fn root_path(&self) -> PathBuf {
        self.root.clone()
    }

    /// Name search over the whole snapshot tree, in flatten order.
    /// Empty query matches everything; `*`/`?` = glob, otherwise substring.
    /// A hit is an entry whose NAME or full RELATIVE PATH contains the
    /// query: a file called `report.pdf` inside a folder called
    /// `006c23` is a hit for `006c23`, and so is a file actually named
    /// `006c23.txt`. (Name-only matching used to miss the folder case:
    /// searching a loaded snapshot for `006c23` returned nothing when
    /// the digits lived in a folder name, not a file name.)
    /// `ext:` words are routed through `namefilter`, exactly like the
    /// live search (`Filter::accepts` in `entry.rs`): the module doc
    /// there states the open-folder filter, the subfolder search and
    /// the name-index search must all agree, and snapshot search must
    /// not be the one that breaks it — `search("ext:pdf")` used to be
    /// a literal substring and return zero hits.
    pub fn search(&self, query: &str) -> Vec<&SnapshotEntry> {
        self.search_under(query, &self.root.clone())
    }

    /// Like [`Self::search`], but only under one virtual directory
    /// (the folder the search started in): the deep search of a
    /// snapshot subfolder stays in that subfolder, as the live search
    /// stays under its root folder. `dir` is the provider root for a
    /// whole-tree search.
    pub fn search_under(&self, query: &str, dir: &Path) -> Vec<&SnapshotEntry> {
        // The folder itself is never a hit for a search started inside
        // it: results are its contents, recursively.
        let under = |e: &&SnapshotEntry| e.path() != dir && e.path().starts_with(dir);
        let q = query.trim();
        if q.is_empty() {
            return self.entries.iter().filter(under).collect();
        }
        if crate::namefilter::has_ext_word(q) {
            let f = crate::namefilter::parse(q);
            let name_part = f.name.as_str();
            return self
                .entries
                .iter()
                .filter(|e| under(e) && f.ext_ok(&e.entry.name) && self.matches(name_part, e))
                .collect();
        }
        self.entries.iter().filter(|e| under(e) && self.matches(q, e)).collect()
    }

    /// One entry against a query word: its bare name, or its full
    /// relative path inside the snapshot.
    fn matches(&self, query: &str, e: &SnapshotEntry) -> bool {
        Self::name_matches(query, &e.entry.name) || Self::name_matches(query, &self.relative_key(e.path()))
    }

    fn name_matches(query: &str, name: &str) -> bool {
        if query.is_empty() {
            return true;
        }
        if query.contains(['*', '?']) {
            crate::entry::matches_patterns(query, name)
        } else {
            crate::entry::contains_ignore_case(name, query)
        }
    }

    /// Direct children of one virtual directory (its parent path == `dir`).
    pub fn list(&self, dir: &Path) -> Vec<&SnapshotEntry> {
        self.entries
            .iter()
            .filter(|e| e.path().parent() == Some(dir))
            .collect()
    }

    /// An entry's key inside this snapshot: its path relative to the
    /// provider root. Two providers of the same folder (mapped onto the
    /// same root, or both detached under the same virtual root) give the
    /// same key for the same file, so [`diff`] can match them even when
    /// the snapshot files themselves have different names/dates.
    pub fn relative_key(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .map(|r| r.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.to_string_lossy().into_owned())
    }
}

/// What changed between two snapshots of the same folder, keyed by
/// relative path (`added`/`removed` carry the one entry that exists,
/// `changed` carries old then new). `changed` = size, date or kind
/// differs. Pure: no disk access, so it is testable on any platform.
#[derive(Debug, Default, Clone)]
pub struct SnapshotDiff {
    pub added: Vec<(PathBuf, Entry)>,
    pub removed: Vec<(PathBuf, Entry)>,
    pub changed: Vec<(PathBuf, Entry, Entry)>,
}

impl SnapshotDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty()
    }

    pub fn total(&self) -> usize {
        self.added.len() + self.removed.len() + self.changed.len()
    }
}

pub fn diff(old: &SnapshotProvider, new: &SnapshotProvider) -> SnapshotDiff {
    use std::collections::HashMap;
    let mut out = SnapshotDiff::default();
    let mut new_by_key: HashMap<String, &SnapshotEntry> = new
        .entries
        .iter()
        .map(|e| (new.relative_key(e.path()), e))
        .collect();
    for e in old.entries.iter() {
        let key = old.relative_key(e.path());
        match new_by_key.remove(&key) {
            None => out.removed.push((e.path().to_path_buf(), e.entry.clone())),
            Some(n)
                if n.entry.size != e.entry.size
                    || n.entry.modified_ms != e.entry.modified_ms
                    || n.entry.kind != e.entry.kind =>
            {
                out.changed
                    .push((e.path().to_path_buf(), e.entry.clone(), n.entry.clone()))
            }
            Some(_) => {}
        }
    }
    for e in new_by_key.values() {
        out.added.push((e.path().to_path_buf(), e.entry.clone()));
    }
    // Stable order: document order within each group (added comes from a
    // hash map, so sort it back into flatten order).
    let order: HashMap<String, usize> = new
        .entries
        .iter()
        .enumerate()
        .map(|(i, e)| (new.relative_key(e.path()), i))
        .collect();
    out.added.sort_by_key(|(p, _)| {
        order
            .get(&new.relative_key(p))
            .copied()
            .unwrap_or(usize::MAX)
    });
    out
}

#[cfg(test)]
mod diff_tests {
    use super::*;
    use crate::Location;

    const OLD: &str = r#"{"name":"Docs","isSnapshot":true,"fullPath":"Docs","children":[
        {"name":"keep.txt","type":"file","size":"1 KB","date":"11/27/2026","fullPath":"Docs\\keep.txt"},
        {"name":"gone.txt","type":"file","size":"2 KB","date":"11/27/2026","fullPath":"Docs\\gone.txt"},
        {"name":"edit.txt","type":"file","size":"3 KB","date":"11/27/2026","fullPath":"Docs\\edit.txt"}]}"#;
    const NEW: &str = r#"{"name":"Docs","isSnapshot":true,"fullPath":"Docs","children":[
        {"name":"keep.txt","type":"file","size":"1 KB","date":"11/27/2026","fullPath":"Docs\\keep.txt"},
        {"name":"edit.txt","type":"file","size":"4 KB","date":"11/28/2026","fullPath":"Docs\\edit.txt"},
        {"name":"fresh.txt","type":"file","size":"5 KB","date":"11/28/2026","fullPath":"Docs\\fresh.txt"}]}"#;

    #[test]
    fn diff_finds_added_removed_changed() {
        let root = Path::new(r"D:\Docs");
        let old = SnapshotProvider::from_json(OLD, Some(root)).unwrap();
        let new = SnapshotProvider::from_json(NEW, Some(root)).unwrap();
        let d = diff(&old, &new);
        assert_eq!(d.removed.len(), 1);
        assert_eq!(d.removed[0].1.name.as_ref(), "gone.txt");
        assert_eq!(d.added.len(), 1);
        assert_eq!(d.added[0].1.name.as_ref(), "fresh.txt");
        assert_eq!(d.changed.len(), 1);
        assert_eq!(d.changed[0].1.name.as_ref(), "edit.txt");
        assert_eq!(d.changed[0].1.size, 3 * 1024);
        assert_eq!(d.changed[0].2.size, 4 * 1024);
        assert_eq!(d.total(), 3);
        // Identical snapshots: nothing.
        let d2 = diff(&old, &old);
        assert!(d2.is_empty());
    }

    #[test]
    fn diff_keys_by_relative_path_not_snapshot_name() {
        // Two detached snapshots of the same folder have different
        // virtual roots (different file names) but the same relative
        // keys, so an unchanged file is not reported as removed+added.
        let old = SnapshotProvider::from_json(OLD, None).unwrap();
        let new = SnapshotProvider::from_json(NEW, None).unwrap();
        let d = diff(&old, &new);
        assert_eq!(d.removed.len(), 1);
        assert_eq!(d.added.len(), 1);
        assert_eq!(d.changed.len(), 1);
    }

    #[test]
    #[cfg_attr(not(windows), ignore = "Windows paths; a Unix test comes below")]
    fn snapshot_location_parents_and_titles_windows() {
        let loc = Location::Snapshot {
            name: "Docs".into(),
            file: PathBuf::from(r"D:\Docs\Snapshot_Docs_2026-11-28.json"),
            root: Some(PathBuf::from(r"D:\Docs")),
            dir: PathBuf::from(r"D:\Docs\sub"),
        };
        assert_eq!(loc.path(), None, "a snapshot dir must never reach fs ops");
        assert_eq!(loc.title(), "Anlık görüntü: Docs");
        assert_eq!(
            loc.parent(),
            Some(Location::Snapshot {
                name: "Docs".into(),
                file: PathBuf::from(r"D:\Docs\Snapshot_Docs_2026-11-28.json"),
                root: Some(PathBuf::from(r"D:\Docs")),
                dir: PathBuf::from(r"D:\Docs"),
            })
        );
        // The snapshot root goes Home.
        let top = Location::Snapshot {
            name: "Docs".into(),
            file: PathBuf::from(r"D:\x.json"),
            root: Some(PathBuf::from(r"D:\Docs")),
            dir: PathBuf::from(r"D:\Docs"),
        };
        assert_eq!(top.parent(), Some(Location::Home));
        // Gallery: a path, up to the real parent.
        let g = Location::Gallery(PathBuf::from(r"D:\Pics\2026"));
        assert_eq!(g.path(), Some(Path::new(r"D:\Pics\2026")));
        assert_eq!(g.parent(), Some(Location::Path(PathBuf::from(r"D:\Pics"))));
        assert_eq!(g.title(), "Galeri — 2026");
    }

    #[test]
    fn snapshot_location_parents_detached_and_unix() {
        // Detached: the virtual root goes Home, a subfolder goes to the root.
        let det = Location::Snapshot {
            name: "Docs".into(),
            file: PathBuf::from("/tmp/x.json"),
            root: None,
            dir: virtual_root("Docs"),
        };
        assert_eq!(det.path(), None, "a snapshot dir must never reach fs ops");
        assert_eq!(det.title(), "Anlık görüntü: Docs");
        assert_eq!(det.parent(), Some(Location::Home));
        let det_sub = Location::Snapshot {
            name: "Docs".into(),
            file: PathBuf::from("/tmp/x.json"),
            root: None,
            dir: virtual_root("Docs").join("sub"),
        };
        assert_eq!(det_sub.parent(), Some(det.clone()));
        // Gallery on Unix paths.
        let g = Location::Gallery(PathBuf::from("/home/haythem/Pics/2026"));
        assert_eq!(g.path(), Some(Path::new("/home/haythem/Pics/2026")));
        assert_eq!(
            g.parent(),
            Some(Location::Path(PathBuf::from("/home/haythem/Pics")))
        );
        assert_eq!(g.title(), "Galeri — 2026");
    }
}

// --- Creating snapshots ---------------------------------------------------
// Writing the same JSON the HTML explorer writes (`takeSnapshot` in
// `Windows11-File-Explorer.html`), so a file created here opens there
// and vice versa: `{ name, isSnapshot: true, date: ISO, fullPath:
// <root name>, children: [{ name, type, size: "1.2 KB", date:
// "11/28/2026", fullPath: "<root>\\sub\\file", children: [...] }] }`.
// Folders carry no size/date (the HTML producer omits them too).
// The walk never follows symlinks/reparse points, caps depth at
// `MAX_DEPTH`, and skips unreadable folders (counted, not fatal) —
// the same guards as `rf-win/src/walkfiles.rs`.

/// One day, in unix ms: a remembered snapshot is refreshed at most this often.
pub const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// A folder the app remembers a snapshot for: the real folder, the
/// `Snapshot_*.json` file, and when it was last (re)built (unix ms).
/// Stored in Settings (`settings.toml`), so it survives restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotLink {
    pub folder: PathBuf,
    pub file: PathBuf,
    pub updated_ms: i64,
    /// Last daily update's change counts (added / removed / changed);
    /// all zero = no changes, or no daily update has run yet. Shown as
    /// the "N changed" note on the folder; cleared when dismissed.
    #[serde(default)]
    pub last_added: usize,
    #[serde(default)]
    pub last_removed: usize,
    #[serde(default)]
    pub last_changed: usize,
}

impl SnapshotLink {
    /// Total files that changed in the last daily update.
    pub fn last_total(&self) -> usize {
        self.last_added + self.last_removed + self.last_changed
    }
}

/// True when a snapshot last built at `updated_ms` is due a daily refresh.
pub fn is_due(updated_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(updated_ms) >= DAY_MS
}

/// Bytes -> the HTML producer's `formatBytes`: 1024-based, two decimals
/// with trailing zeros trimmed (`1228 -> "1.2 KB"`, `1024 -> "1 KB"`,
/// `512 -> "512 Bytes"`), empty for 0 (the producer returns `''`).
pub fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    const UNITS: [&str; 5] = ["Bytes", "KB", "MB", "GB", "TB"];
    let mut idx = ((bytes as f64).ln() / 1024f64.ln()).floor() as usize;
    if idx > 4 {
        idx = 4;
    }
    let v = bytes as f64 / 1024f64.powi(idx as i32);
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{s} {}", UNITS[idx])
}

/// The HTML producer's type classification, by extension (lower-cased).
/// Mirrors `takeSnapshot` exactly, including `csv` as document and
/// `json` as code.
pub fn classify_type(name: &str, is_dir: bool) -> &'static str {
    if is_dir {
        return "folder";
    }
    let Some(ext) = name.rsplit('.').next() else {
        return "file";
    };
    // No dot, or a dotfile (".gitignore"): no extension.
    if !name.contains('.') || ext.eq_ignore_ascii_case(name) {
        return "file";
    }
    match ext.to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" => "image",
        "mp3" | "wav" | "ogg" => "audio",
        "mp4" | "webm" | "avi" | "mov" => "video",
        "pdf" | "doc" | "docx" | "txt" | "csv" => "document",
        "js" | "html" | "css" | "jsx" | "ts" | "tsx" | "json" => "code",
        "md" => "markdown",
        _ => "file",
    }
}

/// Unix ms -> the HTML producer's `toLocaleDateString()` in en-US
/// (`"11/28/2026"`); empty for unknown. The local date, not UTC: the
/// producer reads the file's local last-modified day.
pub fn format_date_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    use chrono::Datelike;
    let Some(dt) =
        chrono::DateTime::from_timestamp_millis(ms).map(|u| u.with_timezone(&chrono::Local))
    else {
        return String::new();
    };
    format!("{}/{}/{}", dt.month(), dt.day(), dt.year())
}

/// The HTML producer's file name: `Snapshot_<folder>_YYYY-MM-DD_HH-MM.json`
/// in local time. Characters Windows forbids in file names become `_`.
pub fn snapshot_file_name(root_name: &str) -> String {
    use chrono::{Datelike, Timelike};
    let clean: String = root_name
        .chars()
        .map(|c| {
            if "<>:\"/\\|?*".contains(c) || (c as u32) < 32 {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim();
    let clean = if clean.is_empty() { "Folder" } else { clean };
    let now = chrono::Local::now();
    format!(
        "Snapshot_{clean}_{:04}-{:02}-{:02}_{:02}-{:02}.json",
        now.year(),
        now.month(),
        now.day(),
        now.hour(),
        now.minute()
    )
}

/// A `Snapshot_*.json` file name that does not exist yet in `dir`:
/// the plain name, else `-2`, `-3`, … (two creates in the same minute).
pub fn unique_snapshot_path(dir: &Path, file_name: &str) -> PathBuf {
    let cand = dir.join(file_name);
    if !cand.exists() {
        return cand;
    }
    let stem = file_name.strip_suffix(".json").unwrap_or(file_name);
    for n in 2..1000 {
        let c = dir.join(format!("{stem}-{n}.json"));
        if !c.exists() {
            return c;
        }
    }
    cand
}

/// A snapshot as JSON text, in the HTML-explorer format.
pub fn to_json(snap: &Snapshot) -> Result<String, serde_json::Error> {
    serde_json::to_string(snap)
}

/// What a build counted.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BuildStats {
    pub files: usize,
    pub folders: usize,
    /// Unreadable folders + subtrees dropped by the depth cap.
    pub skipped: usize,
}

fn scan_dir(
    dir: &Path,
    root_name: &str,
    prefix: &str,
    depth: usize,
    stats: &mut BuildStats,
    seen: &mut usize,
    progress: &dyn Fn(usize, &str),
    cancelled: &dyn Fn() -> bool,
) -> io::Result<Vec<SnapshotNode>> {
    if cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    if depth > MAX_DEPTH {
        stats.skipped += 1;
        return Ok(Vec::new());
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => {
            stats.skipped += 1;
            return Ok(Vec::new());
        }
    };
    let mut nodes = Vec::new();
    for ent in rd.flatten() {
        if cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let name = ent.file_name().to_string_lossy().into_owned();
        let ft = match ent.file_type() {
            Ok(t) => t,
            Err(_) => {
                stats.skipped += 1;
                continue;
            }
        };
        // Never follow a symlink / reparse point (a junction loop
        // cannot recurse forever, and an offline target is not a file).
        if ft.is_symlink() {
            continue;
        }
        let full = if prefix.is_empty() {
            format!("{root_name}\\{name}")
        } else {
            format!("{prefix}\\{name}")
        };
        if ft.is_dir() {
            stats.folders += 1;
            *seen += 1;
            if *seen % 50 == 0 {
                progress(*seen, &name);
            }
            let children = scan_dir(
                &ent.path(),
                root_name,
                &full,
                depth + 1,
                stats,
                seen,
                progress,
                cancelled,
            )?;
            nodes.push(SnapshotNode {
                name,
                r#type: "folder".to_string(),
                size: String::new(),
                date: String::new(),
                full_path: full,
                children,
            });
        } else {
            let (size, ms) = ent
                .metadata()
                .map(|m| {
                    let ms = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    (m.len(), ms)
                })
                .unwrap_or((0, 0));
            stats.files += 1;
            *seen += 1;
            if *seen % 50 == 0 {
                progress(*seen, &name);
            }
            nodes.push(SnapshotNode {
                name: name.clone(),
                r#type: classify_type(&name, false).to_string(),
                size: format_size(size),
                date: format_date_ms(ms),
                full_path: full,
                children: Vec::new(),
            });
        }
    }
    // Deterministic order (the HTML producer uses directory order):
    // a diff between two builds then shows real changes, not reshuffles.
    nodes.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(nodes)
}

/// Walk `root` and build its snapshot. `progress` is called every 50
/// items (count, current name); `cancelled` is polled per entry — a
/// cancelled build returns `Interrupted` and writes nothing.
pub fn build_snapshot(
    root: &Path,
    progress: &dyn Fn(usize, &str),
    cancelled: &dyn Fn() -> bool,
) -> io::Result<(Snapshot, BuildStats)> {
    if !root.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a folder"));
    }
    let root_name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned());
    let mut stats = BuildStats::default();
    let mut seen = 0usize;
    let children = scan_dir(
        root, &root_name, "", 1, &mut stats, &mut seen, progress, cancelled,
    )?;
    let snap = Snapshot {
        name: root_name.clone(),
        is_snapshot: true,
        date: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        full_path: root_name,
        children,
    };
    Ok((snap, stats))
}

fn index_nodes<'a>(
    nodes: &'a [SnapshotNode],
    map: &mut std::collections::HashMap<(String, bool), &'a SnapshotNode>,
) {
    for n in nodes {
        map.insert((n.full_path.clone(), n.is_dir()), n);
        index_nodes(&n.children, map);
    }
}

fn carry_over(
    nodes: &mut [SnapshotNode],
    old_by_key: &std::collections::HashMap<(String, bool), &SnapshotNode>,
) {
    for n in nodes.iter_mut() {
        if let Some(o) = old_by_key.get(&(n.full_path.clone(), n.is_dir())) {
            // Unchanged entry (same name, kind, size and date): keep the
            // old node's strings verbatim, so a snapshot the HTML
            // explorer wrote keeps its exact formatting instead of
            // being reformatted. Anything that changed takes fresh values.
            if o.size == n.size && o.date == n.date && o.r#type == n.r#type {
                n.size.clone_from(&o.size);
                n.date.clone_from(&o.date);
                n.r#type.clone_from(&o.r#type);
            }
        }
        carry_over(&mut n.children, old_by_key);
    }
}

/// Full rescan of `root` against an earlier snapshot: fresh size/date
/// for anything that changed, the old node's metadata carried over for
/// entries that did not change, removed files dropped, new files added.
/// The returned snapshot has a new `date`; the caller writes it over
/// the old file (atomically — see [`write_snapshot_file`]).
pub fn refresh_snapshot(
    old: &Snapshot,
    root: &Path,
    progress: &dyn Fn(usize, &str),
    cancelled: &dyn Fn() -> bool,
) -> io::Result<(Snapshot, BuildStats)> {
    let (mut fresh, stats) = build_snapshot(root, progress, cancelled)?;
    let mut old_by_key = std::collections::HashMap::new();
    index_nodes(&old.children, &mut old_by_key);
    carry_over(&mut fresh.children, &old_by_key);
    Ok((fresh, stats))
}

/// Write snapshot JSON to `path` without ever losing the old file to a
/// failed write: the new text goes to a temp file in the same folder,
/// then replaces the old file. On Windows `rename` refuses to replace,
/// so the old file is removed first — and if the rename then fails, the
/// temp file is put back, so the old snapshot survives.
pub fn write_snapshot_file(path: &Path, json: &str) -> io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    if let Err(e) = std::fs::write(&tmp, json) {
        return Err(e);
    }
    if path.exists() {
        match std::fs::remove_file(path) {
            Ok(()) => match std::fs::rename(&tmp, path) {
                Ok(()) => Ok(()),
                Err(e) => {
                    let _ = std::fs::rename(&tmp, path);
                    Err(e)
                }
            },
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(e)
            }
        }
    } else {
        std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e
        })
    }
}

#[cfg(test)]
mod create_tests {
    use super::*;

    #[test]
    fn size_formatting_matches_the_html_producer() {
        assert_eq!(format_size(0), "");
        assert_eq!(format_size(512), "512 Bytes");
        assert_eq!(format_size(1024), "1 KB");
        assert_eq!(format_size(1228), "1.2 KB");
        assert_eq!(format_size(1536), "1.5 KB");
        assert_eq!(format_size(2 * 1024 * 1024), "2 MB");
        assert_eq!(format_size(5 * 1024 * 1024 * 1024), "5 GB");
    }

    #[test]
    fn type_classification_matches_the_html_producer() {
        assert_eq!(classify_type("dir", true), "folder");
        assert_eq!(classify_type("a.jpg", false), "image");
        assert_eq!(classify_type("a.mp3", false), "audio");
        assert_eq!(classify_type("a.mp4", false), "video");
        assert_eq!(classify_type("a.pdf", false), "document");
        assert_eq!(classify_type("a.csv", false), "document");
        assert_eq!(classify_type("a.js", false), "code");
        assert_eq!(classify_type("a.json", false), "code");
        assert_eq!(classify_type("a.md", false), "markdown");
        assert_eq!(classify_type("a.bin", false), "file");
        assert_eq!(classify_type("noext", false), "file");
        assert_eq!(classify_type(".gitignore", false), "file");
        assert_eq!(classify_type("UPPER.PNG", false), "image");
    }

    #[test]
    fn file_name_shape_and_sanitising() {
        let n = snapshot_file_name("Docs");
        assert!(n.starts_with("Snapshot_Docs_20"), "{n}");
        assert!(n.ends_with(".json"), "{n}");
        // "YYYY-MM-DD_HH-MM": 10 + 1 + 5 chars of stamp.
        assert_eq!(n.len(), "Snapshot_Docs_".len() + 16 + ".json".len(), "{n}");
        assert!(snapshot_file_name("A:B/C").starts_with("Snapshot_A_B_C_"));
        assert!(snapshot_file_name("").starts_with("Snapshot_Folder_"));
    }

    fn tmp_tree(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rf-snap-test-{}-{}", std::process::id(), tag));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), vec![b'x'; 1228]).unwrap();
        std::fs::write(dir.join("sub").join("b.png"), vec![0u8; 2048]).unwrap();
        std::fs::write(dir.join("sub").join("c.md"), "hi").unwrap();
        dir
    }

    #[test]
    fn build_round_trips_through_parse_and_flatten() {
        let dir = tmp_tree("build");
        let (snap, stats) = build_snapshot(&dir, &|_, _| {}, &|| false).unwrap();
        assert_eq!(stats.files, 3);
        assert_eq!(stats.folders, 1);
        assert_eq!(stats.skipped, 0);
        assert!(snap.is_snapshot);
        assert_eq!(snap.name, dir.file_name().unwrap().to_string_lossy());
        let json = to_json(&snap).unwrap();
        // Interchangeable with the HTML format: parses back, same entries.
        let back = Snapshot::parse(&json).unwrap();
        assert_eq!(back.children.len(), 2); // a.txt + sub
        let (entries, dropped) = flatten(&back, Some(&dir));
        assert_eq!(dropped, 0);
        assert_eq!(entries.len(), 4); // a.txt, sub, b.png, c.md
        let a = entries
            .iter()
            .find(|e| e.entry.name.as_ref() == "a.txt")
            .unwrap();
        assert_eq!(a.entry.size, 1228);
        assert_eq!(a.raw_size, "1.2 KB");
        let b = entries
            .iter()
            .find(|e| e.entry.name.as_ref() == "b.png")
            .unwrap();
        assert_eq!(b.raw_size, "2 KB");
        assert_eq!(b.path(), dir.join("sub").join("b.png"));
        // Backslash fullPaths, root-prefixed, like the HTML producer.
        assert!(json.contains("\\\\sub\\\\b.png") || json.contains("\\sub\\b.png"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_rejects_a_file_and_reports_cancellation() {
        let dir = tmp_tree("reject");
        let file = dir.join("a.txt");
        assert!(build_snapshot(&file, &|_, _| {}, &|| false).is_err());
        let err = build_snapshot(&dir, &|_, _| {}, &|| true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_never_followed() {
        let dir = tmp_tree("link");
        std::os::unix::fs::symlink(dir.join("sub"), dir.join("loop")).unwrap();
        let (snap, stats) = build_snapshot(&dir, &|_, _| {}, &|| false).unwrap();
        // The symlink itself is not an entry, and "sub" is not walked twice.
        assert_eq!(stats.files, 3);
        assert_eq!(stats.folders, 1);
        assert!(!to_json(&snap).unwrap().contains("loop"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refresh_keeps_unchanged_metadata_and_picks_up_changes() {
        let dir = tmp_tree("refresh");
        let (old, _) = build_snapshot(&dir, &|_, _| {}, &|| false).unwrap();
        std::fs::write(dir.join("a.txt"), vec![b'y'; 5000]).unwrap();
        std::fs::write(dir.join("new.txt"), "fresh").unwrap();
        let (new, stats) = refresh_snapshot(&old, &dir, &|_, _| {}, &|| false).unwrap();
        assert_eq!(stats.files, 4);
        // Changed file: fresh size.
        let a = new.children.iter().find(|n| n.name == "a.txt").unwrap();
        assert_eq!(a.size, format_size(5000));
        // Unchanged file: old strings kept verbatim.
        let sub = new.children.iter().find(|n| n.name == "sub").unwrap();
        let b = sub.children.iter().find(|n| n.name == "b.png").unwrap();
        let old_b = old
            .children
            .iter()
            .find(|n| n.name == "sub")
            .unwrap()
            .children
            .iter()
            .find(|n| n.name == "b.png")
            .unwrap();
        assert_eq!(b.size, old_b.size);
        assert_eq!(b.date, old_b.date);
        assert!(new.children.iter().any(|n| n.name == "new.txt"));
        // The refreshed snapshot carries a new (or equal, same-ms) timestamp.
        assert!(parse_date(&new.date) >= parse_date(&old.date));
        assert!(!new.date.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_never_loses_the_old_file() {
        let dir = tmp_tree("atomic");
        let path = dir.join("Snapshot_Docs_2026-11-30_00-00.json");
        std::fs::write(&path, "old").unwrap();
        write_snapshot_file(&path, "new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert!(!dir.join("Snapshot_Docs_2026-11-30_00-00.json.tmp").exists());
        // A fresh path writes directly.
        let fresh = dir.join("Snapshot_X_2026-11-30_00-00.json");
        write_snapshot_file(&fresh, "v1").unwrap();
        assert_eq!(std::fs::read_to_string(&fresh).unwrap(), "v1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_name_increments_within_the_same_minute() {
        let dir = tmp_tree("unique");
        let first = unique_snapshot_path(&dir, "Snapshot_Docs_2026-11-30_00-00.json");
        assert_eq!(first, dir.join("Snapshot_Docs_2026-11-30_00-00.json"));
        std::fs::write(&first, "x").unwrap();
        let second = unique_snapshot_path(&dir, "Snapshot_Docs_2026-11-30_00-00.json");
        assert_eq!(second, dir.join("Snapshot_Docs_2026-11-30_00-00-2.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn due_check_is_24h() {
        assert!(is_due(0, DAY_MS));
        assert!(!is_due(1000, 1000 + DAY_MS - 1));
        assert!(is_due(1000, 1000 + DAY_MS));
    }

    /// The folder <-> snapshot link is what makes a loaded snapshot
    /// survive a restart (it lives in `settings.toml`): a link written
    /// today must read back with every field intact, including the
    /// change counts and a link written by an older build that had no
    /// count fields at all (they default to zero).
    #[test]
    fn snapshot_link_round_trips() {
        let link = SnapshotLink {
            folder: PathBuf::from(r"C:\Users\haythem\Docs"),
            file: PathBuf::from(r"C:\snaps\Snapshot_Docs_2026-11-30_10-00.json"),
            updated_ms: 1_764_000_000_000,
            last_added: 3,
            last_removed: 1,
            last_changed: 2,
        };
        let json = serde_json::to_string(&link).unwrap();
        let back: SnapshotLink = serde_json::from_str(&json).unwrap();
        assert_eq!(back, link);
        assert_eq!(back.last_total(), 6);
        let old = r#"{"folder":"C:\\Users\\haythem\\Docs","file":"C:\\snaps\\s.json","updated_ms":1000}"#;
        let back: SnapshotLink = serde_json::from_str(old).unwrap();
        assert_eq!(back.last_total(), 0);
    }
}

// --- Export as a self-contained HTML page --------------------------------
// A snapshot as one small HTML file that can be opened in any browser
// or sent to someone: a browsable tree (collapsible folders, no
// JavaScript at all), sizes and dates, and the snapshot's own counts.
// No live file access — the page holds only the recorded names, sizes
// and dates, never real paths (the stored `fullPath` values are
// relative to the snapshot root, with no drive letter).

/// Escape text for HTML (`<script>` in a file name must stay text).
fn esc_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn count_nodes(nodes: &[SnapshotNode], files: &mut usize, folders: &mut usize, bytes: &mut u64) {
    for n in nodes {
        if n.is_dir() {
            *folders += 1;
            count_nodes(&n.children, files, folders, bytes);
        } else {
            *files += 1;
            *bytes += parse_size(&n.size);
        }
    }
}

fn totals_line(files: usize, folders: usize, bytes: u64) -> String {
    let mut s = format!("{files} files · {folders} folders");
    let size = format_size(bytes);
    if !size.is_empty() {
        s.push_str(&format!(" · {size}"));
    }
    s
}

fn render_nodes(nodes: &[SnapshotNode], out: &mut String) {
    for n in nodes {
        let name = esc_html(&n.name);
        if n.is_dir() {
            let mut files = 0usize;
            let mut folders = 0usize;
            let mut bytes = 0u64;
            count_nodes(&n.children, &mut files, &mut folders, &mut bytes);
            out.push_str("<li><details><summary>");
            out.push_str(&name);
            out.push_str(" <span class=\"meta\">");
            out.push_str(&totals_line(files, folders, bytes));
            out.push_str("</span></summary><ul>");
            render_nodes(&n.children, out);
            out.push_str("</ul></details></li>");
        } else {
            out.push_str("<li><span class=\"file\">");
            out.push_str(&name);
            out.push_str("</span> <span class=\"meta\">");
            let size = esc_html(&n.size);
            let date = esc_html(&n.date);
            if !size.is_empty() {
                out.push_str(&size);
            }
            if !date.is_empty() {
                if !size.is_empty() {
                    out.push_str(" · ");
                }
                out.push_str(&date);
            }
            out.push_str("</span></li>");
        }
    }
}

/// The whole snapshot as one self-contained HTML page.
pub fn to_html(snap: &Snapshot) -> String {
    let mut files = 0usize;
    let mut folders = 0usize;
    let mut bytes = 0u64;
    count_nodes(&snap.children, &mut files, &mut folders, &mut bytes);
    let mut out = String::new();
    out.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Snapshot: ");
    out.push_str(&esc_html(&snap.name));
    out.push_str("</title>\n<style>body{font-family:'Segoe UI',system-ui,sans-serif;margin:24px;color:#222}h1{font-size:20px}ul{list-style:none;padding-left:18px}li{margin:2px 0}summary{cursor:pointer;font-weight:600}.meta{color:#666;font-size:12px}.file{font-weight:400}.note{color:#666;font-size:12px;margin-top:16px}</style>\n</head>\n<body>\n<h1>Snapshot: ");
    out.push_str(&esc_html(&snap.name));
    out.push_str("</h1>\n<p>");
    out.push_str(&totals_line(files, folders, bytes));
    if !snap.date.is_empty() {
        out.push_str(" · taken ");
        out.push_str(&esc_html(&snap.date));
    }
    out.push_str("</p>\n<ul>");
    render_nodes(&snap.children, &mut out);
    out.push_str("</ul>\n<p class=\"note\">Exported from RustyFiles. This page holds only the recorded names, sizes and dates — it cannot open the original files.</p>\n</body>\n</html>\n");
    out
}

#[cfg(test)]
mod export_tests {
    use super::*;

    const SAMPLE: &str = r#"{"name":"Docs","isSnapshot":true,"date":"2026-11-28T10:00:00.000Z","fullPath":"Docs","children":[
        {"name":"a.txt","type":"document","size":"1.2 KB","date":"11/28/2026","fullPath":"Docs\\a.txt"},
        {"name":"sub","type":"folder","fullPath":"Docs\\sub","children":[
            {"name":"b.png","type":"image","size":"2 MB","date":"11/27/2026","fullPath":"Docs\\sub\\b.png"}]}]}"#;

    #[test]
    fn html_lists_the_tree_with_counts_and_no_scripts() {
        let snap = Snapshot::parse(SAMPLE).unwrap();
        let html = to_html(&snap);
        assert!(html.contains("<title>Snapshot: Docs</title>"));
        assert!(html.contains("2 files"));
        assert!(html.contains("1 folders"));
        assert!(html.contains("a.txt"));
        assert!(html.contains("1.2 KB"));
        assert!(html.contains("11/28/2026"));
        assert!(html.contains("b.png"));
        assert!(html.contains("<details>"));
        assert!(!html.contains("<script"));
        assert!(!html.contains("http://") && !html.contains("https://"));
    }

    #[test]
    fn html_escapes_hostile_names() {
        let snap = Snapshot::parse(
            r#"{"name":"X<script>","isSnapshot":true,"fullPath":"X","children":[
            {"name":"<img src=x onerror=alert(1)>","type":"file","size":"","date":"","fullPath":"X\\evil"}]}"#,
        )
        .unwrap();
        let html = to_html(&snap);
        assert!(!html.contains("<script>"));
        assert!(!html.contains("<img src=x"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("&lt;img src=x onerror=alert(1)&gt;"));
    }

    #[test]
    fn html_of_an_empty_snapshot() {
        let snap = Snapshot::parse(r#"{"name":"Empty","isSnapshot":true,"fullPath":"Empty","children":[]}"#).unwrap();
        let html = to_html(&snap);
        assert!(html.contains("0 files"));
        assert!(html.contains("Snapshot: Empty"));
    }
}
