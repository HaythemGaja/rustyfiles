//! The wire protocol (also written down in docs/nearby-protocol.md). One QUIC connection per transfer or pairing. The connecting side
//! opens one bidirectional "control" stream and speaks first; messages on it are frames: a 4-byte big-endian length and that many
//! bytes of JSON. File bytes go on unidirectional streams, one per file, each starting with a `FileHeader` frame.

use serde::{Deserialize, Serialize};

pub const PROTOCOL: u32 = 1;
/// The largest frame accepted (an offer of a great many files is the biggest one).
const MAX_FRAME: usize = 64 << 20;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hello {
    pub proto: u32,
    /// The sender's device id; checked against the certificate it proved.
    pub id: String,
    pub name: String,
    pub os: String,
    pub purpose: Purpose,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Purpose {
    Send { items: Vec<Item> },
    Pair,
    /// A speed test: no file, no question; see `transfer::speed_serve`.
    Speed,
}

/// One entry of an offer: a file, a folder that must exist even when empty, or a symbolic link. `path` is relative, with `/` between
/// its parts, in Unicode NFC (macOS hands out NFD; Windows and Linux expect NFC).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Item {
    pub path: String,
    pub size: u64,
    #[serde(default)]
    pub dir: bool,
    /// Unix permission bits (an app bundle's executables need theirs); none from Windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<u32>,
    /// Last change, milliseconds since 1970-01-01 UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<i64>,
    /// A symbolic link: its target, as it is (relative inside a bundle). No bytes are sent for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

impl Item {
    /// A regular file: the only kind whose bytes travel.
    pub fn is_file(&self) -> bool {
        !self.dir && self.link.is_none()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Answer {
    pub accept: bool,
    #[serde(default)]
    pub reason: Option<String>,
    /// For each item of the offer, how many bytes the receiver already has (a transfer that broke off goes on from there).
    #[serde(default)]
    pub resume: Vec<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileHeader {
    pub index: u32,
    pub offset: u64,
}

/// After the last file's stream: the BLAKE3 of every item (empty for folders), for the receiver to check before it keeps them.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Done {
    pub hashes: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Outcome {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
}

/// A speed test: what the receiving side counted on one direction's stream, after the warm-up.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpeedReport {
    pub bytes: u64,
    pub micros: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairConfirm {
    pub ok: bool,
}

pub async fn write_frame<T: Serialize>(send: &mut quinn::SendStream, value: &T) -> anyhow::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    send.write_all(&(bytes.len() as u32).to_be_bytes()).await?;
    send.write_all(&bytes).await?;
    Ok(())
}

pub async fn read_frame<T: for<'de> Deserialize<'de>>(recv: &mut quinn::RecvStream) -> anyhow::Result<T> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    anyhow::ensure!(len <= MAX_FRAME, "a frame of {len} bytes is too large");
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

/// The longest offer path taken from a peer (Windows' long-path ceiling): a real file's
/// relative path never comes near it, and the bound keeps the parts Vec small whatever a
/// peer claims (one `&str` per 2-byte part was an eightfold size amplifier).
const MAX_PATH_BYTES: usize = 32_768;
/// At most this many parts in one offer path.
const MAX_PARTS: usize = 4096;

/// A relative path from a peer, as its parts; `None` for anything that could leave the destination folder: an absolute path, an empty
/// part, `.`, `..`, a control character. What a part may not be called on this platform is fixed afterwards ([`local_name`]).
pub fn safe_parts(path: &str) -> Option<Vec<&str>> {
    if path.is_empty() || path.starts_with('/') || path.len() > MAX_PATH_BYTES {
        return None;
    }
    let mut parts = Vec::with_capacity(path.len() / 2 + 1);
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.chars().any(char::is_control) {
            return None;
        }
        parts.push(part);
        if parts.len() > MAX_PARTS {
            return None;
        }
    }
    Some(parts)
}

/// A name from a peer as this platform can store it. On Windows: `<>:"|?*\` become `_`, trailing dots and spaces go, and a reserved
/// device name (CON, NUL, COM1...) gets a leading `_`. Elsewhere a name is kept as it is (`/` and NUL can't occur: [`safe_parts`]).
pub fn local_name(part: &str) -> String {
    if cfg!(windows) {
        let mut s: String = part.chars().map(|c| if "<>:\"|?*\\".contains(c) { '_' } else { c }).collect();
        while s.ends_with('.') || s.ends_with(' ') {
            s.pop();
        }
        if s.is_empty() {
            s.push('_');
        }
        let base = s.split('.').next().unwrap_or_default().to_ascii_uppercase();
        let reserved = matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (base.len() == 4 && (base.starts_with("COM") || base.starts_with("LPT")) && base.as_bytes()[3].is_ascii_digit());
        if reserved { format!("_{s}") } else { s }
    } else {
        part.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_that_could_leave_the_folder_are_refused() {
        assert_eq!(safe_parts("a/b.txt"), Some(vec!["a", "b.txt"]));
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a/./b", "a//b", "a\u{0}b"] {
            assert_eq!(safe_parts(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn an_absurdly_deep_path_is_refused_before_it_is_collected() {
        // (second pass) the parts were collected unbounded: "a/a/a/..." millions deep turned
        // a frame of a few dozen megabytes into a Vec eight times larger, from one hello
        let deep = "a/".repeat(100_000) + "a";
        assert_eq!(safe_parts(&deep), None);
        assert!(safe_parts(&("a/".repeat(100) + "a")).map(|p| p.len() == 101).unwrap_or(false), "an ordinary deep path still passes");
    }

    #[test]
    #[cfg(windows)]
    fn names_windows_cannot_store_are_fixed() {
        assert_eq!(local_name("a:b?.txt"), "a_b_.txt");
        assert_eq!(local_name("back\\slash"), "back_slash");
        assert_eq!(local_name("trailing. . "), "trailing");
        assert_eq!(local_name("CON"), "_CON");
        assert_eq!(local_name("nul.txt"), "_nul.txt");
        assert_eq!(local_name("COM1.log"), "_COM1.log");
        assert_eq!(local_name("COMPUTER.txt"), "COMPUTER.txt");
        assert_eq!(local_name("..."), "_");
    }

    #[test]
    fn messages_keep_their_shape_on_the_wire() {
        let h = Hello { proto: 1, id: "x".into(), name: "n".into(), os: "windows".into(), purpose: Purpose::Send { items: vec![Item { path: "a".into(), size: 3, ..Default::default() }] } };
        let json = serde_json::to_string(&h).unwrap();
        assert!(json.contains("\"kind\":\"send\""), "{json}");
        assert_eq!(serde_json::from_str::<Hello>(&json).unwrap(), h);
    }
}
