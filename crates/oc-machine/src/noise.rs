//! `Noise_XX_25519_AESGCM_SHA256` as the Noise Protocol Framework, revision 34, defines it (2.4.5
//! `machine/noise.ts`). Section numbers below refer to that text.
//!
//! Every failure ends the handshake or cipher it came from: later calls fail with `WrongStep`. Unlike the spec, a
//! failed decrypt ends its cipher state too: on an ordered link a forged or lost message ends the link.

use hmac::{Hmac, Mac};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use sha2::{Digest, Sha256};

const PROTOCOL_NAME: &[u8] = b"Noise_XX_25519_AESGCM_SHA256";
pub const DHLEN: usize = 32;
const HASHLEN: usize = 32;
pub const TAGLEN: usize = 16;
pub const MAX_MESSAGE: usize = 65_535;
const MAX_NONCE: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    WrongStep,
    BadMessage,
    TooLong,
    BadKey,
    BadNonce,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Failure {}

/// Raw 32-byte X25519 keys.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyPair {
    pub public: [u8; DHLEN],
    pub private: [u8; DHLEN],
}

impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyPair").field("public", &self.public).finish_non_exhaustive()
    }
}

/// Section 12.1 GENERATE_KEYPAIR: any 32 random bytes are an X25519 private key.
pub fn generate_keypair() -> KeyPair {
    let mut private = [0u8; DHLEN];
    rand::Rng::fill(&mut rand::rng(), &mut private[..]);
    derive(private)
}

/// The key pair of a raw 32-byte X25519 private key.
pub fn keypair(private: &[u8]) -> Result<KeyPair, Failure> {
    let private: [u8; DHLEN] = private.try_into().map_err(|_| Failure::BadKey)?;
    Ok(derive(private))
}

fn derive(private: [u8; DHLEN]) -> KeyPair {
    let secret = x25519_dalek::StaticSecret::from(private);
    KeyPair { public: x25519_dalek::PublicKey::from(&secret).to_bytes(), private }
}

/// Section 12.1 DH, refusing an all-zero (low-order) output.
fn dh(pair: &KeyPair, public: &[u8; DHLEN]) -> Result<[u8; DHLEN], Failure> {
    let secret = x25519_dalek::StaticSecret::from(pair.private);
    let shared = secret.diffie_hellman(&x25519_dalek::PublicKey::from(*public)).to_bytes();
    if shared.iter().fold(0u8, |bits, byte| bits | byte) == 0 {
        return Err(Failure::BadMessage);
    }
    Ok(shared)
}

/// Section 12.3 AESGCM nonce: 32 zero bits, then the counter as a 64-bit big-endian integer.
fn nonce(n: u64) -> Nonce {
    let mut bytes = [0u8; 12];
    bytes[4..].copy_from_slice(&n.to_be_bytes());
    Nonce::assume_unique_for_key(bytes)
}

fn key(k: &[u8; 32]) -> LessSafeKey {
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, k).expect("a 32-byte AES-256 key"))
}

/// Section 12.3 ENCRYPT: the 16-byte tag is appended to the ciphertext.
fn encrypt(k: &[u8; 32], n: u64, ad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let mut buffer = plaintext.to_vec();
    key(k).seal_in_place_append_tag(nonce(n), Aad::from(ad), &mut buffer).expect("AES-GCM seals any message");
    buffer
}

/// Section 12.3 DECRYPT.
fn decrypt(k: &[u8; 32], n: u64, ad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, Failure> {
    if ciphertext.len() < TAGLEN {
        return Err(Failure::BadMessage);
    }
    let mut buffer = ciphertext.to_vec();
    let length = key(k).open_in_place(nonce(n), Aad::from(ad), &mut buffer).map_err(|_| Failure::BadMessage)?.len();
    buffer.truncate(length);
    Ok(buffer)
}

fn hmac(key: &[u8], data: &[&[u8]]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes any key");
    for part in data {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

/// Section 4.3 HKDF with two outputs.
fn hkdf(chaining_key: &[u8; 32], input: &[u8]) -> ([u8; 32], [u8; 32]) {
    let temp = hmac(chaining_key, &[input]);
    let one = hmac(&temp, &[&[0x01]]);
    let two = hmac(&temp, &[&one, &[0x02]]);
    (one, two)
}

/// One CipherState of section 5.1: its key and the nonce of the next message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CipherSnapshot {
    pub key: [u8; 32],
    pub nonce: u64,
}

/// Section 5.1, where any failure ends the cipher state.
#[derive(Clone)]
pub struct CipherState {
    k: Option<[u8; 32]>,
    n: u64,
    failed: bool,
}

impl CipherState {
    fn new(k: Option<[u8; 32]>, n: u64) -> Self {
        Self { k, n, failed: false }
    }

    pub fn has_key(&self) -> bool {
        self.k.is_some()
    }

    fn usable(&self) -> bool {
        !self.failed && self.n < MAX_NONCE
    }

    fn advance(&mut self, result: Result<Vec<u8>, Failure>) -> Result<Vec<u8>, Failure> {
        self.failed = result.is_err();
        self.n += 1;
        result
    }

    pub fn encrypt_with_ad(&mut self, ad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, Failure> {
        let Some(k) = self.k else { return Ok(plaintext.to_vec()) };
        if !self.usable() {
            return Err(Failure::WrongStep);
        }
        if plaintext.len() + TAGLEN > MAX_MESSAGE {
            return self.advance(Err(Failure::TooLong));
        }
        let n = self.n;
        self.advance(Ok(encrypt(&k, n, ad, plaintext)))
    }

    pub fn decrypt_with_ad(&mut self, ad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, Failure> {
        let Some(k) = self.k else { return Ok(ciphertext.to_vec()) };
        if !self.usable() {
            return Err(Failure::WrongStep);
        }
        if ciphertext.len() > MAX_MESSAGE {
            return self.advance(Err(Failure::TooLong));
        }
        let n = self.n;
        let result = decrypt(&k, n, ad, ciphertext);
        self.advance(result)
    }

    /// Transport encryption (empty associated data).
    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, Failure> {
        self.encrypt_with_ad(&[], plaintext)
    }

    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, Failure> {
        self.decrypt_with_ad(&[], ciphertext)
    }

    /// Section 5.1 Rekey() with section 4.2's default REKEY; n is kept.
    pub fn rekey(&mut self) {
        if let Some(k) = self.k {
            let next = encrypt(&k, MAX_NONCE, &[], &[0u8; 32]);
            let mut key = [0u8; 32];
            key.copy_from_slice(&next[..32]);
            self.k = Some(key);
        }
    }

    /// A copy of k with n, or `None` once failed, spent or without a key.
    pub fn snapshot(&self) -> Option<CipherSnapshot> {
        match self.k {
            Some(key) if self.usable() => Some(CipherSnapshot { key, nonce: self.n }),
            _ => None,
        }
    }

    pub fn nonce(&self) -> u64 {
        self.n
    }
}

/// The two CipherStates of section 5.2's Split.
#[derive(Clone)]
pub struct Transport {
    pub send: CipherState,
    pub receive: CipherState,
}

/// The transport a snapshot was taken of, carrying on from its nonces.
pub fn restore_transport(send: &CipherSnapshot, receive: &CipherSnapshot) -> Result<Transport, Failure> {
    if [send, receive].iter().any(|s| s.nonce == MAX_NONCE) {
        return Err(Failure::BadNonce);
    }
    Ok(Transport { send: CipherState::new(Some(send.key), send.nonce), receive: CipherState::new(Some(receive.key), receive.nonce) })
}

#[derive(Clone, Copy)]
enum Token {
    E,
    S,
    Ee,
    Es,
    Se,
}

// Section 7.5. XX has no pre-messages; the initiator writes messages 1 and 3, the responder message 2.
const PATTERN: [&[Token]; 3] = [&[Token::E], &[Token::E, Token::Ee, Token::S, Token::Es], &[Token::S, Token::Se]];

/// Section 5.3: an XX HandshakeState for one side.
pub struct Handshake {
    initiator: bool,
    s: KeyPair,
    e: KeyPair,
    h: [u8; HASHLEN],
    ck: [u8; HASHLEN],
    cipher: CipherState,
    re: Option<[u8; DHLEN]>,
    rs: Option<[u8; DHLEN]>,
    step: usize,
    taken: bool,
    failed: bool,
}

impl Handshake {
    /// `ephemeral` only for reproducing published vectors, which fix it; production gets a fresh key pair.
    pub fn new(initiator: bool, prologue: &[u8], s: &KeyPair, ephemeral: Option<&KeyPair>) -> Self {
        // Section 5.2 InitializeSymmetric: the name fits in HASHLEN, so h is the name padded with zeros.
        let mut h = [0u8; HASHLEN];
        h[..PROTOCOL_NAME.len()].copy_from_slice(PROTOCOL_NAME);
        let mut state = Self {
            initiator,
            s: s.clone(),
            e: ephemeral.cloned().unwrap_or_else(generate_keypair),
            h,
            ck: h,
            cipher: CipherState::new(None, 0),
            re: None,
            rs: None,
            step: 0,
            taken: false,
            failed: false,
        };
        state.mix_hash(prologue);
        state
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut hasher = Sha256::new();
        hasher.update(self.h);
        hasher.update(data);
        self.h = hasher.finalize().into();
    }

    fn mix_key(&mut self, input: &[u8]) {
        let (ck, temp) = hkdf(&self.ck, input);
        self.ck = ck;
        self.cipher = CipherState::new(Some(temp), 0);
    }

    fn encrypt_and_hash(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, Failure> {
        let h = self.h;
        let ciphertext = self.cipher.encrypt_with_ad(&h, plaintext)?;
        self.mix_hash(&ciphertext);
        Ok(ciphertext)
    }

    fn decrypt_and_hash(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, Failure> {
        let h = self.h;
        let plaintext = self.cipher.decrypt_with_ad(&h, ciphertext)?;
        self.mix_hash(ciphertext);
        Ok(plaintext)
    }

    /// Section 7: in "es" the first letter is the initiator's key and the second the responder's.
    fn mix_dh(&mut self, token: Token) -> Result<(), Failure> {
        let (first_e, second_e) = match token {
            Token::Ee => (true, true),
            Token::Es => (true, false),
            Token::Se => (false, true),
            Token::E | Token::S => unreachable!("not a DH token"),
        };
        let (local_e, remote_e) = if self.initiator { (first_e, second_e) } else { (second_e, first_e) };
        let remote = if remote_e { self.re } else { self.rs }.ok_or(Failure::BadMessage)?;
        let local = if local_e { &self.e } else { &self.s };
        let shared = dh(local, &remote)?;
        self.mix_key(&shared);
        Ok(())
    }

    fn turn(&self, writing: bool) -> bool {
        !self.failed && self.step < PATTERN.len() && self.step.is_multiple_of(2) == (self.initiator == writing)
    }

    fn guard<A>(&mut self, result: Result<A, Failure>) -> Result<A, Failure> {
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    /// Section 5.3 WriteMessage.
    pub fn write(&mut self, payload: &[u8]) -> Result<Vec<u8>, Failure> {
        let result = self.write_inner(payload);
        self.guard(result)
    }

    fn write_inner(&mut self, payload: &[u8]) -> Result<Vec<u8>, Failure> {
        if !self.turn(true) {
            return Err(Failure::WrongStep);
        }
        let mut message = Vec::new();
        for token in PATTERN[self.step] {
            match token {
                Token::E => {
                    let public = self.e.public;
                    message.extend_from_slice(&public);
                    self.mix_hash(&public);
                }
                Token::S => {
                    let public = self.s.public;
                    let sealed = self.encrypt_and_hash(&public)?;
                    message.extend_from_slice(&sealed);
                }
                other => self.mix_dh(*other)?,
            }
        }
        message.extend_from_slice(&self.encrypt_and_hash(payload)?);
        if message.len() > MAX_MESSAGE {
            return Err(Failure::TooLong);
        }
        self.step += 1;
        Ok(message)
    }

    /// Section 5.3 ReadMessage.
    pub fn read(&mut self, message: &[u8]) -> Result<Vec<u8>, Failure> {
        let result = self.read_inner(message);
        self.guard(result)
    }

    fn read_inner(&mut self, message: &[u8]) -> Result<Vec<u8>, Failure> {
        if !self.turn(false) {
            return Err(Failure::WrongStep);
        }
        if message.len() > MAX_MESSAGE {
            return Err(Failure::TooLong);
        }
        let mut offset = 0;
        for token in PATTERN[self.step] {
            match token {
                Token::E => {
                    if message.len() - offset < DHLEN {
                        return Err(Failure::BadMessage);
                    }
                    let mut re = [0u8; DHLEN];
                    re.copy_from_slice(&message[offset..offset + DHLEN]);
                    offset += DHLEN;
                    self.re = Some(re);
                    self.mix_hash(&re);
                }
                Token::S => {
                    let length = DHLEN + if self.cipher.has_key() { TAGLEN } else { 0 };
                    if message.len() - offset < length {
                        return Err(Failure::BadMessage);
                    }
                    let rs = self.decrypt_and_hash(&message[offset..offset + length])?;
                    offset += length;
                    self.rs = Some(rs.try_into().map_err(|_| Failure::BadMessage)?);
                }
                other => self.mix_dh(*other)?,
            }
        }
        let payload = self.decrypt_and_hash(&message[offset..])?;
        self.step += 1;
        Ok(payload)
    }

    /// The peer's static public key, once the message carrying it has been read.
    pub fn remote_static(&self) -> Option<[u8; DHLEN]> {
        if self.failed { None } else { self.rs }
    }

    /// The handshake hash so far.
    pub fn hash(&self) -> Option<[u8; HASHLEN]> {
        if self.failed { None } else { Some(self.h) }
    }

    /// Section 5.2 Split, once.
    pub fn split(&mut self) -> Result<Transport, Failure> {
        if self.failed || self.taken || self.step < PATTERN.len() {
            self.failed = true;
            return Err(Failure::WrongStep);
        }
        self.taken = true;
        let (i2r, r2i) = hkdf(&self.ck, &[]);
        let (send, receive) = if self.initiator { (i2r, r2i) } else { (r2i, i2r) };
        Ok(Transport { send: CipherState::new(Some(send), 0), receive: CipherState::new(Some(receive), 0) })
    }
}
