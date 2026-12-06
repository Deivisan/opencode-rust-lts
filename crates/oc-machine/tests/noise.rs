//! Noise XX (2.4.5 `core/test/machine-noise.test.ts`): the published vectors and the failure rules.

use oc_machine::noise::{self, Failure, Handshake};
use serde_json::Value;

fn hex(s: &str) -> Vec<u8> {
    hex::decode(s).expect("hex")
}

#[test]
fn reproduces_every_published_noise_xx_25519_aesgcm_sha256_vector() {
    let vectors: Value = serde_json::from_str(include_str!("fixtures/noise-xx-vectors.json")).expect("json");
    let all: Vec<&Value> = ["cacophony.txt", "snow.txt"].iter().flat_map(|k| vectors[k].as_array().expect("list")).collect();
    assert_eq!(all.len(), 2);
    for vector in all {
        assert_eq!(vector["protocol_name"], "Noise_XX_25519_AESGCM_SHA256");
        let key = |k: &str| noise::keypair(&hex(vector[k].as_str().expect("key"))).expect("keypair");
        let mut initiator = Handshake::new(true, &hex(vector["init_prologue"].as_str().unwrap()), &key("init_static"), Some(&key("init_ephemeral")));
        let mut responder = Handshake::new(false, &hex(vector["resp_prologue"].as_str().unwrap()), &key("resp_static"), Some(&key("resp_ephemeral")));
        let messages = vector["messages"].as_array().expect("messages");
        for (index, message) in messages.iter().take(3).enumerate() {
            let (sender, receiver) = if index % 2 == 0 { (&mut initiator, &mut responder) } else { (&mut responder, &mut initiator) };
            let payload = hex(message["payload"].as_str().unwrap());
            assert_eq!(hex::encode(sender.write(&payload).unwrap()), message["ciphertext"].as_str().unwrap());
            assert_eq!(receiver.read(&hex(message["ciphertext"].as_str().unwrap())).unwrap(), payload);
            assert_eq!(initiator.hash(), responder.hash());
        }
        if let Some(h) = vector.get("handshake_hash").and_then(Value::as_str) {
            assert_eq!(hex::encode(initiator.hash().unwrap()), h);
        }
        let mut i = initiator.split().unwrap();
        let mut r = responder.split().unwrap();
        for (index, message) in messages.iter().enumerate().skip(3) {
            let payload = hex(message["payload"].as_str().unwrap());
            let (send, receive) = if index % 2 == 0 { (&mut i.send, &mut r.receive) } else { (&mut r.send, &mut i.receive) };
            assert_eq!(hex::encode(send.encrypt(&payload).unwrap()), message["ciphertext"].as_str().unwrap());
            assert_eq!(receive.decrypt(&hex(message["ciphertext"].as_str().unwrap())).unwrap(), payload);
        }
    }
}

fn pair() -> (Handshake, Handshake) {
    let a = noise::generate_keypair();
    let b = noise::generate_keypair();
    (Handshake::new(true, b"opencode", &a, None), Handshake::new(false, b"opencode", &b, None))
}

fn complete(i: &mut Handshake, r: &mut Handshake) -> [Vec<u8>; 3] {
    let first = i.write(b"one").unwrap();
    assert_eq!(r.read(&first).unwrap(), b"one");
    let second = r.write(b"two").unwrap();
    assert_eq!(i.read(&second).unwrap(), b"two");
    let third = i.write(b"three").unwrap();
    assert_eq!(r.read(&third).unwrap(), b"three");
    [first, second, third]
}

#[test]
fn a_flipped_bit_in_any_handshake_message_fails_the_handshake() {
    for step in 0..3 {
        let (mut i, mut r) = pair();
        let mut messages = Vec::new();
        for s in 0..3 {
            let (sender, receiver) = if s % 2 == 0 { (&mut i, &mut r) } else { (&mut r, &mut i) };
            let mut message = sender.write(b"x").unwrap();
            if s == step {
                // The first message's key share is in the clear: only its payload is authenticated later.
                let at = message.len() - 1;
                message[at] ^= 1;
                assert!(receiver.read(&message).is_err() || s == 0);
                if s != 0 {
                    break;
                }
                // A flipped bit in message 1 changes h, so message 2 fails to decrypt.
                let reply = receiver.write(b"y").unwrap();
                assert!(sender.read(&reply).is_err());
                break;
            }
            receiver.read(&message).unwrap();
            messages.push(message);
        }
    }
}

#[test]
fn a_transport_message_decrypts_only_once_and_only_in_order() {
    let (mut i, mut r) = pair();
    complete(&mut i, &mut r);
    let mut a = i.split().unwrap();
    let mut b = r.split().unwrap();
    let one = a.send.encrypt(b"one").unwrap();
    let two = a.send.encrypt(b"two").unwrap();
    assert_eq!(b.receive.decrypt(&two), Err(Failure::BadMessage));
    assert_eq!(b.receive.decrypt(&one), Err(Failure::WrongStep));
}

#[test]
fn a_call_out_of_turn_fails_and_ends_the_handshake() {
    let (mut i, _) = pair();
    assert!(i.split().is_err());
    let (mut i, mut r) = pair();
    assert_eq!(r.write(b""), Err(Failure::WrongStep));
    assert!(r.read(&i.write(b"").unwrap()).is_err());
    let (mut i, mut r) = pair();
    complete(&mut i, &mut r);
    assert!(i.split().is_ok());
    assert_eq!(i.split().err(), Some(Failure::WrongStep));
}

#[test]
fn the_largest_payloads_fill_a_65535_byte_message_and_one_byte_more_is_refused() {
    let (mut i, mut r) = pair();
    complete(&mut i, &mut r);
    let mut a = i.split().unwrap();
    let mut b = r.split().unwrap();
    let full = vec![7u8; noise::MAX_MESSAGE - noise::TAGLEN];
    let sealed = a.send.encrypt(&full).unwrap();
    assert_eq!(sealed.len(), noise::MAX_MESSAGE);
    assert_eq!(b.receive.decrypt(&sealed).unwrap(), full);
    assert_eq!(a.send.encrypt(&vec![7u8; noise::MAX_MESSAGE - noise::TAGLEN + 1]), Err(Failure::TooLong));
}

#[test]
fn refuses_a_key_that_is_not_32_bytes_and_a_low_order_key_share() {
    assert_eq!(noise::keypair(&[1u8; 31]), Err(Failure::BadKey));
    let (mut i, mut r) = pair();
    let mut first = i.write(b"").unwrap();
    // The all-zero point is of low order: the DH output is all zeros.
    first[..32].copy_from_slice(&[0u8; 32]);
    r.read(&first).unwrap();
    assert_eq!(r.write(b""), Err(Failure::BadMessage));
}

#[test]
fn a_rekey_keeps_the_nonce_and_a_receiver_that_skips_it_fails() {
    let (mut i, mut r) = pair();
    complete(&mut i, &mut r);
    let mut a = i.split().unwrap();
    let mut b = r.split().unwrap();
    a.send.rekey();
    let sealed = a.send.encrypt(b"after").unwrap();
    let mut skipped = b.receive.clone();
    assert!(skipped.decrypt(&sealed).is_err());
    b.receive.rekey();
    assert_eq!(b.receive.decrypt(&sealed).unwrap(), b"after");
    assert_eq!(a.send.nonce(), 1);
}

#[test]
fn a_restored_transport_carries_on_byte_for_byte() {
    let (mut i, mut r) = pair();
    complete(&mut i, &mut r);
    let mut a = i.split().unwrap();
    a.send.encrypt(b"one").unwrap();
    let send = a.send.snapshot().unwrap();
    let receive = a.receive.snapshot().unwrap();
    let mut restored = noise::restore_transport(&send, &receive).unwrap();
    let original = a.send.encrypt(b"two").unwrap();
    assert_eq!(restored.send.encrypt(b"two").unwrap(), original);
    assert_eq!(noise::restore_transport(&noise::CipherSnapshot { key: [0; 32], nonce: u64::MAX }, &receive).err(), Some(Failure::BadNonce));
}
