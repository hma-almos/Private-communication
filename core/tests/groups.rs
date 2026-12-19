//! Private groups: members who never added each other can still talk, a
//! message reaches members who were offline, only the admin can change the
//! group, and a removed member gets nothing sent after the removal.

use dc_core::node::{Config, Node};
use dc_core::store::status;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dchat-group-{name}-{}", hex::encode(dc_core::crypto::random::<6>())));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn cfg(d: &PathBuf) -> Config {
    Config { dir: d.clone(), device_secret: vec![3; 32], loopback: true }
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

/// The chat number of this node's first group, if it has one.
fn group_of(n: &Node) -> Option<i64> {
    n.contacts().unwrap().as_array().unwrap().iter().find(|c| c["group"] == true).and_then(|c| c["id"].as_i64())
}

fn texts(n: &Node, chat: i64) -> Vec<(String, String)> {
    n.messages(chat, 50).unwrap().into_iter().filter(|m| m.kind == "text").map(|m| (m.from, m.text)).collect()
}

fn names(n: &Node, chat: i64) -> Vec<String> {
    // Sorted: who joined Alice first is a matter of timing.
    let mut v: Vec<String> =
        n.group(chat).unwrap()["members"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap().to_string()).collect();
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn group_chat_and_removal() {
    let (da, db, dc) = (dir("a"), dir("b"), dir("c"));
    for (d, name) in [(&da, "Alice"), (&db, "Bob"), (&dc, "Carol")] {
        Node::create(&cfg(d), name).unwrap();
    }
    let (a, b, c) = (start(&da), start(&db), start(&dc));
    // Bob and Carol each know Alice, but not each other.
    b.add_contact(a.create_invite().unwrap()["link"].as_str().unwrap()).unwrap();
    c.add_contact(a.create_invite().unwrap()["link"].as_str().unwrap()).unwrap();
    until("Alice connected to both", || a.net_status()["online"] == 2).await;

    let ga = a.group_create("Trip", &[1, 2]).unwrap();
    assert!(ga < 0);
    until("everyone has the invitation", || group_of(&b).is_some() && group_of(&c).is_some()).await;
    let (gb, gc) = (group_of(&b).unwrap(), group_of(&c).unwrap());
    // Until they join: no strangers become contacts, nothing can be sent.
    assert_eq!(b.group(gb).unwrap()["pending"], true);
    assert_eq!(b.net_status()["online"], 1);
    assert!(b.group_send(gb, "too early").is_err());
    b.group_accept(gb).unwrap();
    c.group_accept(gc).unwrap();
    assert_eq!(names(&b, gb), ["Alice", "Carol", "You"]);
    // Carol appears in Bob's group but not as a chat of her own.
    assert_eq!(b.contacts().unwrap().as_array().unwrap().len(), 2);
    until("Bob and Carol connect through the group", || b.net_status()["online"] == 2 && c.net_status()["online"] == 2).await;

    b.send_text(1, "a private word to Alice").unwrap();
    b.group_send(gb, "hi all").unwrap();
    until("group message", || texts(&a, ga).len() == 1 && texts(&c, gc).len() == 1).await;
    assert_eq!(texts(&c, gc)[0], ("Bob (not in your contacts)".to_string(), "hi all".to_string()));
    // Someone known only through the group cannot message Carol directly.
    b.send_text(2, "psst, Carol").unwrap();
    until("delivered to everyone", || b.messages(gb, 9).unwrap().last().unwrap().status == status::DELIVERED).await;
    assert!(texts(&c, gc).iter().all(|t| !t.1.contains("private")));

    // A member who is offline gets the message when they return.
    c.stop();
    drop(c);
    a.group_send(ga, "Carol will read this later").unwrap();
    until("partly delivered", || a.messages(ga, 9).unwrap().last().unwrap().status == status::SENT).await;
    let c = start(&dc);
    until("Carol catches up", || texts(&c, gc).len() == 2).await;
    until("then fully delivered", || a.messages(ga, 9).unwrap().last().unwrap().status == status::DELIVERED).await;

    // Only the admin can change the group.
    let carol_fp = c.profile().unwrap()["fingerprint"].as_str().unwrap().to_string();
    assert!(b.group_remove(gb, &carol_fp).is_err());
    assert!(b.group_rename(gb, "Bob's group").is_err());
    a.group_rename(ga, "Trip 2027").unwrap();
    until("rename reaches members", || b.group(gb).unwrap()["name"] == "Trip 2027").await;

    // Alice removes Carol. Carol is told, and gets nothing from then on.
    a.group_remove(ga, &carol_fp).unwrap();
    until("removal known", || c.group(gc).unwrap()["left"] == true && names(&b, gb) == ["Alice", "You"]).await;
    b.group_send(gb, "only Alice and Bob now").unwrap();
    a.group_send(ga, "agreed").unwrap();
    until("the two remaining talk", || texts(&a, ga).len() == 4 && texts(&b, gb).len() == 4).await;
    assert!(c.group_send(gc, "can anyone hear me?").is_err());
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(texts(&c, gc).len(), 2, "a removed member must not receive new messages");
    // The direct message from a group-only member never arrived, and once
    // the group is gone for Carol, Bob is forgotten altogether.
    assert_eq!(c.contacts().unwrap().as_array().unwrap().iter().filter(|x| x["group"] != true).count(), 1);
    until("Carol drops the stranger", || c.net_status()["online"] == 1).await;

    // Bob leaves; Alice's member list shrinks.
    b.group_delete(gb).unwrap();
    until("Bob left", || names(&a, ga) == ["You"]).await;
    assert!(group_of(&b).is_none());

    for n in [&a, &b, &c] {
        n.stop();
    }
    drop((a, b, c));
    tokio::time::sleep(Duration::from_millis(500)).await;
    for d in [&da, &db, &dc] {
        let _ = std::fs::remove_dir_all(d);
    }
}
