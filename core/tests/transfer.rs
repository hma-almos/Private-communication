//! Phase 4 exit test: after the account moves to a new device (by backup or
//! by direct transfer), contacts follow the new device and the old device can
//! no longer send as the user.

use dc_core::node::{Config, Node, Source};
use dc_core::store::{status, Store};
use dc_core::transfer;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dchat-move-{name}-{}", hex::encode(dc_core::crypto::random::<6>())));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn cfg(d: &PathBuf) -> Config {
    Config { dir: d.clone(), device_secret: vec![5; 32], loopback: true }
}

fn start(d: &PathBuf) -> Node {
    let (n, events) = Node::start(cfg(d), None, &tokio::runtime::Handle::current()).unwrap();
    std::mem::forget(events);
    n
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(40), "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn online(n: &Node) -> bool {
    n.contacts().unwrap().as_array().unwrap().iter().any(|c| c["online"] == true)
}

fn fp(n: &Node) -> String {
    n.profile().unwrap()["fingerprint"].as_str().unwrap().to_string()
}

fn texts(n: &Node) -> Vec<String> {
    n.messages(1, 50).unwrap().into_iter().map(|m| m.text).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn account_moves_and_old_device_is_refused() {
    let rt = tokio::runtime::Handle::current();
    let (da, db, dr, dn, dthief) = (dir("old"), dir("bob"), dir("restored"), dir("new"), dir("thief"));
    Node::create(&cfg(&da), "Alice").unwrap();
    Node::create(&cfg(&db), "Bob").unwrap();
    let (a, b) = (start(&da), start(&db));
    b.add_contact(a.create_invite().unwrap()["link"].as_str().unwrap()).unwrap();
    until("first connection", || online(&a) && online(&b)).await;

    // Some history on Alice's device: messages, a file, a sticker pack.
    a.send_text(1, "hello from the old phone").unwrap();
    b.send_text(1, "hi Alice").unwrap();
    let photo: Vec<u8> = (0..300_000).map(|i| (i % 241) as u8).collect();
    a.send_file(1, "file", Source::Bytes(&photo), "photo.jpg", "image/jpeg", "", 0).unwrap();
    until("history", || texts(&a).len() == 3 && b.messages(1, 9).unwrap().last().is_some_and(|m| m.file.as_ref().is_some_and(|f| f.done))).await;
    let pack = a.pack_create("Cats").unwrap();
    a.sticker_add(pack, b"GIF89a\x40\x00\x40\x00....\x3b").unwrap();
    b.set_verified(1, true).unwrap();
    let number_before = b.contact(1).unwrap()["safety_number"].clone();

    // ---- encrypted backup, opened only by its recovery phrase ----
    let backup = da.join("alice.dcbak");
    let phrase = a.backup_export(&backup).unwrap();
    assert_eq!(phrase.len(), 59);
    let raw = std::fs::read(&backup).unwrap();
    assert!(!raw.windows(8).any(|w| w == b"hi Alice"));
    let wrong = dc_core::archive::new_phrase();
    let err = Node::restore(&cfg(&dr), &backup, &wrong).unwrap_err().to_string();
    assert_eq!(err, "wrong recovery phrase");
    assert!(!Store::exists(&dr) && !dr.join("data.db").exists(), "a wrong phrase must leave nothing behind");
    assert!(Node::restore(&cfg(&dr), &backup, "too short").is_err());

    // Bob goes offline. Alice restores the backup on another device, and then
    // moves from that one to a third, so Bob has two moves to catch up on.
    b.stop();
    drop(b);
    Node::restore(&cfg(&dr), &backup, &phrase.to_lowercase().replace('-', " ")).unwrap();
    let r = start(&dr);
    assert_ne!(fp(&r), fp(&a));
    assert_eq!(texts(&r).len(), 3);

    // ---- direct transfer: the new device shows a code, the old one connects ----
    let (link, incoming) = transfer::receive(cfg(&dn), &rt).unwrap();
    assert!(transfer::send(&r, "dchat-move:nonsense", &rt).is_err());
    let outgoing = transfer::send(&r, &link, &rt).unwrap();
    until("both screens show a check code", || incoming.status().stage == "code" && outgoing.status().stage == "code").await;
    assert_eq!(incoming.status().code, outgoing.status().code);
    assert!(!Store::exists(&dn), "nothing moves before the codes are confirmed");
    outgoing.confirm();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!Store::exists(&dn), "the new device must also confirm before it accepts anything");
    incoming.confirm();
    until("transfer", || incoming.status().stage == "done" && outgoing.status().stage == "done").await;
    assert!(!dn.join("incoming.dcbak").exists() && !dr.join("outgoing.dcbak").exists());
    r.stop();
    drop(r);

    // The new device has everything, under a new identity.
    let n = start(&dn);
    assert!(fp(&n) != fp(&a));
    assert_eq!(texts(&n), texts(&a));
    assert_eq!(n.contacts().unwrap()[0]["name"], "Bob");
    assert_eq!(n.packs().unwrap()[0]["name"], "Cats");
    let sent_file = n.messages(1, 9).unwrap().pop().unwrap().file.unwrap();
    assert_eq!(n.attachment_read(sent_file.id).unwrap(), photo);

    // ---- Bob comes back and follows both moves at once ----
    let b = start(&db);
    until("Bob accepts the new device", || {
        b.messages(1, 50).unwrap().iter().any(|m| m.kind == "system") && online(&n)
    })
    .await;
    let bob_view = b.contact(1).unwrap();
    assert_eq!(bob_view["verified"], false, "a moved contact must be verified again");
    assert_ne!(bob_view["safety_number"], number_before);
    n.send_text(1, "from the new phone").unwrap();
    b.send_text(1, "welcome back").unwrap();
    until("chat with the new device", || texts(&b).contains(&"from the new phone".to_string()) && texts(&n).contains(&"welcome back".to_string())).await;

    // ---- exit test: the old device can no longer send as the user ----
    a.send_text(1, "sent from the OLD phone").unwrap();
    // A thief restoring the same backup gets a different key, which Bob
    // refuses too: the account has already moved on.
    Node::restore(&cfg(&dthief), &backup, &phrase).unwrap();
    let thief = start(&dthief);
    thief.send_text(1, "sent by the thief").unwrap();
    tokio::time::sleep(Duration::from_secs(20)).await; // several reconnect rounds
    assert!(!online(&a), "the old device must stay disconnected");
    assert!(!online(&thief));
    assert_eq!(a.messages(1, 50).unwrap().last().unwrap().status, status::WAITING);
    assert!(!texts(&b).iter().any(|t| t.contains("OLD phone") || t.contains("thief")));
    assert!(online(&n) && online(&b));
    // A fresh code from the old device is refused by name.
    let old_code = a.create_invite().unwrap()["link"].as_str().unwrap().to_string();
    assert!(b.add_contact(&old_code).unwrap_err().to_string().contains("replaced"));

    for node in [&a, &b, &n, &thief] {
        node.stop();
    }
    drop((a, b, n, thief));
    tokio::time::sleep(Duration::from_millis(500)).await;
    for d in [&da, &db, &dr, &dn, &dthief] {
        let _ = std::fs::remove_dir_all(d);
    }
}
