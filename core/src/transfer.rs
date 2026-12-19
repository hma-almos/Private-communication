//! Moving the account from an old device to a new one, directly.
//!
//! The new device shows a code (as a QR picture or text) holding its address
//! and a one-time secret. The old device connects, both run a fresh hybrid
//! key agreement mixed with that secret, and both then show the same six
//! digits. The digits also depend on a random value from each side, and the
//! new device commits to its value before it sees the other one, so neither
//! side (nor anyone in between) can steer the digits to a chosen result.
//! Only after the person confirms the digits on BOTH devices does the old
//! device send the account, as one encrypted archive. The new device unpacks
//! it and takes a new identity key signed over by the old one.

use crate::archive;
use crate::crypto::{self, hkdf32, Ephemeral};
use crate::node::{self, Config, Node};
use crate::session::{self, read_frame, write_frame, Receiver, Sender};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::Serialize;
use std::net::{SocketAddr, SocketAddrV6};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

const PREFIX: &str = "dchat-move:";
const MAGIC: &[u8; 4] = b"DCM1";
const PIECE: usize = 128 * 1024;
const WAIT: Duration = Duration::from_secs(600);
const STALL: Duration = Duration::from_secs(120); // no data for this long: give up
const UNPACK: Duration = Duration::from_secs(3600); // a large account on a slow device
const MAX_ARCHIVE: u64 = 1 << 37; // 128 GB: far more than any real account

#[derive(Clone, Serialize, Default)]
pub struct State {
    /// waiting, code (compare the digits), moving, done or failed
    pub stage: String,
    pub code: String,
    pub moved: u64,
    pub total: u64,
    pub error: String,
}

pub struct Transfer {
    state: Mutex<State>,
    confirmed: Notify,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    cleanup: Mutex<Vec<PathBuf>>,
}

impl Transfer {
    fn new() -> Arc<Self> {
        Arc::new(Transfer {
            state: Mutex::new(State { stage: "waiting".into(), ..State::default() }),
            confirmed: Notify::new(),
            task: Mutex::default(),
            cleanup: Mutex::default(),
        })
    }

    pub fn status(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    /// The person has compared the digits on both screens. Ignored unless
    /// the digits are on screen right now.
    pub fn confirm(&self) {
        if self.state.lock().unwrap().stage == "code" {
            self.confirmed.notify_one();
        }
    }

    pub fn cancel(&self) {
        if let Some(t) = self.task.lock().unwrap().take() {
            t.abort();
        }
        for f in self.cleanup.lock().unwrap().drain(..) {
            let _ = std::fs::remove_file(f);
        }
    }

    fn set(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state.lock().unwrap());
    }

    fn run(self: &Arc<Self>, rt: &tokio::runtime::Handle, work: impl std::future::Future<Output = Result<()>> + Send + 'static) {
        let me = self.clone();
        *self.task.lock().unwrap() = Some(rt.spawn(async move {
            match work.await {
                Ok(()) => me.set(|s| s.stage = "done".into()),
                Err(e) => me.set(|s| {
                    s.stage = "failed".into();
                    s.error = e.to_string();
                }),
            }
            for f in me.cleanup.lock().unwrap().drain(..) {
                let _ = std::fs::remove_file(f);
            }
        }));
    }
}

fn encode_link(secret: &[u8; 32], addrs: &[SocketAddrV6]) -> String {
    let mut b = vec![1u8];
    b.extend_from_slice(secret);
    b.push(addrs.len() as u8);
    for a in addrs {
        b.extend_from_slice(&a.ip().octets());
        b.extend_from_slice(&a.port().to_be_bytes());
    }
    format!("{PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b))
}

fn decode_link(link: &str) -> Result<([u8; 32], Vec<SocketAddrV6>)> {
    let bad = || anyhow!("this is not a valid transfer code");
    let body = link.trim().strip_prefix(PREFIX).ok_or_else(bad)?;
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).map_err(|_| bad())?;
    if b.len() < 34 || b[0] != 1 || b.len() != 34 + b[33] as usize * 18 {
        return Err(bad());
    }
    let addrs = b[34..]
        .chunks(18)
        .map(|c| SocketAddrV6::new(<[u8; 16]>::try_from(&c[..16]).unwrap().into(), u16::from_be_bytes([c[16], c[17]]), 0, 0))
        .collect();
    Ok((b[1..33].try_into().unwrap(), addrs))
}

type Tx = Sender<quinn::SendStream>;
type Rx = Receiver<quinn::RecvStream>;

/// The two channel keys, and a key the check code is later derived from.
fn derive(dh: [u8; 32], kem: [u8; 32], hello1: &[u8], hello2: &[u8], bind: &[u8], secret: &[u8; 32]) -> ([u8; 32], [u8; 32], [u8; 32]) {
    let shared = [dh, kem].concat();
    let th = crypto::sha256(&[b"dchat-move-v1", hello1, hello2, bind, secret]);
    (hkdf32(&th, &shared, b"old-to-new"), hkdf32(&th, &shared, b"new-to-old"), hkdf32(&th, &shared, b"code"))
}

fn commitment(nonce: &[u8]) -> [u8; 32] {
    crypto::sha256(&[b"dchat-move-commit", nonce])
}

/// Six digits both screens must agree on.
fn check_code(code_key: &[u8; 32], old_nonce: &[u8], new_nonce: &[u8]) -> String {
    let c = hkdf32(code_key, &[old_nonce, new_nonce].concat(), b"digits");
    let n = u32::from_be_bytes([c[0], c[1], c[2], c[3]]) % 1_000_000;
    format!("{:02} {:02} {:02}", n / 10000, n / 100 % 100, n % 100)
}

async fn greet(tx: &mut Tx, rx: &mut Rx) -> Result<()> {
    // Proves both sides hold the one-time secret from the code.
    tx.send(b"hello").await?;
    if rx.recv().await.map_err(|_| anyhow!("the transfer code did not match"))? != b"hello" {
        bail!("the transfer code did not match");
    }
    Ok(())
}

// ------------------------------------------------------------ new device

/// Starts waiting for the old device. Returns the code to show and a handle
/// to follow progress. `cfg.dir` must not hold an account yet.
pub fn receive(cfg: Config, rt: &tokio::runtime::Handle) -> Result<(String, Arc<Transfer>)> {
    if crate::store::Store::exists(&cfg.dir) {
        bail!("there is already an account on this device");
    }
    std::fs::create_dir_all(&cfg.dir)?;
    let (server, _) = node::tls_configs()?;
    let (socket, port) = (0..50)
        .find_map(|_| {
            let p = 20000 + u16::from_be_bytes(crypto::random()) % 40000;
            node::bind(p).ok().map(|s| (s, p))
        })
        .context("could not open an IPv6 network port")?;
    let _guard = rt.enter();
    let endpoint = quinn::Endpoint::new(quinn::EndpointConfig::default(), Some(server), socket, Arc::new(quinn::TokioRuntime))?;
    let secret: [u8; 32] = crypto::random();
    let addrs: Vec<SocketAddrV6> =
        node::local_addrs(cfg.loopback).into_iter().map(|a| SocketAddrV6::new(a, port, 0, 0)).collect();
    if addrs.is_empty() {
        bail!("this network has no IPv6, so the old device cannot reach this one");
    }
    let link = encode_link(&secret, &addrs);
    let t = Transfer::new();
    let file = cfg.dir.join("incoming.dcbak");
    t.cleanup.lock().unwrap().push(file.clone());
    let me = t.clone();
    t.run(rt, async move {
        let work = async {
            // Callers that do not know the secret are dropped; keep waiting.
            let waiting = async {
                loop {
                    let incoming = endpoint.accept().await.context("stopped waiting")?;
                    if let Ok(Ok(ok)) = tokio::time::timeout(Duration::from_secs(5), accept_old(incoming, &secret, &me)).await {
                        break anyhow::Ok(ok);
                    }
                }
            };
            let (mut tx, mut rx, conn) =
                tokio::time::timeout(WAIT, waiting).await.map_err(|_| anyhow!("the old device did not connect in time"))??;
            #[derive(serde::Deserialize)]
            struct Head {
                size: u64,
                key: String,
            }
            // Nothing is accepted until the person has confirmed the digits
            // here as well.
            tokio::time::timeout(WAIT, me.confirmed.notified()).await.map_err(|_| anyhow!("not confirmed in time"))?;
            me.set(|s| s.stage = "moving".into());
            // The old device packs the account before it sends this, so wait long.
            let head = tokio::time::timeout(UNPACK, rx.recv()).await.map_err(|_| anyhow!("the old device sent nothing"))??;
            let head: Head = serde_json::from_slice(&head)?;
            if head.size == 0 || head.size > MAX_ARCHIVE {
                bail!("bad transfer");
            }
            let key: [u8; 32] = hex::decode(&head.key)?.try_into().map_err(|_| anyhow!("bad transfer"))?;
            me.set(|s| s.total = head.size);
            let mut out = tokio::fs::File::create(&file).await?;
            let mut got = 0u64;
            while got < head.size {
                let piece = tokio::time::timeout(STALL, rx.recv())
                    .await
                    .map_err(|_| anyhow!("the transfer stopped"))?
                    .context("the connection was lost during the transfer")?;
                out.write_all(&piece).await?;
                got += piece.len() as u64;
                me.set(|s| s.moved = got);
            }
            out.sync_all().await?;
            drop(out);
            let (f, c) = (file.clone(), Config { dir: cfg.dir.clone(), device_secret: cfg.device_secret.clone(), loopback: cfg.loopback });
            let unpacked = tokio::task::spawn_blocking(move || {
                archive::import(&f, key, &c.dir, &c.device_secret)?;
                node::rotate_identity(&c)
            })
            .await?;
            let _ = tx.send(if unpacked.is_ok() { b"done" } else { b"fail" }).await;
            // Give the last message time to leave before the socket closes.
            tokio::time::sleep(Duration::from_millis(300)).await;
            conn.close(0u32.into(), b"");
            unpacked
        };
        // Only the waiting steps have time limits; a large account may take
        // as long as it needs to move.
        work.await
    });
    Ok((link, t))
}

async fn accept_old(incoming: quinn::Incoming, secret: &[u8; 32], t: &Transfer) -> Result<(Tx, Rx, quinn::Connection)> {
    let conn = incoming.await?;
    let (mut send, mut recv) = conn.accept_bi().await?;
    let hello1 = read_frame(&mut recv, 4096).await?;
    if hello1.len() != 4 + 32 + crypto::KEM_EK_LEN || &hello1[..4] != MAGIC {
        bail!("bad handshake");
    }
    let eph = Ephemeral::new();
    let dh = eph.dh(hello1[4..36].try_into().unwrap())?;
    let (ct, kem) = crypto::kem_encapsulate(&hello1[36..])?;
    let hello2 = [eph.x_pub.as_slice(), &ct].concat();
    write_frame(&mut send, &hello2).await?;
    let (old_to_new, new_to_old, code_key) = derive(dh, kem, &hello1, &hello2, &node::binding(&conn)?, secret);
    let (mut tx, mut rx) = session::channel(recv, send, new_to_old, old_to_new);
    greet(&mut tx, &mut rx).await?;
    // Commit to our random value, learn theirs, then reveal ours.
    let mine: [u8; 32] = crypto::random();
    tx.send(&commitment(&mine)).await?;
    let theirs = rx.recv().await?;
    if theirs.len() != 32 {
        bail!("bad handshake");
    }
    tx.send(&mine).await?;
    let code = check_code(&code_key, &theirs, &mine);
    t.set(|s| {
        s.stage = "code".into();
        s.code = code;
    });
    Ok((tx, rx, conn))
}

// ------------------------------------------------------------ old device

/// Connects to the new device named in `link`. After `confirm()` the account
/// is sent. The caller erases this device once the stage is "done".
pub fn send(node: &Node, link: &str, rt: &tokio::runtime::Handle) -> Result<Arc<Transfer>> {
    let (secret, addrs) = decode_link(link)?;
    let t = Transfer::new();
    let file = node.dir().join("outgoing.dcbak");
    t.cleanup.lock().unwrap().push(file.clone());
    let (me, node) = (t.clone(), node.clone());
    t.run(rt, async move {
        let mut found = None;
        for a in addrs.iter().filter_map(|a| node::parse_addr(&a.to_string(), node.loopback())) {
            if let Ok(Ok(ok)) = tokio::time::timeout(Duration::from_secs(6), dial_new(&node, a, &secret)).await {
                found = Some(ok);
                break;
            }
        }
        let (mut tx, mut rx, code, conn) =
            found.context("could not reach the new device. Both devices need IPv6 and must be able to reach each other.")?;
        me.set(|s| {
            s.stage = "code".into();
            s.code = code;
        });
        tokio::time::timeout(WAIT, me.confirmed.notified()).await.map_err(|_| anyhow!("not confirmed in time"))?;

        me.set(|s| s.stage = "moving".into());
        let key: [u8; 32] = crypto::random();
        let (n, f) = (node.clone(), file.clone());
        tokio::task::spawn_blocking(move || n.archive_to(&f, key)).await??;
        let size = tokio::fs::metadata(&file).await?.len();
        me.set(|s| s.total = size);
        tx.send(&serde_json::to_vec(&serde_json::json!({"size": size, "key": hex::encode(key)}))?).await?;
        let mut src = tokio::fs::File::open(&file).await?;
        let mut buf = vec![0u8; PIECE];
        let mut sent = 0u64;
        while sent < size {
            let n = src.read(&mut buf).await?;
            if n == 0 {
                bail!("the archive ended early");
            }
            tokio::time::timeout(STALL, tx.send(&buf[..n]))
                .await
                .map_err(|_| anyhow!("the transfer stopped"))?
                .context("the connection was lost during the transfer")?;
            sent += n as u64;
            me.set(|s| s.moved = sent);
        }
        let reply = tokio::time::timeout(UNPACK, rx.recv()).await.map_err(|_| anyhow!("no confirmation from the new device"))??;
        conn.close(0u32.into(), b"");
        if reply != b"done" {
            bail!("the new device could not unpack the account. Nothing was changed here.");
        }
        Ok(())
    });
    Ok(t)
}

async fn dial_new(node: &Node, addr: SocketAddr, secret: &[u8; 32]) -> Result<(Tx, Rx, String, quinn::Connection)> {
    let conn = node.dial_raw(addr)?.await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    let eph = Ephemeral::new();
    let (kem_secret, ek) = crypto::kem_generate();
    let hello1 = [MAGIC.as_slice(), &eph.x_pub, &ek].concat();
    write_frame(&mut send, &hello1).await?;
    let hello2 = read_frame(&mut recv, 4096).await?;
    if hello2.len() != 32 + crypto::KEM_CT_LEN {
        bail!("bad handshake");
    }
    let dh = eph.dh(hello2[..32].try_into().unwrap())?;
    let kem = crypto::kem_decapsulate(&kem_secret, &hello2[32..])?;
    let (old_to_new, new_to_old, code_key) = derive(dh, kem, &hello1, &hello2, &node::binding(&conn)?, secret);
    let (mut tx, mut rx) = session::channel(recv, send, old_to_new, new_to_old);
    greet(&mut tx, &mut rx).await?;
    // The new device committed to its random value before seeing ours.
    let promised = rx.recv().await?;
    let mine: [u8; 32] = crypto::random();
    tx.send(&mine).await?;
    let theirs = rx.recv().await?;
    if theirs.len() != 32 || promised != commitment(&theirs) {
        bail!("the new device did not keep to the check-code steps");
    }
    Ok((tx, rx, check_code(&code_key, &mine, &theirs), conn))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_round_trip() {
        let addrs = vec!["[2001:db8::5]:4000".parse().unwrap(), "[fd00::1]:4001".parse().unwrap()];
        let link = encode_link(&[9; 32], &addrs);
        let (secret, back) = decode_link(&link).unwrap();
        assert_eq!((secret, back), ([9; 32], addrs));
        assert!(decode_link("dchat:AAAA").is_err());
        assert!(decode_link("dchat-move:AAAA").is_err());
    }

    #[test]
    fn codes_differ_when_anything_differs() {
        let a = derive([1; 32], [2; 32], b"h1", b"h2", b"tls", &[3; 32]);
        assert_eq!(a.2, derive([1; 32], [2; 32], b"h1", b"h2", b"tls", &[3; 32]).2);
        let code = check_code(&a.2, b"old", b"new");
        assert_eq!(code.len(), 8);
        // Either side's random value changes the digits.
        assert_ne!(code, check_code(&a.2, b"old", b"other"));
        assert_ne!(code, check_code(&a.2, b"other", b"new"));
        assert_ne!(commitment(b"new"), commitment(b"other"));
        // Another TLS session (someone in the middle) or another secret.
        assert_ne!(a.0, derive([1; 32], [2; 32], b"h1", b"h2", b"other", &[3; 32]).0);
        assert_ne!(a.0, derive([1; 32], [2; 32], b"h1", b"h2", b"tls", &[4; 32]).0);
    }
}
