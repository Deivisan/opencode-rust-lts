//! The home's Ed25519 key (2.4.5 `machine/identity.ts`): a raw 32-byte seed at `<state>/machine/home-key`, made on
//! first use and never replaced, since every paired machine trusts it.

use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};

const SEED_BYTES: usize = 32;
const KEY_BYTES: usize = 32;
const SIGNATURE_BYTES: usize = 64;

/// `Identity.InvalidKey`.
#[derive(Debug, Clone, thiserror::Error)]
#[error("Cannot use the home key at {file}: {reason}. Every paired machine trusts this key, so it is never replaced.")]
pub struct InvalidKey {
    pub file: String,
    pub reason: String,
}

/// An Ed25519 key that can sign: the home's, or a worker's on its side of the link.
pub struct Key {
    pair: Ed25519KeyPair,
    pub public: [u8; KEY_BYTES],
}

impl Key {
    /// The key of a raw 32-byte seed. Callers check the length first.
    pub fn from_seed(seed: &[u8]) -> Key {
        assert_eq!(seed.len(), SEED_BYTES, "An Ed25519 seed is {SEED_BYTES} bytes, not {}", seed.len());
        let pair = Ed25519KeyPair::from_seed_unchecked(seed).expect("any 32 bytes are an Ed25519 seed");
        let mut public = [0u8; KEY_BYTES];
        public.copy_from_slice(pair.public_key().as_ref());
        Key { pair, public }
    }

    pub fn sign(&self, bytes: &[u8]) -> [u8; SIGNATURE_BYTES] {
        let mut signature = [0u8; SIGNATURE_BYTES];
        signature.copy_from_slice(self.pair.sign(bytes).as_ref());
        signature
    }
}

/// Whether `signature` is `public`'s Ed25519 signature of `bytes`: false, never a panic, for a malformed key or
/// signature.
pub fn verify(public: &[u8], bytes: &[u8], signature: &[u8]) -> bool {
    if public.len() != KEY_BYTES || signature.len() != SIGNATURE_BYTES {
        return false;
    }
    UnparsedPublicKey::new(&ED25519, public).verify(bytes, signature).is_ok()
}

/// `Identity.Service`: loads the key on first use; a failed load is tried again on the next call.
pub struct Identity {
    file: PathBuf,
    loaded: Mutex<Option<std::sync::Arc<Key>>>,
}

impl Identity {
    /// The node layer: `<state>/machine/home-key`.
    pub fn new(state: &Path) -> Self {
        Self { file: state.join("machine").join("home-key"), loaded: Mutex::new(None) }
    }

    /// A fixed key, for tests that pin the transcript.
    pub fn fixed(seed: &[u8]) -> Self {
        Self { file: PathBuf::new(), loaded: Mutex::new(Some(std::sync::Arc::new(Key::from_seed(seed)))) }
    }

    pub fn key(&self) -> Result<std::sync::Arc<Key>, InvalidKey> {
        let mut loaded = self.loaded.lock();
        if let Some(key) = loaded.as_ref() {
            return Ok(key.clone());
        }
        let key = std::sync::Arc::new(load(&self.file)?);
        *loaded = Some(key.clone());
        Ok(key)
    }

    pub fn public_key(&self) -> Result<[u8; KEY_BYTES], InvalidKey> {
        Ok(self.key()?.public)
    }

    pub fn sign(&self, bytes: &[u8]) -> Result<[u8; SIGNATURE_BYTES], InvalidKey> {
        Ok(self.key()?.sign(bytes))
    }
}

fn invalid(file: &Path, reason: impl Into<String>) -> InvalidKey {
    InvalidKey { file: file.display().to_string(), reason: reason.into() }
}

fn create(file: &Path) -> Result<Vec<u8>, InvalidKey> {
    let mut seed = vec![0u8; SEED_BYTES];
    rand::Rng::fill(&mut rand::rng(), &mut seed[..]);
    let write = || -> std::io::Result<()> {
        if let Some(dir) = file.parent() {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(dir)?;
        }
        let mut options = std::fs::OpenOptions::new();
        // `create_new` never replaces a key another process wrote first: this call fails and the next one reads it.
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::io::Write::write_all(&mut options.open(file)?, &seed)
    };
    write().map_err(|e| invalid(file, format!("could not be created: {e}")))?;
    Ok(seed)
}

fn load(file: &Path) -> Result<Key, InvalidKey> {
    let seed = match std::fs::read(file) {
        Ok(seed) => seed,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => create(file)?,
        Err(e) => return Err(invalid(file, format!("could not be read: {e}"))),
    };
    if seed.len() != SEED_BYTES {
        return Err(invalid(file, format!("expected a {SEED_BYTES}-byte key, found {} bytes", seed.len())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(file).map_err(|e| invalid(file, format!("could not be read: {e}")))?.permissions().mode();
        // Like ssh: a key another user can read is no key at all.
        if mode & 0o077 != 0 {
            return Err(invalid(
                file,
                format!("its mode {:o} lets other users read it; run \"chmod 600 {}\"", mode & 0o777, file.display()),
            ));
        }
    }
    Ok(Key::from_seed(&seed))
}
