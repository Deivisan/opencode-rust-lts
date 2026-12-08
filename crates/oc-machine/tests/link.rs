//! The link (2.4.5 `core/test/machine-link.test.ts`, `machine-frames.test.ts`, `machine-join.test.ts`,
//! `machines.test.ts`), against the stand-in worker on an in-memory carrier.

use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use oc_machine::driver::{Connection, Inbound};
use oc_machine::frames::{self, Carrier, Outbox};
use oc_machine::identity::{Identity, Key};
use oc_machine::join::{self, InviteReach, Join};
use oc_machine::link::{self, Fixed};
use oc_machine::machines::{Error, Machines};
use oc_machine::noise;
use oc_machine::wire::Hello;
use oc_machine::worker::{self, MemoryCarrier};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

fn hex(s: &str) -> Vec<u8> {
    hex::decode(s).expect("hex")
}

fn home(seed: Option<&[u8]>) -> Arc<Machines> {
    let identity = match seed {
        Some(seed) => Identity::fixed(seed),
        None => Identity::fixed(&rand::random::<[u8; 32]>()),
    };
    Machines::new(oc_storage::Database::memory().expect("db"), Arc::new(identity)).expect("machines")
}

fn printed(text: &str) -> Join {
    join::decode(text).expect("a join string this home printed")
}

async fn serve(machines: &Arc<Machines>, carrier: Arc<MemoryCarrier>, fixed: Fixed) -> Result<link::Served, link::Refused> {
    let identity = machines.identity().clone();
    link::serve(carrier, &identity, machines.as_ref(), &fixed).await
}

#[tokio::test]
async fn reproduces_the_pinned_v1_transcript() {
    let transcript: Value = serde_json::from_str(include_str!("fixtures/link-v1-transcript.json")).expect("json");
    let inputs = &transcript["inputs"];
    let input = |k: &str| hex(inputs[k].as_str().unwrap());
    let machines = home(Some(&input("home_seed")));
    let id = machines.add(inputs["machine"].as_str().unwrap()).await.unwrap();
    let worker_key = Key::from_seed(&input("worker_seed"));
    let invite = printed(&machines.invite(&id, &[], false).await.unwrap());
    // Real invitations are random, so the worker is paired first; the pinned secret is then unknown to the home,
    // which lets the paired key in, the same path a lost welcome takes.
    machines.join(&invite.secret, &worker_key.public).await.unwrap();
    let (home_end, worker_end) = worker::memory_pair();
    let home_fixed = Fixed { static_key: Some(noise::keypair(&input("home_static")).unwrap()), ephemeral: Some(noise::keypair(&input("home_ephemeral")).unwrap()), rekey_interval: None };
    let worker_fixed = Fixed { static_key: Some(noise::keypair(&input("worker_static")).unwrap()), ephemeral: Some(noise::keypair(&input("worker_ephemeral")).unwrap()), rekey_interval: None };
    let serving = tokio::spawn({
        let machines = machines.clone();
        let home_end = home_end.clone();
        async move { serve(&machines, home_end, home_fixed).await }
    });
    let secret: [u8; 32] = input("secret").try_into().unwrap();
    let mut dialed = worker::connect(worker_end.clone(), &invite.home, &worker_key, Some(&secret), &worker_fixed).await.expect("dial");
    assert_eq!(dialed.machine, "gpu");
    dialed.outbox.send(inputs["hello"].as_str().unwrap().as_bytes().to_vec());
    let served = serving.await.unwrap().expect("served");
    assert_eq!(served.hello.instance, "transcript");
    served.outbox.send(inputs["to_worker"].as_str().unwrap().as_bytes().to_vec());
    assert_eq!(dialed.inbox.next().await.unwrap(), inputs["to_worker"].as_str().unwrap().as_bytes());
    dialed.outbox.send(inputs["to_home"].as_str().unwrap().as_bytes().to_vec());
    let mut inbox = served.inbox;
    assert_eq!(inbox.next().await.unwrap(), inputs["to_home"].as_str().unwrap().as_bytes());
    let by_home = home_end.sent.lock().clone();
    let by_worker = worker_end.sent.lock().clone();
    let outputs = &transcript["outputs"];
    let got = json!({
        "home_identity": hex::encode(machines.identity().public_key().unwrap()),
        "worker_identity": hex::encode(worker_key.public),
        "message_1": hex::encode(&by_worker[0]),
        "message_2": hex::encode(&by_home[0]),
        "message_3": hex::encode(&by_worker[1]),
        "welcome": hex::encode(&by_home[1]),
        "hello": hex::encode(&by_worker[2]),
        "to_worker": hex::encode(&by_home[2]),
        "to_home": hex::encode(&by_worker[3]),
    });
    assert_eq!(&got, outputs);
}

#[tokio::test]
async fn enrols_an_invited_machine_reconnects_it_without_its_secret_and_refuses_a_stranger() {
    let machines = home(None);
    machines.add("gpu").await.unwrap();
    let invite = printed(&machines.invite("gpu", &[InviteReach::Url("http://127.0.0.1:1".into())], false).await.unwrap());
    assert_eq!(invite.reach, vec![InviteReach::Url("http://127.0.0.1:1".into())]);
    let key = Key::from_seed(&[9u8; 32]);
    let (h, w) = worker::memory_pair();
    let serving = tokio::spawn({
        let machines = machines.clone();
        async move { serve(&machines, h, Fixed::default()).await }
    });
    let dialed = worker::connect(w, &invite.home, &key, Some(&invite.secret), &Fixed::default()).await.expect("enrolled");
    dialed.send(&worker::hello("/home/w", "one"));
    let served = serving.await.unwrap().expect("served");
    assert_eq!(served.machine, "gpu");
    // The handshake proved the worker's key, base64url, and the served link carries it.
    assert_eq!(served.key.as_deref(), Some(URL_SAFE_NO_PAD.encode(key.public).as_str()));
    assert_eq!(machines.identify(&key.public), Ok("gpu".into()));
    // A reconnect: no secret.
    let (h, w) = worker::memory_pair();
    let serving = tokio::spawn({
        let machines = machines.clone();
        async move { serve(&machines, h, Fixed::default()).await }
    });
    let dialed = worker::connect(w, &invite.home, &key, None, &Fixed::default()).await.expect("reconnected");
    dialed.send(&worker::hello("/home/w", "one"));
    assert!(serving.await.unwrap().is_ok());
    // A stranger, and a spent secret.
    for secret in [None, Some(invite.secret)] {
        let (h, w) = worker::memory_pair();
        let serving = tokio::spawn({
            let machines = machines.clone();
            async move { serve(&machines, h, Fixed::default()).await }
        });
        let stranger = Key::from_seed(&[3u8; 32]);
        let dial = tokio::time::timeout(std::time::Duration::from_secs(2), worker::connect(w, &invite.home, &stranger, secret.as_ref(), &Fixed::default())).await;
        assert!(!matches!(dial, Ok(Ok(_))));
        assert!(serving.await.unwrap().is_err());
    }
}

#[tokio::test]
async fn never_writes_message_3_to_a_home_that_does_not_prove_the_pinned_key() {
    let machines = home(None);
    machines.add("gpu").await.unwrap();
    let invite = printed(&machines.invite("gpu", &[], false).await.unwrap());
    let (h, w) = worker::memory_pair();
    tokio::spawn({
        let machines = machines.clone();
        let h = h.clone();
        async move { serve(&machines, h, Fixed::default()).await }
    });
    let other = Key::from_seed(&[4u8; 32]).public;
    let result = worker::connect(w.clone(), &other, &Key::from_seed(&[9u8; 32]), Some(&invite.secret), &Fixed::default()).await;
    assert!(result.is_err());
    // Only message 1 left the worker: the secret never reached a home it could not prove.
    assert_eq!(w.sent.lock().len(), 1);
}

#[tokio::test]
async fn refuses_each_handshake_message_one_byte_short_or_long() {
    for delta in [-1i64, 1] {
        let machines = home(None);
        machines.add("gpu").await.unwrap();
        let (h, w) = worker::memory_pair();
        let serving = tokio::spawn({
            let machines = machines.clone();
            async move { serve(&machines, h, Fixed::default()).await }
        });
        w.send(vec![1u8; (link::FIRST as i64 + delta) as usize]).await;
        assert!(serving.await.unwrap().is_err());
    }
}

#[tokio::test]
async fn sends_hello_refused_to_a_paired_worker_on_another_protocol() {
    for (protocol, recommends) in [(2, true), (4, false)] {
        let machines = home(None);
        machines.add("gpu").await.unwrap();
        let invite = printed(&machines.invite("gpu", &[], false).await.unwrap());
        let (h, w) = worker::memory_pair();
        let serving = tokio::spawn({
            let machines = machines.clone();
            async move { serve(&machines, h, Fixed::default()).await }
        });
        let mut dialed = worker::connect(w, &invite.home, &Key::from_seed(&[9u8; 32]), Some(&invite.secret), &Fixed::default()).await.unwrap();
        let mut hello = worker::hello("/home/w", "one");
        hello["protocol"] = json!(protocol);
        dialed.send(&hello);
        let refused = serving.await.unwrap().err().expect("refused");
        assert!(refused.hello_refused);
        let hint = dialed.next().await.expect("hint");
        assert_eq!(hint["type"], "hello-refused");
        assert_eq!(hint["minProtocol"], 3);
        assert_eq!(hint.get("recommendedVersion").is_some(), recommends);
        let status = &machines.list()[0]["status"];
        assert_eq!(status, &json!({ "type": "incompatible", "reason": { "type": "protocol-mismatch", "worker": protocol, "server": 3 } }));
    }
}

#[tokio::test]
async fn frames_split_a_long_message_and_refuse_one_over_max_message() {
    let (a, b) = worker::memory_pair();
    let mut i = noise::Handshake::new(true, b"p", &noise::generate_keypair(), None);
    let mut r = noise::Handshake::new(false, b"p", &noise::generate_keypair(), None);
    r.read(&i.write(&[]).unwrap()).unwrap();
    i.read(&r.write(&[]).unwrap()).unwrap();
    r.read(&i.write(&[]).unwrap()).unwrap();
    let (mut send, _) = frames::rekeying(i.split().unwrap(), 4);
    let (_, mut receive) = frames::rekeying(r.split().unwrap(), 4);
    let message = vec![b'x'; frames::PIECE * 2 + 5];
    frames::write(a.as_ref(), &mut send, &message).await.unwrap();
    assert_eq!(a.sent.lock().len(), 3);
    assert_eq!(a.sent.lock()[0].len(), frames::MAX_FRAME);
    assert_eq!(frames::read(b.as_ref(), &mut receive).await.unwrap(), message);
    // Rekeyed after the 4th message on both sides: still in step.
    for _ in 0..3 {
        frames::write(a.as_ref(), &mut send, b"{}").await.unwrap();
        assert_eq!(frames::read(b.as_ref(), &mut receive).await.unwrap(), b"{}");
    }
    assert_eq!(frames::write(a.as_ref(), &mut send, &vec![0u8; frames::MAX_MESSAGE + 1]).await, Err(frames::FrameError::TooLong));
}

#[tokio::test]
async fn machines_names_invites_and_joins() {
    let machines = home(None);
    assert_eq!(machines.add("Local").await, Err(Error::InvalidName("Local".into())));
    assert_eq!(machines.add("local").await, Err(Error::InvalidName("local".into())));
    assert_eq!(Error::InvalidName("x".into()).to_string(), "\"x\" is not a machine name. Use lowercase letters, digits and hyphens, starting with a letter, 2 to 63 characters, and not \"local\".");
    machines.add("gpu").await.unwrap();
    assert_eq!(machines.add("gpu").await, Err(Error::AlreadyExists("gpu".into())));
    assert_eq!(machines.list(), vec![json!({ "id": "gpu", "status": { "type": "unpaired" } })]);
    let old = printed(&machines.invite("gpu", &[], false).await.unwrap());
    let new = printed(&machines.invite("gpu", &[], false).await.unwrap());
    // The older join string was replaced.
    assert_eq!(machines.join(&old.secret, &[5; 32]).await, Err(Error::InvalidJoin));
    assert_eq!(machines.join(&new.secret, &[5; 31]).await, Err(Error::InvalidJoin));
    assert_eq!(machines.join(&new.secret, &[5; 32]).await, Ok("gpu".into()));
    assert_eq!(machines.join(&new.secret, &[5; 32]).await, Err(Error::InvalidJoin));
    assert_eq!(machines.list()[0]["status"], json!({ "type": "offline" }));
    assert_eq!(machines.invite("gpu", &[], false).await, Err(Error::AlreadyPaired("gpu".into())));
    assert_eq!(Error::AlreadyPaired("gpu".into()).to_string(), "\"gpu\" is already paired. Use replace to pair it again.");
    let long = vec![InviteReach::Url("x".repeat(4000))];
    assert!(matches!(machines.invite("gpu", &long, true).await, Err(Error::JoinTooLong(n)) if n > 4096));
    assert_eq!(Error::JoinTooLong(5000).to_string(), "Join string is 5000 characters, exceeding the 4096-character limit.");
    assert!(machines.remove("gpu").await);
    assert!(!machines.remove("gpu").await);
    assert_eq!(machines.identify(&[5; 32]), Err(Error::UnknownKey));
}

/** A connection driven over a channel, proving `key` (base64url) as its handshake did, served by `machines`. */
fn driven(
    machines: &Arc<Machines>,
    id: &str,
    key: Option<String>,
) -> (mpsc::UnboundedSender<Value>, tokio::task::JoinHandle<Result<(), Error>>) {
    let (to_home, inbound) = mpsc::unbounded_channel();
    let (out_tx, _from_home) = mpsc::unbounded_channel();
    let connection = Connection {
        hello: Hello::decode(&worker::hello("/home/w", "one")).expect("hello"),
        key,
        outbox: Outbox::channel(out_tx, CancellationToken::new()),
        inbound: Inbound::Channel(inbound),
        describe: None,
    };
    let machines = machines.clone();
    let id = id.to_string();
    (to_home, tokio::spawn(async move { machines.connect(&id, connection).await }))
}

async fn settle() {
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
}

fn status_of(machines: &Machines, id: &str) -> Value {
    machines.list().into_iter().find(|m| m["id"] == id).expect("listed")["status"].clone()
}

#[tokio::test]
async fn replacing_a_paired_key_disconnects_the_worker_the_old_key_proved() {
    let machines = home(None);
    machines.add("gpu").await.unwrap();
    let key_one = Key::from_seed(&[9u8; 32]).public;
    let first = printed(&machines.invite("gpu", &[], false).await.unwrap());
    machines.join(&first.secret, &key_one).await.unwrap();
    let (_one, serving) = driven(&machines, "gpu", Some(URL_SAFE_NO_PAD.encode(key_one)));
    settle().await;
    assert_eq!(status_of(&machines, "gpu")["type"], "online");

    // The same worker re-pairing itself under its own key is left alone.
    let again = printed(&machines.invite("gpu", &[], true).await.unwrap());
    machines.join(&again.secret, &key_one).await.unwrap();
    settle().await;
    assert_eq!(status_of(&machines, "gpu")["type"], "online");

    // A different key is another worker: the old one is disconnected and the machine is offline.
    let key_two = Key::from_seed(&[8u8; 32]).public;
    let replacement = printed(&machines.invite("gpu", &[], true).await.unwrap());
    machines.join(&replacement.secret, &key_two).await.unwrap();
    settle().await;
    assert_eq!(status_of(&machines, "gpu"), json!({ "type": "offline" }));
    assert_eq!(machines.identify(&key_one), Err(Error::UnknownKey));
    assert_eq!(machines.identify(&key_two), Ok("gpu".into()));
    drop(serving);

    // The new key pairs a worker again, and the machine serves it.
    let (_two, _serving) = driven(&machines, "gpu", Some(URL_SAFE_NO_PAD.encode(key_two)));
    settle().await;
    assert_eq!(status_of(&machines, "gpu")["type"], "online");
}

#[tokio::test]
async fn refuses_a_connection_that_proved_a_key_the_machine_no_longer_wears() {
    let machines = home(None);
    machines.add("gpu").await.unwrap();
    let key = Key::from_seed(&[9u8; 32]).public;
    let invite = printed(&machines.invite("gpu", &[], false).await.unwrap());
    machines.join(&invite.secret, &key).await.unwrap();

    // A key replaced since the handshake proves a worker that is no longer this machine.
    let (to_home, refused) = driven(&machines, "gpu", Some(URL_SAFE_NO_PAD.encode([7u8; 32])));
    assert_eq!(refused.await.unwrap(), Err(Error::UnknownKey));
    assert_eq!(status_of(&machines, "gpu"), json!({ "type": "offline" }));
    drop(to_home);

    // No proven key is served as before, and the machine's own key is served too.
    let (to_home, serving) = driven(&machines, "gpu", None);
    settle().await;
    assert_eq!(status_of(&machines, "gpu")["type"], "online");
    drop(to_home);
    let _ = serving.await;
    let (_to_home, _serving) = driven(&machines, "gpu", Some(URL_SAFE_NO_PAD.encode(key)));
    settle().await;
    assert_eq!(status_of(&machines, "gpu")["type"], "online");
}
