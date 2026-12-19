//! Phase 2 exit test: files, voice messages and stickers between two real
//! nodes, including a transfer that is cut off and must continue.

use dc_core::node::{Config, Node, Source};
use dc_core::store::status;
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("dchat-media-{name}-{}", hex::encode(dc_core::crypto::random::<6>())));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn cfg(d: &PathBuf) -> Config {
    Config { dir: d.clone(), device_secret: vec![9; 32], loopback: true }
}

fn start(d: &PathBuf) -> Node {
    let (n, events) = Node::start(cfg(d), None, &tokio::runtime::Handle::current()).unwrap();
    std::mem::forget(events); // nobody listens in this test
    n
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(90), "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn online(n: &Node) -> bool {
    n.contacts().unwrap().as_array().unwrap().iter().any(|c| c["online"] == true)
}

fn tiny_gif(seed: u8) -> Vec<u8> {
    let mut g = b"GIF89a\x40\x00\x40\x00".to_vec();
    g.extend_from_slice(&[seed; 20]);
    g.push(0x3b);
    g
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_resume_and_media_arrive() {
    let (da, db) = (dir("a"), dir("b"));
    Node::create(&cfg(&da), "Alice").unwrap();
    Node::create(&cfg(&db), "Bob").unwrap();
    let (a, b) = (start(&da), start(&db));
    b.add_contact(a.create_invite().unwrap()["link"].as_str().unwrap()).unwrap();
    until("connection", || online(&a) && online(&b)).await;
    let (bob, alice) = (1, 1);

    // ---- a large file, cut off twice on the way ----
    let size = 40 * 1024 * 1024 + 12345;
    let data: Vec<u8> = (0..size).map(|i: usize| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    let source = da.join("holiday video.mp4");
    std::fs::write(&source, &data).unwrap();
    a.send_file(bob, "file", Source::Path(&source), "C:\\Users\\alice\\holiday video.mp4", "video/mp4", "look at this", 0).unwrap();

    // A file this large waits until Bob asks for it.
    until("the file is offered", || b.messages(alice, 10).unwrap().last().is_some_and(|m| m.file.is_some())).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let offered = b.messages(alice, 10).unwrap().pop().unwrap().file.unwrap();
    assert!(!offered.wanted && offered.have == 0, "a large file must not download by itself");
    b.download(offered.id).unwrap();
    let have = |n: &Node| n.messages(alice, 10).unwrap().last().and_then(|m| m.file.clone()).map_or(0, |f| f.have);
    let mut cuts = 0;
    for mark in [size as u64 / 4, size as u64 / 2] {
        until("part of the file", || have(&b) >= mark).await;
        if have(&b) < size as u64 {
            b.drop_connections();
            cuts += 1;
            // Chat still works while the file is on its way again.
            until("reconnect", || online(&a) && online(&b)).await;
        }
    }
    assert!(cuts >= 1, "the transfer finished before it could be interrupted");
    until("file complete", || b.messages(alice, 10).unwrap().last().unwrap().file.as_ref().unwrap().done).await;

    let m = b.messages(alice, 10).unwrap().pop().unwrap();
    let f = m.file.unwrap();
    assert_eq!((m.kind.as_str(), m.text.as_str(), f.name.as_str(), f.size), ("file", "look at this", "holiday video.mp4", size as u64));
    let out = db.join("saved.mp4");
    b.attachment_export(f.id, &out).unwrap();
    assert!(std::fs::read(&out).unwrap() == data, "the saved file differs from the original");
    until("sender sees Delivered", || a.messages(bob, 10).unwrap()[0].status == status::DELIVERED).await;

    // It continued rather than starting over: far less than three full sends.
    let served = a.net_status()["served_bytes"].as_u64().unwrap();
    assert!(served >= size as u64 && served < size as u64 * 3 / 2 + (8 << 20), "served {served} bytes for a {size} byte file");

    // Nothing of the file is readable in either data folder.
    for d in [&da, &db] {
        for entry in std::fs::read_dir(d.join("blobs")).unwrap() {
            let raw = std::fs::read(entry.unwrap().path()).unwrap();
            assert!(!raw.windows(64).any(|w| w == &data[5000..5064]));
        }
    }

    // ---- voice message ----
    let voice: Vec<u8> = (0..200_000).map(|i| (i % 253) as u8).collect();
    b.send_file(alice, "voice", Source::Bytes(&voice), "voice.wav", "audio/wav", "", 6200).unwrap();
    until("voice message", || a.messages(bob, 10).unwrap().last().is_some_and(|m| m.kind == "voice" && m.file.as_ref().unwrap().done)).await;
    let v = a.messages(bob, 10).unwrap().pop().unwrap();
    assert_eq!(v.dur, 6200);
    assert_eq!(a.attachment_read(v.file.unwrap().id).unwrap(), voice);

    // ---- stickers ----
    let pack = a.pack_create("Cats").unwrap();
    assert!(a.sticker_add(pack, b"MZ not an image").is_err());
    let s1 = a.sticker_add(pack, &tiny_gif(1)).unwrap();
    a.sticker_add(pack, &tiny_gif(2)).unwrap();
    a.send_sticker(bob, s1).unwrap();
    a.send_sticker(bob, s1).unwrap(); // second copy needs no second download
    until("stickers", || {
        let ms = b.messages(alice, 10).unwrap();
        ms.iter().filter(|m| m.kind == "sticker" && m.file.as_ref().unwrap().done).count() == 2
    })
    .await;
    let st = b.messages(alice, 10).unwrap().pop().unwrap();
    assert_eq!(b.attachment_read(st.file.unwrap().id).unwrap(), tiny_gif(1));

    // ---- share the whole pack; Bob previews, saves, and it survives a restart ----
    a.send_pack(bob, pack).unwrap();
    until("pack", || b.messages(alice, 10).unwrap().last().is_some_and(|m| m.kind == "pack" && m.file.as_ref().unwrap().done)).await;
    let att = b.messages(alice, 10).unwrap().pop().unwrap().file.unwrap().id;
    let preview = b.pack_preview(att).unwrap();
    assert_eq!((preview["name"].as_str(), preview["author_name"].as_str()), (Some("Cats"), Some("Alice")));
    assert_eq!(preview["stickers"].as_array().unwrap().len(), 2);
    let saved = b.pack_save(att).unwrap();
    assert!(b.pack_save(att).is_err());
    assert!(b.pack_rename(saved, "Mine now").is_err()); // someone else's pack stays as signed
    b.stop();
    drop(b);
    tokio::time::sleep(Duration::from_millis(400)).await;
    let b = start(&db);
    let packs = b.packs().unwrap();
    assert_eq!(packs[0]["name"], "Cats");
    assert_eq!(packs[0]["own"], false);
    assert_eq!(packs[0]["stickers"].as_array().unwrap().len(), 2);
    a.stop();
    b.stop();
    // Leave nothing behind on disk.
    drop((a, b));
    tokio::time::sleep(Duration::from_millis(500)).await;
    for d in [&da, &db] {
        let _ = std::fs::remove_dir_all(d);
    }
}
