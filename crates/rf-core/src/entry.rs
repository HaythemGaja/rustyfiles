use std::sync::Arc;

/// Windows file attribute bits we care about (same values as FILE_ATTRIBUTE_*).
pub mod attrs {
    pub const READONLY: u32 = 0x1;
    pub const HIDDEN: u32 = 0x2;
    pub const SYSTEM: u32 = 0x4;
    pub const DIRECTORY: u32 = 0x10;
    pub const ARCHIVE: u32 = 0x20;
    pub const REPARSE_POINT: u32 = 0x400;
    pub const COMPRESSED: u32 = 0x800;
    pub const OFFLINE: u32 = 0x1000;
    pub const ENCRYPTED: u32 = 0x4000;
    pub const RECALL_ON_OPEN: u32 = 0x40000;
    pub const RECALL_ON_DATA_ACCESS: u32 = 0x400000;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntryKind {
    Dir,
    File,
}

/// One item inside a directory listing. The parent path is stored once on the listing,
/// so an entry only carries its own name (keeps 100k-item folders compact).
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: Arc<str>,
    /// Lower-case extension without the dot ("" for none / directories).
    pub ext: Arc<str>,
    pub kind: EntryKind,
    pub size: u64,
    /// Unix time in milliseconds (0 = unknown).
    pub modified_ms: i64,
    pub created_ms: i64,
    pub attrs: u32,
    /// The name Explorer shows for a folder with a localized name (desktop.ini
    /// `LocalizedResourceName`: Downloads → "İndirilenler"). The real name stays in `name`.
    pub label: Option<Arc<str>>,
    /// A symbolic link or a junction: the item stands for another place (issue 50: "it does not highlight them like regular Windows
    /// File Explorer, this misleads the user into thinking the folders/files are not in place"). The list marks it with Explorer's
    /// arrow. Other reparse points (cloud placeholders, deduplicated files) are not links. Set by the folder listing.
    pub link: bool,
}

impl Entry {
    pub fn new(name: &str, kind: EntryKind, size: u64, modified_ms: i64, created_ms: i64, attrs: u32) -> Self {
        let ext = match name.rfind('.') {
            Some(i) if kind == EntryKind::File && i > 0 && i + 1 < name.len() => shared_ext(&name[i + 1..]),
            _ => shared_ext(""),
        };
        Self { name: name.into(), ext, kind, size, modified_ms, created_ms, attrs, label: None, link: false }
    }

    /// The name to show (and sort and type-select by): the localized one when there is one.
    pub fn shown(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.name)
    }

    pub fn is_dir(&self) -> bool {
        self.kind == EntryKind::Dir
    }
    pub fn is_hidden(&self) -> bool {
        self.attrs & attrs::HIDDEN != 0
    }
    pub fn is_system(&self) -> bool {
        self.attrs & attrs::SYSTEM != 0
    }
    pub fn is_symlink(&self) -> bool {
        self.attrs & attrs::REPARSE_POINT != 0
    }
    /// Cloud placeholder not present locally (OneDrive "online-only").
    pub fn is_cloud_placeholder(&self) -> bool {
        self.attrs & (attrs::OFFLINE | attrs::RECALL_ON_OPEN | attrs::RECALL_ON_DATA_ACCESS) != 0
    }
    /// Name without the extension (for rename selection).
    pub fn stem_len(&self) -> usize {
        // From the original name: `ext` is lower-cased and may differ in byte length
        // (e.g. "İ" → "i̇"), so never derive offsets from it.
        if self.ext.is_empty() {
            return self.name.len();
        }
        match self.name.rfind('.') {
            Some(i) if i > 0 => i,
            _ => self.name.len(),
        }
    }
}

/// Visibility filter applied on top of a listing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub show_hidden: bool,
    pub show_system: bool,
    /// Names starting with "." count as hidden (Settings: "show dot files" off).
    pub dot_hidden: bool,
    /// Case-insensitive substring on the name; empty = no filter.
    pub query: String,
    /// Open/Save dialog: files are shown only when they match these patterns ("*.txt;*.md");
    /// empty = all. Folders always show.
    pub patterns: String,
    /// Open/Save dialog picking a folder: files are hidden.
    pub folders_only: bool,
}

impl Filter {
    pub fn accepts(&self, e: &Entry) -> bool {
        if !self.show_hidden && (e.is_hidden() || (self.dot_hidden && e.name.starts_with('.'))) {
            return false;
        }
        if !self.show_system && e.is_system() && e.is_hidden() {
            return false;
        }
        if !e.is_dir() && (self.folders_only || (!self.patterns.is_empty() && !matches_patterns(&self.patterns, &e.name))) {
            return false;
        }
        // the shown (localized) name or the real one: "İndir" and "Down" both find Downloads
        // (a query with * or ? is a pattern, as it is once Enter sends it to the subfolder search: "*.pdf" typed in the search box
        // emptied the list until Enter)
        // ("ext:pdf" words ask for the extension, the words beside them for the name: see `namefilter`)
        if !self.query.is_empty() {
            // `accepts` runs once per entry of a folder that may hold 100 000 files, so nothing here may
            // parse the query again per entry: the parsed form is kept for the query text it was made from
            // (the same thread-local shape `shared_ext` uses for extensions).
            let found_by = |text: &str| name_matches(text, &e.name) || e.label.as_deref().is_some_and(|l| name_matches(text, l));
            if crate::namefilter::has_ext_word(&self.query) {
                let ok = parsed_query(&self.query, |f| f.ext_ok(&e.name) && found_by(&f.name));
                if !ok {
                    return false;
                }
            } else if !found_by(&self.query) {
                return false;
            }
        }
        true
    }
}

/// Does `text` find `name`: a `*`/`?` in `text` makes it a pattern, otherwise a folded substring.
/// An empty `text` finds everything.
fn name_matches(text: &str, name: &str) -> bool {
    text.is_empty() || if text.contains(['*', '?']) { matches_patterns(text, name) } else { contains_ignore_case(name, text) }
}

/// The parsed form of a filter query that holds an `ext:` word, kept for the text it was made from:
/// `Filter::accepts` asks per entry, and a 100 000-file folder must not re-parse (and re-allocate) the
/// same short query 100 000 times per keystroke.
fn parsed_query<R>(text: &str, f: impl FnOnce(&crate::namefilter::NameFilter) -> R) -> R {
    use std::cell::RefCell;
    thread_local! {
        static PARSED: RefCell<Option<(String, crate::namefilter::NameFilter)>> = const { RefCell::new(None) };
    }
    PARSED.with(|c| {
        let mut c = c.borrow_mut();
        if !c.as_ref().is_some_and(|(q, _)| q == text) {
            *c = Some((text.to_string(), crate::namefilter::parse(text)));
        }
        f(&c.as_ref().unwrap().1)
    })
}

/// Does `name` match one of the patterns of `spec` ("*.txt;*.md", "*.*", "rapor-??.pdf")?
/// Case-insensitive, like Windows. Allocation-free: it runs once per entry of a folder, and a folder
/// may hold 100 000 entries (the dialog filter is re-run on every refresh).
pub fn matches_patterns(spec: &str, name: &str) -> bool {
    // the common case (file names and dialog patterns are short) folds the name into a stack buffer
    // and reuses the folded patterns of `spec`, so a 100 000-entry folder allocates nothing per
    // entry; a name too long for the buffer takes the allocating path
    let mut name_buf = ['\0'; 512];
    let Some(nlen) = fold_stack(name, &mut name_buf) else { return matches_patterns_alloc(spec, name) };
    let fname = &name_buf[..nlen];
    cached_patterns(spec, |segs| segs.iter().any(|p| p.as_slice() == ['*'] || p.as_slice() == ['*', '.', '*'] || glob(p, fname)))
}

/// The folded pattern segments of `spec`, kept for the spec text they were made from: this runs
/// once per entry with the same spec (a dialog's filter list), and re-folding it per entry was
/// most of the cost (segments that fold to nothing are dropped, as before; `*` and `*.*` are the
/// folded segment spellings, since folding maps neither `*` nor `.`).
fn cached_patterns<R>(spec: &str, f: impl FnOnce(&Vec<Vec<char>>) -> R) -> R {
    use std::cell::RefCell;
    thread_local! {
        static SEGS: RefCell<Option<(String, Vec<Vec<char>>)>> = const { RefCell::new(None) };
    }
    SEGS.with(|c| {
        let mut c = c.borrow_mut();
        if !c.as_ref().is_some_and(|(q, _)| q == spec) {
            let segs = spec.split(';').map(|p| fold_case(p.trim()).chars().collect::<Vec<char>>()).filter(|p| !p.is_empty()).collect();
            *c = Some((spec.to_string(), segs));
        }
        f(&c.as_ref().unwrap().1)
    })
}

/// The folded `needle`, kept for the needle text it was made from (see [`cached_patterns`]).
fn cached_folded<R>(needle: &str, f: impl FnOnce(&[char]) -> R) -> R {
    use std::cell::RefCell;
    thread_local! {
        static FOLDED: RefCell<Option<(String, Vec<char>)>> = const { RefCell::new(None) };
    }
    FOLDED.with(|c| {
        let mut c = c.borrow_mut();
        if !c.as_ref().is_some_and(|(q, _)| q == needle) {
            *c = Some((needle.to_string(), fold_case(needle).chars().collect()));
        }
        f(&c.as_ref().unwrap().1)
    })
}

/// The allocating form of [`matches_patterns`], kept for inputs too long for the stack buffers.
fn matches_patterns_alloc(spec: &str, name: &str) -> bool {
    let name: Vec<char> = fold_case(name).chars().collect();
    spec.split(';').map(|p| fold_case(p.trim())).filter(|p| !p.is_empty()).any(|p| p == "*" || p == "*.*" || glob(&p.chars().collect::<Vec<_>>(), &name))
}

/// Folds `s` into `buf` (the same per-char rule as `fold_case`); the count, or `None` when it
/// does not fit.
fn fold_stack(s: &str, buf: &mut [char]) -> Option<usize> {
    let mut n = 0;
    for c in s.chars() {
        for l in c.to_lowercase() {
            if l == '\u{307}' {
                continue;
            }
            *buf.get_mut(n)? = if l == 'ı' { 'i' } else { l };
            n += 1;
        }
    }
    Some(n)
}

/// '*' any run, '?' one character.
fn glob(p: &[char], s: &[char]) -> bool {
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub fn contains_ignore_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true; // `windows(0)` would panic in the ASCII path below
    }
    if needle.is_ascii() && haystack.is_ascii() {
        let n = needle.as_bytes();
        return haystack.as_bytes().windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    // the haystack folds into a stack buffer and the needle is the kept folded form (see
    // `cached_patterns`), so filtering a large folder per keystroke allocates nothing; a haystack
    // too long for the buffer keeps the allocating search below
    let mut hbuf = ['\0'; 512];
    if let Some(hl) = fold_stack(haystack, &mut hbuf) {
        let h = &hbuf[..hl];
        return cached_folded(needle, |n| n.is_empty() || (n.len() <= h.len() && h.windows(n.len()).any(|w| w == n)));
    }
    fold_case(haystack).contains(&fold_case(needle))
}

/// Lenient case folding for matching typed text against names: lowercase, drop the combining
/// dot `"İ".to_lowercase()` produces (so "işlem" finds "İşlem"), and treat dotless `ı` as `i`
/// (so "ilik" finds "ılık" and "ımg" finds "IMG", whichever key the user's layout has).
pub fn fold_case(s: &str) -> String {
    s.chars()
        .flat_map(char::to_lowercase)
        .filter(|&c| c != '\u{307}')
        .map(|c| if c == 'ı' { 'i' } else { c })
        .collect()
}

#[cfg(test)]
mod fold_tests {
    use super::*;

    #[test]
    fn turkish_matching() {
        assert!(contains_ignore_case("İşlem raporu.txt", "işlem"));
        assert!(contains_ignore_case("ılık.txt", "ilik"));
        assert!(contains_ignore_case("IMG_001.jpg", "ımg"));
        assert!(contains_ignore_case("Şeker.txt", "şek"));
        assert!(!contains_ignore_case("Şeker.txt", "sek"));
        // (EMBER fix) an empty needle matches everywhere and must not panic in the ASCII path
        assert!(contains_ignore_case("abc", "") && contains_ignore_case("", ""));
    }

    // The allocation-free matchers must answer exactly as the allocating ones did. The oracles below
    // are those ones, rebuilt on `fold_case` (which pass 4 did not touch).
    fn ref_glob(p: &[char], s: &[char]) -> bool {
        let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
        while si < s.len() {
            if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
                pi += 1;
                si += 1;
            } else if pi < p.len() && p[pi] == '*' {
                star = Some(pi);
                mark = si;
                pi += 1;
            } else if let Some(st) = star {
                pi = st + 1;
                mark += 1;
                si = mark;
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == '*' {
            pi += 1;
        }
        pi == p.len()
    }

    fn ref_matches(spec: &str, name: &str) -> bool {
        let name: Vec<char> = fold_case(name).chars().collect();
        spec.split(';').map(|p| fold_case(p.trim())).filter(|p| !p.is_empty()).any(|p| p == "*" || p == "*.*" || ref_glob(&p.chars().collect::<Vec<_>>(), &name))
    }

    #[test]
    fn stream_matching_answers_as_the_allocating_one_did() {
        let names = ["", "a", "Rapor.PDF", "İşlem raporu.txt", "ılık IMG_001.jpg", "Şeker.txt", "*star*.txt", "a*b", "file10", "x", "İ", "ı", "ﬀoo", "Ǆeněk", "..", ".hidden", "a.b.c", "aaab", "ba", "????", "İstanbul 34"];
        let needles = ["", "a", "RAP", "işlem", "ilik", "ımg", "şek", "sek", "*", "?", "i̇", "İ", "ı", "ff", "ǆ", "..", "a*b", "aaa", "b", "zz", "\u{307}", "i\u{307}"];
        for h in names {
            for n in needles {
                assert_eq!(contains_ignore_case(h, n), fold_case(h).contains(&fold_case(n)), "contains {h:?} {n:?}");
            }
        }
        let specs = ["*", "*.*", "*.txt", "*.TXT;*.md", "rapor-??.pdf", "*a*b*", "**", "a**b", "*aa*b", "?.txt", "", ";", " ; *.pdf ; ", "\u{307}", "*İ*", "ı*", "????", "*file1?", "a*b*c"];
        for s in specs {
            for h in names {
                assert_eq!(matches_patterns(s, h), ref_matches(s, h), "patterns {s:?} {h:?}");
            }
        }
    }

    #[test]
    fn folded_chars_are_fold_case_for_every_char() {
        let mut buf = ['\0'; 8];
        for u in 0..0x11_0000u32 {
            let Some(c) = char::from_u32(u) else { continue };
            let s: String = c.to_string();
            let n = fold_stack(&s, &mut buf).expect("one char folds into 8");
            assert_eq!(&buf[..n], &fold_case(&s).chars().collect::<Vec<_>>(), "U+{u:04X}");
        }
    }

    #[test]
    fn cached_patterns_and_needles_answer_for_their_own_text_only() {
        // the kept folded forms are keyed by their text; alternating texts must never cross-answer
        for _ in 0..3 {
            assert!(matches_patterns("*.pdf", "a.PDF") && !matches_patterns("*.pdf", "a.txt"));
            assert!(matches_patterns("*.txt", "a.txt") && !matches_patterns("*.txt", "a.PDF"));
            assert!(contains_ignore_case("Şeker.txt", "şek") && !contains_ignore_case("Şeker.txt", "tuz"));
            assert!(contains_ignore_case("Tuzlu.txt", "tuz"));
        }
    }

    #[test]
    fn overlong_texts_still_match_through_the_allocating_path() {
        // beyond the stack buffers the answer must stay the same, just allocated
        let long_name = format!("{}şeker{}", "a".repeat(600), "b".repeat(600));
        assert!(contains_ignore_case(&long_name, "ŞEKER"));
        assert!(matches_patterns("*.pdf;*şeker*", &long_name));
        assert!(!matches_patterns("*.pdf", &long_name));
        let long_pat = format!("{}*.txt", "x".repeat(600));
        let long_txt = format!("{}.txt", "x".repeat(600));
        assert!(matches_patterns(&long_pat, &long_txt));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_parsing() {
        assert_eq!(&*Entry::new("a.TXT", EntryKind::File, 0, 0, 0, 0).ext, "txt");
        assert_eq!(&*Entry::new(".gitignore", EntryKind::File, 0, 0, 0, 0).ext, "");
        assert_eq!(&*Entry::new("noext", EntryKind::File, 0, 0, 0, 0).ext, "");
        assert_eq!(&*Entry::new("trailing.", EntryKind::File, 0, 0, 0, 0).ext, "");
        assert_eq!(&*Entry::new("dir.d", EntryKind::Dir, 0, 0, 0, 0).ext, "");
        assert_eq!(Entry::new("photo.jpeg", EntryKind::File, 0, 0, 0, 0).stem_len(), 5);
        // lower-casing changes byte length: must not underflow or split a char
        let e = Entry::new("x.İİİ", EntryKind::File, 0, 0, 0, 0);
        assert_eq!(&e.name[..e.stem_len()], "x");
        let k = Entry::new("a.\u{212A}", EntryKind::File, 0, 0, 0, 0);
        assert_eq!(&k.name[..k.stem_len()], "a");
    }

    #[test]
    fn filter_hidden_and_query() {
        let hidden = Entry::new("h", EntryKind::File, 0, 0, 0, attrs::HIDDEN);
        let normal = Entry::new("Rapor.pdf", EntryKind::File, 0, 0, 0, 0);
        let f = Filter::default();
        assert!(!f.accepts(&hidden));
        assert!(f.accepts(&normal));
        assert!(matches_patterns("*.txt;*.MD", "Notlar.md") && !matches_patterns("*.txt", "a.rs") && matches_patterns("*.*", "README"));
        assert!(matches_patterns("rapor-??.pdf", "RAPOR-01.pdf") && !matches_patterns("rapor-??.pdf", "rapor-1.pdf"));
        let f = Filter { query: "rap".into(), show_hidden: true, ..Default::default() };
        assert!(f.accepts(&normal));
        assert!(!f.accepts(&hidden));
        assert!(contains_ignore_case("Çalışma", "çalış"));
    }

    #[test]
    fn a_query_with_a_star_is_a_pattern() {
        let pdf = Entry::new("Rapor.PDF", EntryKind::File, 0, 0, 0, 0);
        let txt = Entry::new("pdf notes.txt", EntryKind::File, 0, 0, 0, 0);
        let f = Filter { query: "*.pdf".into(), ..Default::default() };
        assert!(f.accepts(&pdf) && !f.accepts(&txt));
        let f = Filter { query: "rap?r*".into(), ..Default::default() };
        assert!(f.accepts(&pdf) && !f.accepts(&txt));
        // without one it stays "contains"
        let f = Filter { query: "pdf".into(), ..Default::default() };
        assert!(f.accepts(&pdf) && f.accepts(&txt));
        // an extension asked for, alone and beside a part of the name
        let f = Filter { query: "ext:pdf".into(), ..Default::default() };
        assert!(f.accepts(&pdf) && !f.accepts(&txt));
        let f = Filter { query: "notes ext:txt,md".into(), ..Default::default() };
        assert!(f.accepts(&txt) && !f.accepts(&pdf));
        let f = Filter { query: "rapor ext:txt".into(), ..Default::default() };
        assert!(!f.accepts(&txt) && !f.accepts(&pdf));
    }

    #[test]
    fn an_ext_query_answers_for_its_own_text_only() {
        // the parsed query is cached per text; alternating queries on one thread must never cross-answer
        let pdf = Entry::new("Rapor.PDF", EntryKind::File, 0, 0, 0, 0);
        let txt = Entry::new("notes.txt", EntryKind::File, 0, 0, 0, 0);
        let want_pdf = Filter { query: "ext:pdf".into(), show_hidden: true, ..Default::default() };
        let want_txt = Filter { query: "ext:txt".into(), show_hidden: true, ..Default::default() };
        for _ in 0..3 {
            assert!(want_pdf.accepts(&pdf) && !want_pdf.accepts(&txt));
            assert!(want_txt.accepts(&txt) && !want_txt.accepts(&pdf));
        }
    }
}

/// One `Arc` per extension and listing thread instead of one per entry: a folder of 100,000
/// photos holds a handful of different extensions, each then counted, not copied.
fn shared_ext(raw: &str) -> Arc<str> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static EXTS: RefCell<HashMap<Box<str>, Arc<str>>> = RefCell::new(HashMap::new());
    }
    // most extensions are lower-case already: no allocation to look them up
    let lower;
    let key: &str = if raw.bytes().any(|b| b.is_ascii_uppercase()) || !raw.is_ascii() {
        lower = raw.to_lowercase();
        &lower
    } else {
        raw
    };
    EXTS.with(|m| {
        let mut m = m.borrow_mut();
        if let Some(a) = m.get(key) {
            return a.clone();
        }
        let a: Arc<str> = key.into();
        // long-tail extensions (hashes, numbered parts) must not grow it without bound
        if m.len() < 4096 {
            m.insert(key.into(), a.clone());
        }
        a
    })
}
