//! This device's identity: a key pair and a self-signed certificate made once and kept in the state folder. The device id is derived
//! from the certificate, so a peer's id can always be checked against the certificate it shows in the TLS handshake: an id can't be
//! claimed, only proven.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

const CERT_FILE: &str = "cert.der";
const KEY_FILE: &str = "key.der";

pub struct Identity {
    pub cert: CertificateDer<'static>,
    key: Vec<u8>,
    /// SHA-256 of the certificate, lower-case hex (64 characters).
    pub fingerprint: String,
    /// The short form other devices know this one by: the first 20 hex characters of the fingerprint.
    pub id: String,
}

impl Identity {
    /// The identity kept in `dir`, or a new one written there (the folder is made when missing).
    pub fn load_or_create(dir: &Path) -> anyhow::Result<Identity> {
        let (cert_path, key_path) = (dir.join(CERT_FILE), dir.join(KEY_FILE));
        if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
            let cert = CertificateDer::from(cert);
            // a crash can truncate one file mid-write and leave a mismatched pair that
            // every later launch would load blindly: remake the identity instead
            if pair_ok(&cert, &key) {
                return Ok(Identity::from_parts(cert, key));
            }
        }
        std::fs::create_dir_all(dir).with_context(|| format!("cannot make {}", dir.display()))?;
        let key = rcgen::KeyPair::generate().context("cannot make a key")?;
        let params = rcgen::CertificateParams::new(vec!["rustyfiles".to_string()]).context("certificate parameters")?;
        let cert = params.self_signed(&key).context("cannot sign the certificate")?;
        let (cert, key) = (cert.der().clone(), key.serialize_der());
        write_private(&key_path, &key)?;
        write_file(&cert_path, cert.as_ref())?;
        Ok(Identity::from_parts(cert, key))
    }

    fn from_parts(cert: CertificateDer<'static>, key: Vec<u8>) -> Identity {
        let fingerprint = fingerprint(&cert);
        let id = id_of(&fingerprint);
        Identity { cert, key, fingerprint, id }
    }

    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(self.key.clone()))
    }
}

/// SHA-256 of a certificate, lower-case hex.
pub fn fingerprint(cert: &CertificateDer<'_>) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, cert.as_ref());
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// The device id for a fingerprint.
pub fn id_of(fingerprint: &str) -> String {
    fingerprint.chars().take(20).collect()
}

/// Whether the certificate parses and belongs to the key (rustls checks the SPKI match).
fn pair_ok(cert: &CertificateDer<'_>, key: &[u8]) -> bool {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec()));
    let provider = rustls::crypto::ring::default_provider();
    rustls::sign::CertifiedKey::from_der(vec![cert.clone().into_owned()], key, &provider).is_ok()
}

/// Writes via a temporary file + rename, so a crash cannot leave a half-written identity file.
fn write_file(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))
}

/// The private key: written so that only this user can read it where the platform lets us say so.
fn write_private(path: &PathBuf, bytes: &[u8]) -> anyhow::Result<()> {
    // via a temporary file + rename, like the certificate: no half-written key
    let tmp = path.with_extension("tmp");
    #[cfg(unix)]
    {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(bytes)?;
    }
    #[cfg(not(unix))]
    {
        // (on Windows the state folder is in the user's own profile, which other users can't read)
        std::fs::write(&tmp, bytes).with_context(|| format!("cannot write {}", tmp.display()))?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_identity_is_made_once_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let a = super::Identity::load_or_create(dir.path()).unwrap();
        let b = super::Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);
        assert_eq!(a.id.len(), 20);
        assert_eq!(super::fingerprint(&a.cert), a.fingerprint);
    }

    #[test]
    fn a_corrupt_pair_is_remade_not_bricked() {
        // (EMBER fix) a truncated cert.der used to be returned blindly forever
        let dir = tempfile::tempdir().unwrap();
        let a = super::Identity::load_or_create(dir.path()).unwrap();
        std::fs::write(dir.path().join("cert.der"), b"not a certificate").unwrap();
        let b = super::Identity::load_or_create(dir.path()).unwrap();
        assert_ne!(a.fingerprint, b.fingerprint, "a fresh identity replaces the corrupt pair");
        assert!(crate::tls::server_config(&b).is_ok(), "the remade pair must be usable");
        let c = super::Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(b.fingerprint, c.fingerprint, "and stable on reload");
    }
}
