//! End-to-end: real nodes talking over real IPv6 UDP sockets on this machine.

use dc_core::node::{Config, Node};
use dc_core::store::status;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dchat-e2e-{name}-{}", hex::encode(dc_core::crypto::random::<6>())));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn cfg(d: &PathBuf) -> Config {
    Config { dir: d.clone(), device_secret: vec![7; 32], loopback: true }
}

fn start(d: &PathBuf) -> (Node, Receiver<String>) {
    Node::start(cfg(d), None, &tokio::runtime::Handle::current()).unwrap()
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(30), "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn online(n: &Node) -> usize {
    n.contacts().unwrap().as_array().unwrap().iter().filter(|c| c["online"] == true).count()
}

fn statuses(n: &Node, contact: i64) -> Vec<i32> {
    n.messages(contact, 100).unwrap().iter().map(|m| m.status).collect()
}

fn id_of(v: &Value) -> i64 {
    v.as_array().unwrap()[0]["id"].as_i64().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invite_chat_queue_and_restart() {
    let (da, db, dc) = (dir("a"), dir("b"), dir("c"));
    Node::create(&cfg(&da), "Alice").unwrap();
    Node::create(&cfg(&db), "Bob").unwrap();
    Node::create(&cfg(&dc), "Carol").unwrap();
    let (a, _ea) = start(&da);
    let (b, _eb) = start(&db);
    let (c, _ec) = start(&dc);

    // Bob adds Alice from her invite; Alice learns Bob from the handshake.
    let link = a.create_invite().unwrap()["link"].as_str().unwrap().to_string();
    assert!(b.add_contact("dchat:garbage").is_err());
    b.add_contact(&link).unwrap();
    until("first connection", || online(&a) == 1 && online(&b) == 1).await;
    let (a_bob, b_alice) = (id_of(&a.contacts().unwrap()), id_of(&b.contacts().unwrap()));
    assert_eq!(a.contacts().unwrap()[0]["name"], "Bob");
    assert_eq!(b.contacts().unwrap()[0]["name"], "Alice");
    assert_eq!(a.contact(a_bob).unwrap()["safety_number"], b.contact(b_alice).unwrap()["safety_number"]);

    // FR-03: a used invite is rejected. Carol never gets in.
    c.add_contact(&link).unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(online(&c), 0);
    assert_eq!(a.contacts().unwrap().as_array().unwrap().len(), 1);

    // FR-11: Sent -> Delivered -> Read.
    b.send_text(b_alice, "hello Alice").unwrap();
    until("delivery", || statuses(&b, b_alice) == [status::DELIVERED]).await;
    assert_eq!(a.messages(a_bob, 10).unwrap()[0].text, "hello Alice");
    assert_eq!(a.contacts().unwrap()[0]["unread"], 1);
    a.mark_read(a_bob).unwrap();
    until("read receipt", || statuses(&b, b_alice) == [status::READ]).await;
    a.send_text(a_bob, "hi Bob").unwrap();
    until("reply", || b.messages(b_alice, 10).unwrap().len() == 2).await;

    // Call set-up travels inside the session; a tampered offer is dropped.
    let sdp = "v=0\r\na=fingerprint:sha-256 12:34:AB\r\n";
    b.call_send(b_alice, "call-1", "offer", sdp).unwrap();
    b.call_send(b_alice, "call-1", "ice", "{\"candidate\":\"x\"}").unwrap();
    assert!(b.call_send(b_alice, "call-1", "offer", "v=0 no fingerprint").is_err());
    assert!(b.call_send(b_alice, "call-1", "dance", "").is_err());
    let mut got = vec![];
    until("call messages", || {
        while let Ok(e) = _ea.try_recv() {
            let v: Value = serde_json::from_str(&e).unwrap();
            if v["t"] == "call" {
                got.push((v["kind"].as_str().unwrap().to_string(), v["data"].as_str().unwrap().to_string()));
            }
        }
        got.len() == 2
    })
    .await;
    assert_eq!(got[0], ("offer".to_string(), sdp.to_string()));
    assert_eq!(got[1].0, "ice");
    a.call_log(a_bob, false, true, true, 65_000).unwrap();
    assert_eq!(a.calls().unwrap()[0]["name"], "Bob");

    // Alice goes offline. Bob's messages wait, and survive Bob restarting.
    a.stop();
    drop(a);
    until("Bob notices", || online(&b) == 0).await;
    for t in ["one", "two", "three"] {
        b.send_text(b_alice, t).unwrap();
    }
    assert_eq!(b.contacts().unwrap()[0]["waiting"], 3);
    b.stop();
    drop(b);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (b, _eb) = start(&db);
    assert_eq!(b.contacts().unwrap()[0]["waiting"], 3);

    // Alice returns: everything arrives once and in order.
    let (a, _ea) = start(&da);
    until("queue delivered", || {
        statuses(&b, b_alice).iter().filter(|s| **s == status::DELIVERED).count() == 3
    })
    .await;
    let texts: Vec<String> = a.messages(a_bob, 10).unwrap().into_iter().map(|m| m.text).collect();
    assert_eq!(texts, ["hello Alice", "hi Bob", "one", "two", "three"]);
    a.stop();
    b.stop();
    c.stop();
    // Leave nothing behind on disk.
    drop((a, b, c));
    tokio::time::sleep(Duration::from_millis(500)).await;
    for d in [&da, &db, &dc] {
        let _ = std::fs::remove_dir_all(d);
    }
}
