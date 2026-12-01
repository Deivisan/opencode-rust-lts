//! `PushCrypto` (2.4.3 `core/src/push/crypto.ts`): the key a phone shares with the server, and the boxes sealed with
//! it. P-256 ECDH with a fresh server key per phone, HKDF-SHA256 (salt: the phone's ID, info: [`CONTEXT`], 32 bytes),
//! and AES-256-GCM with the additional data `"<CONTEXT>:<id>"`. A box is base64 of nonce, ciphertext and tag.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ring::{aead, agreement, hkdf, rand};

pub const CONTEXT: &str = "OpenCode mobile notifications v2";

/// What registering a phone stores: the server's public key for it and the shared secret, both base64.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agreement {
    pub server_key: String,
    pub secret: String,
}

/// A fresh server key for one phone. Only its agreement is ever kept, so one use is enough.
pub fn new_server_key() -> agreement::EphemeralPrivateKey {
    agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rand::SystemRandom::new()).expect("P-256 key")
}

/// Works out the key shared with a phone, or nothing when its public key is not canonical base64 of an uncompressed
/// P-256 point.
pub fn agree(server: agreement::EphemeralPrivateKey, phone_key: &str, id: &str) -> Option<Agreement> {
    let phone = STANDARD.decode(phone_key).ok()?;
    if STANDARD.encode(&phone) != phone_key || phone.len() != 65 || phone[0] != 4 {
        return None;
    }
    let server_key = STANDARD.encode(server.compute_public_key().ok()?.as_ref());
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, phone);
    let secret = agreement::agree_ephemeral(server, &peer, |shared| derive(shared, id)).ok()?;
    Some(Agreement { server_key, secret })
}

struct Len(usize);

impl hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

/// HKDF-SHA256 of the ECDH secret (the shared point's x coordinate), salted with the phone's ID: the AES key, base64.
pub fn derive(shared: &[u8], id: &str) -> String {
    let mut key = [0u8; 32];
    hkdf::Salt::new(hkdf::HKDF_SHA256, id.as_bytes())
        .extract(shared)
        .expand(&[CONTEXT.as_bytes()], Len(32))
        .and_then(|okm| okm.fill(&mut key))
        .expect("32 bytes is a valid HKDF-SHA256 length");
    STANDARD.encode(key)
}

/// Encrypts a message for one phone under a random nonce.
pub fn seal(secret: &str, id: &str, plaintext: &str) -> Option<String> {
    let mut nonce = [0u8; 12];
    rand::SecureRandom::fill(&rand::SystemRandom::new(), &mut nonce).ok()?;
    seal_with(secret, id, plaintext, nonce)
}

/// [`seal`] with a given nonce. Nothing when the secret is not base64 of a 32-byte key.
pub fn seal_with(secret: &str, id: &str, plaintext: &str, nonce: [u8; 12]) -> Option<String> {
    let key = STANDARD.decode(secret).ok()?;
    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &key).ok()?);
    let mut sealed = plaintext.as_bytes().to_vec();
    let aad = format!("{CONTEXT}:{id}");
    key.seal_in_place_append_tag(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(aad.as_bytes()), &mut sealed).ok()?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&sealed);
    Some(STANDARD.encode(out))
}

/// Opens a box sealed by [`seal`] (what a phone does; the tests read boxes with it).
pub fn open(secret: &str, id: &str, sealed: &str) -> Option<String> {
    let key = STANDARD.decode(secret).ok()?;
    let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_256_GCM, &key).ok()?);
    let bytes = STANDARD.decode(sealed).ok()?;
    if bytes.len() < 12 + 16 {
        return None;
    }
    let nonce: [u8; 12] = bytes[..12].try_into().ok()?;
    let mut body = bytes[12..].to_vec();
    let aad = format!("{CONTEXT}:{id}");
    let plain = key.open_in_place(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(aad.as_bytes()), &mut body).ok()?;
    String::from_utf8(plain.to_vec()).ok()
}

/// A phone's side of the agreement: its key pair, and the secret it works out from the server's public key.
pub struct PhoneKey {
    private: agreement::EphemeralPrivateKey,
    /// Base64 of the uncompressed public point, as a phone registers it.
    pub public: String,
}

impl PhoneKey {
    pub fn generate() -> PhoneKey {
        let private = new_server_key();
        let public = STANDARD.encode(private.compute_public_key().expect("P-256 public key").as_ref());
        PhoneKey { private, public }
    }

    /// The secret shared with the server whose public key is `server_key`.
    pub fn secret(self, server_key: &str, id: &str) -> Option<String> {
        let server = STANDARD.decode(server_key).ok()?;
        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, server);
        agreement::agree_ephemeral(self.private, &peer, |shared| derive(shared, id)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `push-sender.test.ts` "seals the same box as the Android app for its known keys": the server's private key is
    /// 2 and the phone's is 1, so the phone's public key is the generator and the ECDH secret is the x coordinate of
    /// the server's public key.
    #[test]
    fn seals_the_same_box_as_the_android_app_for_its_known_keys() {
        let server = "BHzyexiNA09+ilI4AwS1GsPAiWnid/IbNaYLSPxHZpl4B3dVENuO0EApPZrGn3Qw27p9reY86YIpngS3nSJ4c9E=";
        let id = "12345678-1234-1234-1234-123456789abc";
        let shared = &STANDARD.decode(server).unwrap()[1..33];
        let secret = derive(shared, id);
        let plaintext = r#"{"title":"Ready ✓","body":"A private result.","sessionID":"ses_interop","status":"succeeded"}"#;
        let nonce = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
        let sealed = seal_with(&secret, id, plaintext, nonce).unwrap();
        assert_eq!(
            sealed,
            "AAECAwQFBgcICQoLC4dJyQruN1/zqsh/R/xDql8IOBGM6LrqRHv2TWWhg6SckoCRnM4Via3Ut8PuKBcnmgv5Cdv/yeOoUC/38P5ewf6O/jRfz49VMw8i4VvesvFmd8H8cN/N/YKJw2fd/yHT3bVOTwVKrJEpuEP3ljI3"
        );
        assert_eq!(open(&secret, id, &sealed).as_deref(), Some(plaintext));
        assert_eq!(open(&secret, "00000000-0000-4000-8000-000000000001", &sealed), None);
    }

    /// The agreement takes the x coordinate as the ECDH secret: with the generator as the phone's key, it is the x
    /// coordinate of the server's own public key.
    #[test]
    fn agrees_on_the_x_coordinate_of_the_shared_point() {
        let generator = "BGsX0fLhLEJH+Lzm5WOkQPJ3A32BLeszoPShOUXYmMKWT+NC4v4af5uO5+tKfA+eFivOM1drMV7Oy7ZAaDe/UfU=";
        let id = "12345678-1234-1234-1234-123456789abc";
        let agreed = agree(new_server_key(), generator, id).unwrap();
        let x = &STANDARD.decode(&agreed.server_key).unwrap()[1..33];
        assert_eq!(agreed.secret, derive(x, id));

        let phone = PhoneKey::generate();
        let public = phone.public.clone();
        let agreed = agree(new_server_key(), &public, id).unwrap();
        assert_eq!(phone.secret(&agreed.server_key, id), Some(agreed.secret));
    }

    #[test]
    fn refuses_keys_that_are_not_canonical_uncompressed_points() {
        let id = "12345678-1234-1234-1234-123456789abc";
        assert_eq!(agree(new_server_key(), &STANDARD.encode([4u8; 65]), id), None);
        let generator = "BGsX0fLhLEJH+Lzm5WOkQPJ3A32BLeszoPShOUXYmMKWT+NC4v4af5uO5+tKfA+eFivOM1drMV7Oy7ZAaDe/UfU=";
        assert_eq!(agree(new_server_key(), generator.trim_end_matches('='), id), None);
        assert_eq!(agree(new_server_key(), &format!(" {generator}"), id), None);
        let compressed = STANDARD.encode([&[2u8][..], &STANDARD.decode(generator).unwrap()[1..33]].concat());
        assert_eq!(agree(new_server_key(), &compressed, id), None);
    }
}
