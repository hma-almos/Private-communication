//! The running node: one IPv6-only UDP socket that both listens and dials,
//! one encrypted session per contact, and a message queue that survives
//! restarts. There is no server of any kind.
//!
//! Dialing every known address of every offline contact from the listening
//! socket is also what opens home-router and carrier firewalls: when both
//! sides do it, each one's outgoing packets let the other's packets in.

use crate::archive;
use crate::blob::{self, BlobReader, BlobWriter, CHUNK};
use crate::succession;
use crate::crypto::{self, hkdf32, Identity, PublicIdentity};
use crate::session::{self, read_frame, write_frame, Peer};
use crate::store::{status, Att, Contact, Group, Member, Message, Owed, Pack, Store};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::sync::Notify;

const ALPN: &[u8] = b"dchat/1";
const INVITE_PREFIX: &str = "dchat:";
const INVITE_LIFETIME_SECS: u64 = 24 * 3600;
const MAX_TEXT_BYTES: usize = 32 * 1024;
const MAX_ADDRS: usize = 8;
const DIAL_EVERY: Duration = Duration::from_secs(8);
const DIAL_TIMEOUT: Duration = Duration::from_secs(6);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_LIFETIME: Duration = Duration::from_secs(3600); // then new keys
const UNKNOWN_CALLS_PER_MINUTE: u32 = 12; // per /64 network
const MAX_PENDING_HANDSHAKES: usize = 64;
const MAX_PENDING_PER_NET: u32 = 3; // unfinished handshakes from one /64
const RESERVED_FOR_CONTACTS: usize = 32; // extra slots only known networks may use
const MAX_REPLY_BACKLOG: u64 = 4000; // replies waiting to be written to one peer
const MAX_FILE_BYTES: u64 = 8 << 30;
const MAX_INLINE_BYTES: u64 = 64 << 20; // voice, pictures, packs: read into memory
const MAX_PACK_STICKERS: usize = 120;
const PACK_MIME: &str = "application/x-dchat-pack";
const CALL_KINDS: [&str; 7] = ["offer", "answer", "ice", "ring", "end", "decline", "busy"];
const MAX_CALL_LOG: usize = 200;
const MAX_GROUP: usize = 50;
const MAX_GROUPS: usize = 200;
const MAX_INVITES_PER_CONTACT: usize = 5; // unanswered group invitations
const MAX_HIDDEN_CONTACTS: usize = 1000;
const MAX_PENDING_FILES: usize = 300; // per contact
const AUTO_FETCH_BYTES: u64 = 32 << 20; // larger files wait for a tap
const MAX_PACK_BYTES: u64 = 16 << 20;
const MAX_SERVES: usize = 4; // file streams served to one contact at once
const FRAMES_PER_SECOND: u32 = 300;
const WRITER_STUCK_MS: u64 = 30_000;
const MAX_REVOKED: usize = 5000;
const MOVES_PER_DAY: usize = 3; // device changes accepted from one contact
const STRANGERS_PER_HOUR: u32 = 100; // new group-only members taken on
const HIDDEN_DIAL_EVERY: Duration = Duration::from_secs(60);
const KINDS: [&str; 5] = ["text", "file", "voice", "sticker", "pack"];

pub struct Config {
    pub dir: PathBuf,
    pub device_secret: Vec<u8>,
    /// Also offer and accept the loopback address. For tests on one machine.
    pub loopback: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t")]
enum Frame {
    Msg {
        mid: String,
        ts: u64,
        text: String,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        file: Option<FileMeta>,
        #[serde(default)]
        dur: u64,
    },
    Ack { mid: String, kind: i32, sig: String },
    /// A group message or a change to the group, sent to each member over
    /// the pairwise encrypted session.
    Group {
        gid: String,
        mid: String,
        ts: u64,
        kind: String, // "text", "roster" or "leave"
        #[serde(default)]
        text: String,
        #[serde(default)]
        roster: Option<Roster>,
    },
    /// Call set-up (offer, answer, network candidates, hang-up). Never stored:
    /// a call only exists while both devices are connected.
    Call {
        id: String,
        kind: String,
        data: String,
        #[serde(default)]
        sig: String,
    },
    Addrs { addrs: Vec<String> },
}

/// Who is in a group. Only the admin sends these, over their own
/// authenticated session, and each one has a higher `epoch` than the last.
#[derive(Serialize, Deserialize, Clone)]
struct Roster {
    name: String,
    admin: String,
    epoch: u64,
    members: Vec<Member>,
}

/// What a message says about its attached file. The bytes are fetched
/// separately, on their own stream, and checked against `hash`.
#[derive(Serialize, Deserialize, Clone)]
struct FileMeta {
    name: String,
    mime: String,
    size: u64,
    hash: String,
}

#[derive(Serialize, Deserialize)]
struct FetchRequest {
    hash: String,
    offset: u64,
}

#[derive(Serialize, Deserialize)]
struct FetchReply {
    ok: bool,
    size: u64,
}

/// A sticker pack as it travels in a chat.
#[derive(Serialize, Deserialize)]
struct Bundle {
    v: u32,
    pid: String,
    name: String,
    author: String,
    author_name: String,
    sig: String,
    stickers: Vec<String>,
}

pub enum Source<'a> {
    Path(&'a std::path::Path),
    Bytes(&'a [u8]),
}

struct Sess {
    sid: u64,
    wake: Arc<Notify>, // "look for files to download"
    tx: UnboundedSender<Frame>,
    preferred: bool,
    conn: quinn::Connection,
}

struct Inner {
    cfg: Config,
    store: Mutex<Store>,
    id: Identity,
    fp: [u8; 32],
    /// Proof that this identity continues the account's earlier ones.
    chain: Vec<Vec<u8>>,
    endpoint: quinn::Endpoint,
    client: quinn::ClientConfig,
    port: u16,
    sessions: Mutex<HashMap<i64, Sess>>,
    dialing: Mutex<HashSet<i64>>,
    events: Mutex<mpsc::Sender<String>>,
    limiter: Mutex<HashMap<[u8; 8], (Instant, u32)>>,
    pending: AtomicU64,
    /// Unfinished handshakes per /64, and the /64s contacts were last seen in.
    pending_nets: Mutex<HashMap<[u8; 8], u32>>,
    known_nets: Mutex<HashSet<[u8; 8]>>,
    incoming_seen: AtomicBool,
    served: AtomicU64,
    next_sid: AtomicU64,
    kick: Notify,
    /// Group members just learnt about, to be dialled once straight away.
    fresh: Mutex<HashSet<i64>>,
    /// How many group-only members were taken on in the current hour.
    strangers: Mutex<(Instant, u32)>,
    stopped: AtomicBool,
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn receipt_bytes(mid: &str, kind: i32) -> Vec<u8> {
    format!("dchat-receipt-v1|{mid}|{kind}").into_bytes()
}

// ------------------------------------------------------------------ addresses

fn is_global(a: &Ipv6Addr) -> bool {
    a.segments()[0] & 0xe000 == 0x2000
}

fn is_local_network(a: &Ipv6Addr) -> bool {
    a.segments()[0] & 0xfe00 == 0xfc00 // unique local addresses
}

/// This device's usable IPv6 addresses, internet-reachable ones first.
pub fn local_addrs(loopback: bool) -> Vec<Ipv6Addr> {
    let mut v: Vec<Ipv6Addr> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            IpAddr::V6(a) if is_global(&a) || is_local_network(&a) => Some(a),
            _ => None,
        })
        .collect();
    v.sort_by_key(|a| (!is_global(a), *a));
    v.dedup();
    if loopback {
        v.push(Ipv6Addr::LOCALHOST);
    }
    v.truncate(MAX_ADDRS);
    v
}

pub(crate) fn parse_addr(s: &str, loopback: bool) -> Option<SocketAddr> {
    let a: SocketAddrV6 = s.parse().ok()?;
    let ip = a.ip();
    let ok = is_global(ip) || is_local_network(ip) || (loopback && ip.is_loopback());
    (ok && a.port() != 0).then(|| SocketAddr::V6(SocketAddrV6::new(*ip, a.port(), 0, 0)))
}

// -------------------------------------------------------------------- invites

struct Invite {
    fp: [u8; 32],
    token: [u8; 16],
    expires: u64,
    addrs: Vec<SocketAddrV6>,
    name: String,
}

fn encode_invite(i: &Invite) -> String {
    let mut b = vec![1u8];
    b.extend_from_slice(&i.fp);
    b.extend_from_slice(&i.token);
    b.extend_from_slice(&i.expires.to_be_bytes());
    b.push(i.addrs.len() as u8);
    for a in &i.addrs {
        b.extend_from_slice(&a.ip().octets());
        b.extend_from_slice(&a.port().to_be_bytes());
    }
    b.extend_from_slice(i.name.as_bytes());
    format!("{INVITE_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b))
}

fn decode_invite(link: &str) -> Result<Invite> {
    let bad = || anyhow!("this is not a valid invite");
    let body = link.trim().strip_prefix(INVITE_PREFIX).ok_or_else(bad)?;
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).map_err(|_| bad())?;
    if b.len() < 58 || b[0] != 1 {
        return Err(bad());
    }
    let n = b[57] as usize;
    if n > MAX_ADDRS || b.len() < 58 + n * 18 {
        return Err(bad());
    }
    let addrs = b[58..58 + n * 18]
        .chunks(18)
        .map(|c| {
            let ip: [u8; 16] = c[..16].try_into().unwrap();
            SocketAddrV6::new(ip.into(), u16::from_be_bytes([c[16], c[17]]), 0, 0)
        })
        .collect();
    Ok(Invite {
        fp: b[1..33].try_into().unwrap(),
        token: b[33..49].try_into().unwrap(),
        expires: u64::from_be_bytes(b[49..57].try_into().unwrap()),
        addrs,
        name: String::from_utf8(b[58 + n * 18..].to_vec()).map_err(|_| bad())?.chars().take(64).collect(),
    })
}

// ------------------------------------------------------------------------ TLS
//
// QUIC's TLS layer here only hides traffic from passive observers. Its
// certificates are throwaway and deliberately not checked: the handshake in
// `session.rs` authenticates both identities and is bound to this TLS session
// through exported keying material, so tampering with TLS breaks that step.

#[derive(Debug)]
struct AnyCert(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &rustls::pki_types::CertificateDer<'_>,
        d: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(m, c, d, &self.0.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

pub(crate) fn tls_configs() -> Result<(quinn::ServerConfig, quinn::ClientConfig)> {
    // The outer TLS key exchange is classical; the post-quantum protection
    // comes from the ML-KEM step of the inner handshake.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let ck = rcgen::generate_simple_self_signed(vec!["dchat".to_string()])?;
    let cert = rustls::pki_types::CertificateDer::from(ck.cert.der().to_vec());
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(ck.signing_key.serialize_der());

    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_secs(15)));
    transport.max_idle_timeout(Some(Duration::from_secs(45).try_into()?));
    transport.max_concurrent_bidi_streams(16u32.into());
    transport.max_concurrent_uni_streams(0u32.into());
    let transport = Arc::new(transport);

    let mut s = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key.into())?;
    s.alpn_protocols = vec![ALPN.to_vec()];
    let mut server =
        quinn::ServerConfig::with_crypto(Arc::new(quinn::crypto::rustls::QuicServerConfig::try_from(s)?));
    server.transport_config(transport.clone());

    let mut c = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert(provider)))
        .with_no_client_auth();
    c.alpn_protocols = vec![ALPN.to_vec()];
    let mut client = quinn::ClientConfig::new(Arc::new(quinn::crypto::rustls::QuicClientConfig::try_from(c)?));
    client.transport_config(transport);
    Ok((server, client))
}

pub(crate) fn bind(port: u16) -> Result<std::net::UdpSocket> {
    let s = socket2::Socket::new(socket2::Domain::IPV6, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    s.set_only_v6(true)?; // no IPv4, by design
    s.bind(&SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0)).into())?;
    s.set_nonblocking(true)?;
    Ok(s.into())
}

// ----------------------------------------------------------------------- node

impl Node {
    /// Makes a new account in `cfg.dir`. The identity keys are generated here
    /// and never leave the device.
    pub fn create(cfg: &Config, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.len() > 64 {
            bail!("choose a name of 1 to 64 characters");
        }
        let store = Store::create(&cfg.dir, &cfg.device_secret)?;
        store.kv_set("seed", &hex::encode(Identity::generate().seed()))?;
        store.kv_set("name", &name)?;
        Ok(())
    }

    pub(crate) fn dir(&self) -> &std::path::Path {
        &self.inner.cfg.dir
    }

    pub(crate) fn loopback(&self) -> bool {
        self.inner.cfg.loopback
    }

    /// A bare connection from this node's socket, for the account transfer.
    pub(crate) fn dial_raw(&self, addr: SocketAddr) -> Result<quinn::Connecting> {
        Ok(self.inner.endpoint.connect_with(self.inner.client.clone(), addr, "dchat")?)
    }

    pub(crate) fn archive_to(&self, to: &std::path::Path, key: [u8; 32]) -> Result<()> {
        archive::export(&self.store(), to, key, crypto::random())
    }

    /// Writes the whole account to one encrypted file and returns the
    /// recovery phrase that opens it. The phrase is shown once and not kept.
    pub fn backup_export(&self, to: &std::path::Path) -> Result<String> {
        let phrase = archive::new_phrase();
        let salt: [u8; 16] = crypto::random();
        let key = archive::phrase_key(&phrase, &salt)?;
        archive::export(&self.store(), to, key, salt)?;
        Ok(phrase)
    }

    /// Sets up this device from a backup file. The account gets a new
    /// identity key, signed over by the old one, so contacts follow it here
    /// and stop accepting the device the backup came from.
    pub fn restore(cfg: &Config, file: &std::path::Path, phrase: &str) -> Result<()> {
        let key = archive::phrase_key(phrase, &archive::read_salt(file)?)?;
        archive::import(file, key, &cfg.dir, &cfg.device_secret)?;
        rotate_identity(cfg)
    }

    /// Unlocks storage and starts networking. Returns the node and the stream
    /// of events (JSON text) for the interface.
    pub fn start(cfg: Config, passcode: Option<&str>, rt: &tokio::runtime::Handle) -> Result<(Node, mpsc::Receiver<String>)> {
        let store = Store::open(&cfg.dir, &cfg.device_secret, passcode)?;
        let seed: String = store.kv_get("seed")?.context("account data is incomplete")?;
        let seed: [u8; 64] = hex::decode(seed)?.try_into().map_err(|_| anyhow!("damaged identity"))?;
        let id = Identity::from_seed(seed);
        let chain = load_chain(&store)?;

        // Keep the same port across restarts so contacts can find us again.
        let saved: Option<u16> = store.kv_get("port")?;
        // A port just released by a previous run can take a moment to free up.
        let rebind = |p: u16| {
            (0..20).find_map(|i| {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(100));
                }
                bind(p).ok()
            })
        };
        let (socket, port) = match saved.and_then(|p| rebind(p).map(|s| (s, p))) {
            Some(x) => x,
            None => {
                let mut found = None;
                for _ in 0..50 {
                    let p = 20000 + u16::from_be_bytes(crypto::random()) % 40000;
                    if let Ok(s) = bind(p) {
                        found = Some((s, p));
                        break;
                    }
                }
                found.context("could not open an IPv6 network port")?
            }
        };
        store.kv_set("port", &port)?;

        let (server, client) = tls_configs()?;
        let _guard = rt.enter();
        let endpoint = quinn::Endpoint::new(
            quinn::EndpointConfig::default(),
            Some(server),
            socket,
            Arc::new(quinn::TokioRuntime),
        )?;
        let (tx, rx) = mpsc::channel();
        let inner = Arc::new(Inner {
            fp: id.public().fingerprint(),
            id,
            chain,
            cfg,
            store: Mutex::new(store),
            endpoint,
            client,
            port,
            sessions: Mutex::default(),
            dialing: Mutex::default(),
            events: Mutex::new(tx),
            limiter: Mutex::default(),
            pending: AtomicU64::new(0),
            pending_nets: Mutex::default(),
            known_nets: Mutex::default(),
            incoming_seen: AtomicBool::new(false),
            served: AtomicU64::new(0),
            next_sid: AtomicU64::new(1),
            kick: Notify::new(),
            fresh: Mutex::default(),
            strangers: Mutex::new((Instant::now(), 0)),
            stopped: AtomicBool::new(false),
            tasks: Mutex::default(),
        });
        *inner.tasks.lock().unwrap() = vec![
            rt.spawn(accept_loop(inner.clone())),
            rt.spawn(dial_loop(inner.clone())),
            rt.spawn(address_watch(inner.clone())),
        ];
        Ok((Node { inner }, rx))
    }

    pub fn stop(&self) {
        self.inner.stopped.store(true, Ordering::SeqCst);
        self.inner.endpoint.close(0u32.into(), b"");
        self.inner.sessions.lock().unwrap().clear();
        // Ending the background tasks lets the socket and database close.
        for t in self.inner.tasks.lock().unwrap().drain(..) {
            t.abort();
        }
    }

    fn store(&self) -> std::sync::MutexGuard<'_, Store> {
        self.inner.store.lock().unwrap()
    }

    pub fn profile(&self) -> Result<Value> {
        let name: String = self.store().kv_get("name")?.unwrap_or_default();
        Ok(json!({
            "name": name,
            "fingerprint": hex::encode(self.inner.fp),
            "port": self.inner.port,
            "passcode": Store::has_passcode(&self.inner.cfg.dir),
        }))
    }

    /// The connection test from the SRS, in plain words.
    pub fn net_status(&self) -> Value {
        let addrs = local_addrs(false);
        let global = addrs.iter().any(is_global);
        let incoming = self.inner.incoming_seen.load(Ordering::Relaxed);
        let (level, summary) = if !global && addrs.is_empty() {
            ("none", "This network has no IPv6. You cannot reach anyone from here. Try mobile data or a different Wi-Fi.")
        } else if !global {
            ("local", "This network has IPv6 only for nearby devices. You can chat with people on the same network, but not over the internet.")
        } else if incoming {
            ("good", "IPv6 works, and a contact has reached this device directly.")
        } else {
            ("ok", "IPv6 works. Whether others can reach you is only known once a contact connects. If someone cannot connect, ask them to add your code too, so both devices try at the same moment.")
        };
        json!({
            "level": level,
            "summary": summary,
            "port": self.inner.port,
            "addrs": addrs.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            "incoming": incoming,
            "online": self.inner.sessions.lock().unwrap().len(),
            "served_bytes": self.inner.served.load(Ordering::Relaxed),
        })
    }

    /// A one-time link (also shown as a QR code) that lets one person add us.
    pub fn create_invite(&self) -> Result<Value> {
        let token: [u8; 16] = crypto::random();
        let expires = now_ms() / 1000 + INVITE_LIFETIME_SECS;
        let store = self.store();
        store.invite_add(&token, expires)?;
        let addrs = local_addrs(self.inner.cfg.loopback)
            .into_iter()
            .map(|a| SocketAddrV6::new(a, self.inner.port, 0, 0))
            .collect::<Vec<_>>();
        let name: String = store.kv_get("name")?.unwrap_or_default();
        let link = encode_invite(&Invite { fp: self.inner.fp, token, expires, addrs: addrs.clone(), name });
        Ok(json!({ "link": link, "expires": expires * 1000, "reachable": !addrs.is_empty() }))
    }

    /// Adds the person who made this invite and starts connecting to them.
    pub fn add_contact(&self, link: &str) -> Result<Value> {
        let inv = decode_invite(link)?;
        if inv.expires <= now_ms() / 1000 {
            bail!("this invite has expired. Ask for a new one.");
        }
        if inv.fp == self.inner.fp {
            bail!("this is your own invite");
        }
        let revoked: Vec<String> = self.store().kv_get("revoked")?.unwrap_or_default();
        if revoked.contains(&hex::encode(inv.fp)) {
            bail!("this code is from a device that has been replaced. Ask for a new one.");
        }
        let fp = hex::encode(inv.fp);
        let addrs: Vec<String> = inv
            .addrs
            .iter()
            .filter_map(|a| parse_addr(&a.to_string(), self.inner.cfg.loopback))
            .map(|a| a.to_string())
            .collect();
        let store = self.store();
        let mut c = match store.contact_by_fp(&fp)? {
            Some(mut c) => {
                // Already known: just refresh where to find them.
                for a in addrs.into_iter().rev() {
                    c.addrs.retain(|x| x != &a);
                    c.addrs.insert(0, a);
                }
                c.addrs.truncate(MAX_ADDRS);
                // Known only through a group, or never connected: their
                // invite still has to be presented so they accept us too.
                if c.hidden || c.pubkey.is_none() {
                    c.token = Some(hex::encode(inv.token));
                }
                c.hidden = false;
                c
            }
            None => Contact {
                id: 0,
                fp,
                name: if inv.name.is_empty() { "New contact".into() } else { inv.name },
                pubkey: None,
                addrs,
                verified: false,
                token: Some(hex::encode(inv.token)),
                created: now_ms(),
                hidden: false,
                moved: vec![],
            },
        };
        store.contact_put(&mut c)?;
        drop(store);
        self.inner.emit(json!({"t": "contact", "id": c.id}));
        self.inner.kick.notify_waiters();
        Ok(json!({ "id": c.id }))
    }

    pub fn contacts(&self) -> Result<Value> {
        // Lock order everywhere: sessions, then store.
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        let mut out = vec![];
        for g in store.groups()? {
            let chat = -g.id;
            out.push(json!({
                "id": chat,
                "name": g.name,
                "group": true,
                "members": g.members.len(),
                "left": g.left,
                "pending": g.pending,
                "verified": false,
                "online": false,
                "connected_once": true,
                "unread": store.count(chat, false, status::IN_UNREAD)?,
                "waiting": store.count(chat, true, status::WAITING)?,
                "last": store.last_message(chat)?,
            }));
        }
        for c in store.contacts()?.into_iter().filter(|c| !c.hidden) {
            let last = store.last_message(c.id)?;
            out.push(json!({
                "id": c.id,
                "name": c.name,
                "verified": c.verified,
                "online": sessions.contains_key(&c.id),
                "connected_once": c.pubkey.is_some(),
                "unread": store.count(c.id, false, status::IN_UNREAD)?,
                "waiting": store.count(c.id, true, status::WAITING)?,
                "last": last,
            }));
        }
        // Most recent conversation first.
        out.sort_by_key(|c| std::cmp::Reverse(c["last"]["ts"].as_u64().unwrap_or(0)));
        Ok(Value::Array(out))
    }

    pub fn contact(&self, id: i64) -> Result<Value> {
        let c = self.store().contact(id)?.context("no such contact")?;
        let their: [u8; 32] = hex::decode(&c.fp)?.try_into().map_err(|_| anyhow!("bad fingerprint"))?;
        Ok(json!({
            "id": c.id,
            "name": c.name,
            "verified": c.verified,
            "online": self.inner.sessions.lock().unwrap().contains_key(&id),
            "connected_once": c.pubkey.is_some(),
            "safety_number": crypto::safety_number(&self.inner.fp, &their),
            "addrs": c.addrs,
        }))
    }

    pub fn set_verified(&self, id: i64, verified: bool) -> Result<()> {
        let store = self.store();
        let mut c = store.contact(id)?.context("no such contact")?;
        c.verified = verified;
        store.contact_put(&mut c)?;
        drop(store);
        self.inner.emit(json!({"t": "contact", "id": id}));
        Ok(())
    }

    pub fn rename_contact(&self, id: i64, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.len() > 64 {
            bail!("choose a name of 1 to 64 characters");
        }
        let store = self.store();
        let mut c = store.contact(id)?.context("no such contact")?;
        c.name = name.into();
        store.contact_put(&mut c)?;
        drop(store);
        self.inner.emit(json!({"t": "contact", "id": id}));
        Ok(())
    }

    pub fn delete_contact(&self, id: i64) -> Result<()> {
        if let Some(s) = self.inner.sessions.lock().unwrap().remove(&id) {
            s.conn.close(0u32.into(), b"");
        }
        self.store().contact_delete(id)?;
        self.inner.emit(json!({"t": "contact", "id": id}));
        Ok(())
    }

    pub fn messages(&self, contact: i64, limit: i64) -> Result<Vec<Message>> {
        self.store().messages(contact, limit.clamp(1, 2000))
    }

    /// Saves the message first, then sends it if the contact is connected.
    /// Otherwise it waits in the queue and goes out at the next connection.
    pub fn send_text(&self, contact: i64, text: &str) -> Result<Message> {
        if text.trim().is_empty() {
            bail!("the message is empty");
        }
        if text.len() > MAX_TEXT_BYTES {
            bail!("the message is too long");
        }
        let mid = hex::encode(crypto::random::<16>());
        // The session lock keeps queue order: see `register`.
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        store.contact(contact)?.context("no such contact")?;
        let msg = store
            .message_add(contact, &mid, true, status::WAITING, now_ms(), text)?
            .context("could not save the message")?;
        drop(store);
        if let Some(s) = sessions.get(&contact) {
            let _ = s.tx.send(Frame::Msg { mid, ts: msg.ts, text: text.into(), kind: "text".into(), file: None, dur: 0 });
        }
        Ok(msg)
    }

    /// Sends a file, voice message, sticker or sticker pack. The bytes are
    /// encrypted into local storage first; the contact's device then fetches
    /// them, and can continue after an interruption.
    #[allow(clippy::too_many_arguments)]
    pub fn send_file(&self, contact: i64, kind: &str, source: Source, name: &str, mime: &str, text: &str, dur: u64) -> Result<Message> {
        if !KINDS[1..].contains(&kind) {
            bail!("unknown message type");
        }
        if text.len() > MAX_TEXT_BYTES {
            bail!("the caption is too long");
        }
        let mut mime = mime.to_string();
        if let (Source::Bytes(b), "sticker") = (&source, kind) {
            mime = blob::check_sticker(b)?.to_string();
        } else if kind == "sticker" {
            bail!("stickers are sent from a pack");
        }
        let (key, blob_id) = (crypto::random::<32>(), hex::encode(crypto::random::<16>()));
        let path = {
            let store = self.store();
            store.contact(contact)?.context("no such contact")?;
            store.blob_path(&blob_id)
        };
        // Encrypting a large file takes a while; no locks are held meanwhile.
        let imported = match source {
            Source::Path(p) => std::fs::File::open(p)
                .context("could not open the file")
                .and_then(|mut f| blob::import(&mut f, &path, key)),
            Source::Bytes(mut b) => blob::import(&mut b, &path, key),
        };
        let (hash, size) = imported.inspect_err(|_| {
            let _ = std::fs::remove_file(&path);
        })?;
        let limit = max_bytes(kind);
        if size == 0 || size > limit {
            let _ = std::fs::remove_file(&path);
            bail!(if size == 0 { "the file is empty" } else { "the file is too large" });
        }
        let mid = hex::encode(crypto::random::<16>());
        let mut att = Att {
            id: 0, contact, out: true, mid: mid.clone(), name: clean_name(name), mime: clean_mime(&mime),
            size, hash, have: size, done: true, failed: false, wanted: true, key: hex::encode(key), blob: blob_id,
        };
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        // The same bytes already stored (a sticker sent twice): keep one copy.
        if let Some(same) = store.att_complete(&att.hash)? {
            let _ = std::fs::remove_file(&path);
            att.key = same.key;
            att.blob = same.blob;
        }
        store.att_put(&mut att)?;
        let msg = store
            .message_add_full(contact, &mid, true, status::WAITING, now_ms(), text, kind, Some(att.id), dur)?
            .context("could not save the message")?;
        let frame = frame_of(&store, &msg)?;
        drop(store);
        if let Some(s) = sessions.get(&contact) {
            let _ = s.tx.send(frame);
        }
        Ok(msg)
    }

    fn done_att(&self, id: i64) -> Result<(Att, std::path::PathBuf)> {
        let store = self.store();
        let att = store.att(id)?.context("no such file")?;
        if !att.done {
            bail!("this file has not fully arrived yet");
        }
        let path = store.blob_path(&att.blob);
        Ok((att, path))
    }

    /// The whole file in memory. For pictures, stickers and voice messages.
    pub fn attachment_read(&self, id: i64) -> Result<Vec<u8>> {
        let (att, path) = self.done_att(id)?;
        let data = BlobReader::open(&path, att.key_bytes()?)?.read_all(MAX_INLINE_BYTES)?;
        if data.len() as u64 != att.size {
            bail!("the stored file is damaged"); // cut short on disk
        }
        Ok(data)
    }

    /// Writes a decrypted copy where the person chose to save it.
    pub fn attachment_export(&self, id: i64, to: &std::path::Path) -> Result<()> {
        let (att, path) = self.done_att(id)?;
        BlobReader::open(&path, att.key_bytes()?)?.export(to)?;
        if std::fs::metadata(to)?.len() != att.size {
            let _ = std::fs::remove_file(to);
            bail!("the stored file is damaged");
        }
        Ok(())
    }

    // --------------------------------------------------------------- groups

    fn me(&self) -> Member {
        Member {
            fp: hex::encode(self.inner.fp),
            name: self.my_name(),
            addrs: local_addrs(self.inner.cfg.loopback)
                .into_iter()
                .map(|a| SocketAddrV6::new(a, self.inner.port, 0, 0).to_string())
                .collect(),
        }
    }

    fn group_of(store: &Store, chat: i64) -> Result<Group> {
        store.group(-chat)?.context("no such group")
    }

    fn admin_group(&self, store: &Store, chat: i64) -> Result<Group> {
        let g = Self::group_of(store, chat)?;
        if g.admin != hex::encode(self.inner.fp) || g.left {
            bail!("only the person who made the group can change it");
        }
        Ok(g)
    }

    /// Queues `frame` for a member and sends it now if they are connected.
    fn owe(&self, store: &Store, sessions: &HashMap<i64, Sess>, member_fp: &str, chat: i64, ack: &str, frame: &Frame) -> Result<()> {
        let Some(c) = store.contact_by_fp(member_fp)? else { return Ok(()) };
        store.owed_add(c.id, &Owed { chat, ack: ack.into(), frame: serde_json::to_string(frame)? })?;
        if let Some(s) = sessions.get(&c.id) {
            let _ = s.tx.send(serde_json::from_str(&serde_json::to_string(frame)?)?);
        }
        Ok(())
    }

    /// Tells everyone concerned who is in the group now.
    fn send_roster(&self, store: &Store, sessions: &HashMap<i64, Sess>, g: &Group, also: &[String]) -> Result<()> {
        let me = hex::encode(self.inner.fp);
        let frame = Frame::Group {
            gid: g.gid.clone(),
            mid: format!("roster:{}:{}", g.gid, g.epoch),
            ts: now_ms(),
            kind: "roster".into(),
            text: String::new(),
            roster: Some(Roster { name: g.name.clone(), admin: g.admin.clone(), epoch: g.epoch, members: g.members.clone() }),
        };
        let ack = format!("roster:{}:{}", g.gid, g.epoch);
        for fp in g.members.iter().map(|m| &m.fp).chain(also).filter(|fp| **fp != me) {
            self.owe(store, sessions, fp, 0, &ack, &frame)?;
        }
        Ok(())
    }

    fn member_from(c: &Contact) -> Member {
        Member { fp: c.fp.clone(), name: c.name.clone(), addrs: c.addrs.clone() }
    }

    /// Makes a private group with some of your contacts. You manage it.
    pub fn group_create(&self, name: &str, contacts: &[i64]) -> Result<i64> {
        let name = pack_name(name).map_err(|_| anyhow!("choose a group name of 1 to 40 characters"))?;
        let me = self.me(); // before taking the locks: it reads the name from storage
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        let mut members = vec![me];
        for id in contacts {
            let c = store.contact(*id)?.context("no such contact")?;
            if !members.iter().any(|m| m.fp == c.fp) {
                members.push(Self::member_from(&c));
            }
        }
        if members.len() < 2 {
            bail!("pick at least one contact");
        }
        if members.len() > MAX_GROUP {
            bail!("a group can have at most 50 members");
        }
        let mut g = Group {
            id: 0, gid: hex::encode(crypto::random::<16>()), name, admin: members[0].fp.clone(), members, epoch: 1, left: false, pending: false,
        };
        store.group_put(&mut g)?;
        self.send_roster(&store, &sessions, &g, &[])?;
        drop(store);
        self.inner.emit(json!({"t": "contact", "id": -g.id}));
        Ok(-g.id)
    }

    pub fn group_add(&self, chat: i64, contact: i64) -> Result<()> {
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        let mut g = self.admin_group(&store, chat)?;
        let c = store.contact(contact)?.context("no such contact")?;
        if g.members.iter().any(|m| m.fp == c.fp) {
            bail!("{} is already in the group", c.name);
        }
        if g.members.len() >= MAX_GROUP {
            bail!("a group can have at most 50 members");
        }
        g.members.push(Self::member_from(&c));
        g.epoch += 1;
        store.group_put(&mut g)?;
        self.send_roster(&store, &sessions, &g, &[])?;
        drop(store);
        self.inner.emit(json!({"t": "contact", "id": chat}));
        Ok(())
    }

    /// Removes a member. They are told, and get nothing sent after this.
    pub fn group_remove(&self, chat: i64, member_fp: &str) -> Result<()> {
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        let mut g = self.admin_group(&store, chat)?;
        if member_fp == g.admin {
            bail!("you manage this group; delete it instead");
        }
        let before = g.members.len();
        g.members.retain(|m| m.fp != member_fp);
        if g.members.len() == before {
            bail!("not a member");
        }
        g.epoch += 1;
        store.group_put(&mut g)?;
        if let Some(c) = store.contact_by_fp(member_fp)? {
            store.owed_drop(c.id, chat)?; // unsent group messages stay unsent
        }
        self.send_roster(&store, &sessions, &g, &[member_fp.to_string()])?;
        drop(store);
        self.inner.emit(json!({"t": "contact", "id": chat}));
        Ok(())
    }

    pub fn group_rename(&self, chat: i64, name: &str) -> Result<()> {
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        let mut g = self.admin_group(&store, chat)?;
        g.name = pack_name(name).map_err(|_| anyhow!("choose a group name of 1 to 40 characters"))?;
        g.epoch += 1;
        store.group_put(&mut g)?;
        self.send_roster(&store, &sessions, &g, &[])?;
        drop(store);
        self.inner.emit(json!({"t": "contact", "id": chat}));
        Ok(())
    }

    /// Leaves the group (or, for its admin, ends it for everyone) and removes
    /// it and its messages from this device.
    pub fn group_delete(&self, chat: i64) -> Result<()> {
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        let mut g = Self::group_of(&store, chat)?;
        let me = hex::encode(self.inner.fp);
        if !g.left {
            if g.admin == me {
                let gone: Vec<String> = g.members.iter().map(|m| m.fp.clone()).filter(|f| *f != me).collect();
                g.members.retain(|m| m.fp == me);
                g.epoch += 1;
                self.send_roster(&store, &sessions, &g, &gone)?;
            } else {
                let mid = hex::encode(crypto::random::<16>());
                let frame = Frame::Group { gid: g.gid.clone(), mid: mid.clone(), ts: now_ms(), kind: "leave".into(), text: String::new(), roster: None };
                self.owe(&store, &sessions, &g.admin, 0, &mid, &frame)?;
            }
        }
        for c in store.contacts()? {
            store.owed_drop(c.id, chat)?;
        }
        store.group_delete(g.id)?;
        for id in forget_strangers(&store)? {
            if let Some(s) = sessions.get(&id) {
                s.conn.close(0u32.into(), b"");
            }
        }
        drop(store);
        self.inner.emit(json!({"t": "contact", "id": chat}));
        Ok(())
    }

    pub fn group(&self, chat: i64) -> Result<Value> {
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        let g = Self::group_of(&store, chat)?;
        let me = hex::encode(self.inner.fp);
        let mut members = vec![];
        for m in &g.members {
            let c = store.contact_by_fp(&m.fp)?;
            members.push(json!({
                "fp": m.fp,
                "name": if m.fp == me { "You".to_string() } else { c.as_ref().filter(|c| !c.hidden).map_or(m.name.clone(), |c| c.name.clone()) },
                "me": m.fp == me,
                "admin": m.fp == g.admin,
                "online": c.as_ref().is_some_and(|c| sessions.contains_key(&c.id)),
                "verified": c.as_ref().is_some_and(|c| c.verified),
            }));
        }
        let invited_by = store.contact_by_fp(&g.admin)?.map(|c| c.name).unwrap_or_default();
        Ok(json!({"id": chat, "name": g.name, "admin": g.admin == me, "left": g.left, "pending": g.pending,
            "invited_by": invited_by, "members": members}))
    }

    /// Accepts a group invitation. Only now do the other members become
    /// reachable, and only now can they reach this device.
    pub fn group_accept(&self, chat: i64) -> Result<()> {
        let store = self.store();
        let mut g = Self::group_of(&store, chat)?;
        let mut reconnect = vec![];
        if g.left {
            bail!("this invitation was withdrawn");
        }
        if g.pending {
            g.pending = false;
            store.group_put(&mut g)?;
            join_members(&self.inner, &store, &g)?;
            // Members resend what they held back when the connection restarts.
            for m in &g.members {
                reconnect.extend(store.contact_by_fp(&m.fp)?.map(|c| c.id));
            }
        }
        drop(store);
        for s in reconnect.iter().filter_map(|id| self.inner.sessions.lock().unwrap().get(id).map(|s| s.conn.clone())) {
            s.close(0u32.into(), b"");
        }
        self.inner.emit(json!({"t": "contact", "id": chat}));
        self.inner.kick.notify_waiters();
        Ok(())
    }

    /// Starts downloading a large file the person asked for.
    pub fn download(&self, att: i64) -> Result<()> {
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        let mut a = store.att(att)?.context("no such file")?;
        if a.out || a.done || a.failed {
            return Ok(());
        }
        a.wanted = true;
        store.att_put(&mut a)?;
        match sessions.get(&a.contact) {
            Some(s) => s.wake.notify_one(),
            None => bail!("it will download when this contact is online"),
        }
        Ok(())
    }

    /// Sends a text to every member, each over its own encrypted session.
    pub fn group_send(&self, chat: i64, text: &str) -> Result<Message> {
        if text.trim().is_empty() {
            bail!("the message is empty");
        }
        if text.len() > MAX_TEXT_BYTES {
            bail!("the message is too long");
        }
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        let g = Self::group_of(&store, chat)?;
        if g.left {
            bail!("you are no longer in this group");
        }
        if g.pending {
            bail!("join the group first");
        }
        let me = hex::encode(self.inner.fp);
        let mid = hex::encode(crypto::random::<16>());
        let msg = store.message_add(chat, &mid, true, status::WAITING, now_ms(), text)?.context("could not save the message")?;
        let frame = Frame::Group { gid: g.gid.clone(), mid: mid.clone(), ts: msg.ts, kind: "text".into(), text: text.into(), roster: None };
        for m in g.members.iter().filter(|m| m.fp != me) {
            self.owe(&store, &sessions, &m.fp, chat, &mid, &frame)?;
        }
        Ok(msg)
    }

    /// Sends one call set-up message. For an offer or answer, the media
    /// encryption fingerprints inside it are signed with this device's
    /// identity keys, so the call is tied to the verified contact.
    pub fn call_send(&self, contact: i64, id: &str, kind: &str, data: &str) -> Result<()> {
        if !CALL_KINDS.contains(&kind) || id.is_empty() || id.len() > 64 || data.len() > 64 * 1024 {
            bail!("bad call message");
        }
        let sig = match call_signed_bytes(id, kind, data)? {
            Some(bytes) => hex::encode(self.inner.id.sign(&bytes)),
            None => String::new(),
        };
        let sessions = self.inner.sessions.lock().unwrap();
        let s = sessions.get(&contact).context("this contact is not connected right now")?;
        s.tx.send(Frame::Call { id: id.into(), kind: kind.into(), data: data.into(), sig })
            .map_err(|_| anyhow!("this contact is not connected right now"))
    }

    /// Adds a line to the call history shown on the Calls tab.
    pub fn call_log(&self, contact: i64, out: bool, video: bool, answered: bool, dur_ms: u64) -> Result<()> {
        let store = self.store();
        let mut log: Vec<Value> = store.kv_get("calls")?.unwrap_or_default();
        log.insert(0, json!({"contact": contact, "out": out, "video": video, "answered": answered,
            "dur": dur_ms, "ts": now_ms()}));
        log.truncate(MAX_CALL_LOG);
        store.kv_set("calls", &log)?;
        drop(store);
        self.inner.emit(json!({"t": "calls"}));
        Ok(())
    }

    pub fn calls(&self) -> Result<Value> {
        let store = self.store();
        let log: Vec<Value> = store.kv_get("calls")?.unwrap_or_default();
        let names: HashMap<i64, String> = store.contacts()?.into_iter().map(|c| (c.id, c.name)).collect();
        Ok(Value::Array(
            log.into_iter()
                .filter_map(|mut e| {
                    let name = names.get(&e["contact"].as_i64()?)?.clone(); // deleted contacts drop out
                    e["name"] = Value::String(name);
                    Some(e)
                })
                .collect(),
        ))
    }

    /// Closes every connection; they are made again straight away.
    pub fn drop_connections(&self) {
        for s in self.inner.sessions.lock().unwrap().values() {
            s.conn.close(0u32.into(), b"");
        }
    }

    // ------------------------------------------------------------- stickers

    fn my_name(&self) -> String {
        self.store().kv_get("name").ok().flatten().unwrap_or_default()
    }

    pub fn packs(&self) -> Result<Value> {
        let store = self.store();
        let mut out = vec![];
        for p in store.packs()? {
            out.push(json!({
                "id": p.id, "name": p.name, "own": p.own, "author_name": p.author_name,
                "stickers": store.sticker_ids(p.id)?,
            }));
        }
        Ok(Value::Array(out))
    }

    pub fn pack_create(&self, name: &str) -> Result<i64> {
        let mut p = Pack {
            id: 0,
            pid: hex::encode(crypto::random::<16>()),
            name: pack_name(name)?,
            own: true,
            author: hex::encode(self.inner.id.public().to_bytes()),
            author_name: self.my_name(),
            sig: String::new(),
        };
        self.store().pack_put(&mut p)?;
        Ok(p.id)
    }

    fn own_pack(store: &Store, id: i64) -> Result<Pack> {
        let p = store.pack(id)?.context("no such pack")?;
        if !p.own {
            bail!("a pack made by someone else cannot be changed");
        }
        Ok(p)
    }

    pub fn pack_rename(&self, id: i64, name: &str) -> Result<()> {
        let store = self.store();
        let mut p = Self::own_pack(&store, id)?;
        p.name = pack_name(name)?;
        store.pack_put(&mut p)
    }

    pub fn pack_move(&self, id: i64, up: bool) -> Result<()> {
        self.store().pack_move(id, up)
    }

    pub fn pack_delete(&self, id: i64) -> Result<()> {
        self.store().pack_delete(id)
    }

    pub fn sticker_add(&self, pack: i64, image: &[u8]) -> Result<i64> {
        blob::check_sticker(image)?;
        let store = self.store();
        Self::own_pack(&store, pack)?;
        if store.sticker_ids(pack)?.len() >= MAX_PACK_STICKERS {
            bail!("this pack is full");
        }
        store.sticker_add(pack, image)
    }

    pub fn sticker_delete(&self, pack: i64, sticker: i64) -> Result<()> {
        let store = self.store();
        Self::own_pack(&store, pack)?;
        if !store.sticker_ids(pack)?.contains(&sticker) {
            bail!("no such sticker");
        }
        store.sticker_delete(sticker)?;
        Ok(())
    }

    pub fn sticker_read(&self, id: i64) -> Result<Vec<u8>> {
        self.store().sticker(id)
    }

    pub fn send_sticker(&self, contact: i64, sticker: i64) -> Result<Message> {
        let image = self.store().sticker(sticker)?;
        self.send_file(contact, "sticker", Source::Bytes(&image), "sticker", "", "", 0)
    }

    /// Shares a whole pack in a chat, with its maker's signature.
    pub fn send_pack(&self, contact: i64, pack: i64) -> Result<Message> {
        let (name, bundle) = {
            let store = self.store();
            let p = store.pack(pack)?.context("no such pack")?;
            let images = store.sticker_ids(pack)?.into_iter().map(|i| store.sticker(i)).collect::<Result<Vec<_>>>()?;
            if images.is_empty() {
                bail!("add a sticker to the pack first");
            }
            let sig = if p.own {
                hex::encode(self.inner.id.sign(&pack_digest(&p.pid, &p.name, &p.author_name, &images)))
            } else {
                p.sig.clone()
            };
            let b64 = base64::engine::general_purpose::STANDARD;
            (p.name.clone(), serde_json::to_vec(&Bundle {
                v: 1, pid: p.pid, name: p.name, author: p.author, author_name: p.author_name, sig,
                stickers: images.iter().map(|i| b64.encode(i)).collect(),
            })?)
        };
        self.send_file(contact, "pack", Source::Bytes(&bundle), &format!("{name}.dcpack"), PACK_MIME, &name, 0)
    }

    fn open_bundle(&self, att: i64) -> Result<(Pack, Vec<Vec<u8>>)> {
        parse_bundle(&self.attachment_read(att)?).map_err(|_| anyhow!("this sticker pack is damaged or was changed"))
    }

    /// What is inside a pack someone sent, checked before anything is saved.
    pub fn pack_preview(&self, att: i64) -> Result<Value> {
        let (p, images) = self.open_bundle(att)?;
        let store = self.store();
        let saved = store.packs()?.iter().any(|x| x.pid == p.pid);
        // The maker's name inside a pack is just text. It counts only when
        // the signing key is this account's or belongs to a contact.
        let maker = PublicIdentity::from_bytes(&hex::decode(&p.author)?)?.fingerprint();
        let author_known = maker == self.inner.fp
            || store.contact_by_fp(&hex::encode(maker))?.is_some_and(|c| !c.hidden);
        drop(store);
        let b64 = base64::engine::general_purpose::STANDARD;
        Ok(json!({
            "name": p.name, "author_name": p.author_name, "author_known": author_known, "saved": saved,
            "stickers": images.iter().map(|i| b64.encode(i)).collect::<Vec<_>>(),
        }))
    }

    pub fn pack_save(&self, att: i64) -> Result<i64> {
        let (mut p, images) = self.open_bundle(att)?;
        let store = self.store();
        if store.packs()?.iter().any(|x| x.pid == p.pid) {
            bail!("you already have this pack");
        }
        p.own = p.author == hex::encode(self.inner.id.public().to_bytes());
        store.pack_put(&mut p)?;
        for i in &images {
            store.sticker_add(p.id, i)?;
        }
        Ok(p.id)
    }

    /// Marks everything from this contact as read and tells them when possible.
    pub fn mark_read(&self, contact: i64) -> Result<()> {
        let sessions = self.inner.sessions.lock().unwrap();
        let store = self.store();
        let unread = store.messages_in(contact, false, &[status::IN_UNREAD])?;
        for m in &unread {
            store.message_status(contact, &m.mid, false, status::IN_READ_PENDING)?;
        }
        drop(store);
        if let Some(s) = sessions.get(&contact) {
            self.inner.send_read_receipts(contact, s);
        }
        if !unread.is_empty() {
            self.inner.emit(json!({"t": "contact", "id": contact}));
        }
        Ok(())
    }

    pub fn set_passcode(&self, current: Option<&str>, new: Option<&str>) -> Result<()> {
        let cfg = &self.inner.cfg;
        if !Store::check(&cfg.dir, &cfg.device_secret, current) {
            bail!("wrong passcode");
        }
        if let Some(p) = new {
            if p.chars().count() < 4 {
                bail!("use at least 4 characters");
            }
        }
        self.store().set_passcode(&cfg.device_secret, new)
    }

    pub fn check_passcode(&self, passcode: &str) -> bool {
        Store::check(&self.inner.cfg.dir, &self.inner.cfg.device_secret, Some(passcode))
    }

    /// Small interface preferences (theme, auto-lock timer), stored encrypted.
    pub fn setting(&self, key: &str) -> Result<Value> {
        Ok(self.store().kv_get::<Value>(&format!("ui:{key}"))?.unwrap_or(Value::Null))
    }

    pub fn set_setting(&self, key: &str, value: &Value) -> Result<()> {
        self.store().kv_set(&format!("ui:{key}"), value)
    }

    pub fn set_name(&self, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name.len() > 64 {
            bail!("choose a name of 1 to 64 characters");
        }
        self.store().kv_set("name", &name)
    }

    /// Forces a connection attempt now instead of at the next timer tick.
    pub fn retry_now(&self) {
        self.inner.kick.notify_waiters();
    }
}

/// What gets signed for an offer or answer: the call id and every DTLS
/// certificate fingerprint in the session description. Other call messages
/// are covered by the session's own encryption and are not signed again.
fn call_signed_bytes(id: &str, kind: &str, sdp: &str) -> Result<Option<Vec<u8>>> {
    if kind != "offer" && kind != "answer" {
        return Ok(None);
    }
    let mut prints: Vec<String> = sdp
        .lines()
        .filter_map(|l| l.trim().strip_prefix("a=fingerprint:"))
        .map(|f| f.trim().to_ascii_lowercase())
        .collect();
    prints.sort();
    prints.dedup();
    if prints.is_empty() {
        bail!("the call description has no encryption fingerprint");
    }
    Ok(Some(format!("dchat-call-v1|{id}|{kind}|{}", prints.join("|")).into_bytes()))
}

fn max_bytes(kind: &str) -> u64 {
    match kind {
        "file" => MAX_FILE_BYTES,
        "pack" => MAX_PACK_BYTES,
        _ => MAX_INLINE_BYTES,
    }
}

fn clean_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    // Also dropped: invisible direction marks, which can make "gnp.exe" read
    // as "exe.png" on screen.
    let hidden_mark = |c: char| matches!(c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2069 | 0xFEFF | 0x061C);
    let s: String = base.chars().filter(|c| !c.is_control() && !hidden_mark(*c) && !"<>:\"|?*".contains(*c)).take(120).collect();
    let s = s.trim().trim_matches('.').to_string();
    // Names Windows treats as devices.
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    match (s.is_empty(), device) {
        (true, _) => "file".into(),
        (_, true) => format!("_{s}"),
        _ => s,
    }
}

fn clean_mime(mime: &str) -> String {
    let ok = mime.len() <= 100 && mime.chars().all(|c| c.is_ascii_alphanumeric() || "/.+-".contains(c));
    if ok && mime.contains('/') { mime.to_ascii_lowercase() } else { "application/octet-stream".into() }
}

fn pack_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 40 {
        bail!("choose a pack name of 1 to 40 characters");
    }
    Ok(name.into())
}

/// What the pack's maker signs: its id, names and every image, in order.
fn pack_digest(pid: &str, name: &str, author_name: &str, images: &[Vec<u8>]) -> Vec<u8> {
    let hashes: Vec<u8> = images.iter().flat_map(|i| crypto::sha256(&[i])).collect();
    crypto::sha256(&[b"dchat-pack-v1", pid.as_bytes(), name.as_bytes(), author_name.as_bytes(), &hashes]).to_vec()
}

/// Checks size, format, every image and the maker's signature.
fn parse_bundle(bytes: &[u8]) -> Result<(Pack, Vec<Vec<u8>>)> {
    let b: Bundle = serde_json::from_slice(bytes)?;
    if b.v != 1 || b.stickers.is_empty() || b.stickers.len() > MAX_PACK_STICKERS || b.pid.len() > 64 {
        bail!("bad pack");
    }
    let name = pack_name(&b.name)?;
    let author_name: String = b.author_name.chars().take(64).collect();
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut images = vec![];
    for s in &b.stickers {
        let image = b64.decode(s)?;
        blob::check_sticker(&image)?;
        images.push(image);
    }
    let author = PublicIdentity::from_bytes(&hex::decode(&b.author)?)?;
    if !author.verify(&pack_digest(&b.pid, &b.name, &b.author_name, &images), &hex::decode(&b.sig)?) {
        bail!("bad signature");
    }
    Ok((Pack { id: 0, pid: b.pid, name, own: false, author: b.author, author_name, sig: b.sig }, images))
}

/// The wire form of a stored outgoing message.
fn frame_of(store: &Store, m: &Message) -> Result<Frame> {
    let file = match &m.file {
        Some(f) => {
            let a = store.att(f.id)?.context("attachment is missing")?;
            Some(FileMeta { name: a.name, mime: a.mime, size: a.size, hash: a.hash })
        }
        None => None,
    };
    Ok(Frame::Msg { mid: m.mid.clone(), ts: m.ts, text: m.text.clone(), kind: m.kind.clone(), file, dur: m.dur })
}

impl Inner {
    fn emit(&self, v: Value) {
        let _ = self.events.lock().unwrap().send(v.to_string());
    }

    /// Unknown callers are limited per /64 network; contacts are not slowed
    /// because the limit only counts handshakes that did not authenticate.
    fn allow_call(&self, from: &SocketAddr) -> bool {
        let IpAddr::V6(ip) = from.ip() else { return false };
        let net: [u8; 8] = ip.octets()[..8].try_into().unwrap();
        // Strangers cannot use up every waiting slot: some are kept for the
        // networks contacts were last seen in, and one network gets only a few.
        let known = self.known_nets.lock().unwrap().contains(&net);
        let limit = MAX_PENDING_HANDSHAKES + if known { RESERVED_FOR_CONTACTS } else { 0 };
        if self.pending.load(Ordering::Relaxed) as usize >= limit {
            return false;
        }
        if self.pending_nets.lock().unwrap().get(&net).copied().unwrap_or(0) >= MAX_PENDING_PER_NET {
            return false;
        }
        let mut l = self.limiter.lock().unwrap();
        let now = Instant::now();
        if l.len() > 10_000 {
            l.retain(|_, (t, _)| now.duration_since(*t) < Duration::from_secs(60));
            if l.len() > 10_000 {
                l.clear(); // under a flood, forgetting is better than growing
            }
        }
        let e = l.entry(net).or_insert((now, 0));
        if now.duration_since(e.0) >= Duration::from_secs(60) {
            *e = (now, 0);
        }
        e.1 += 1;
        e.1 <= UNKNOWN_CALLS_PER_MINUTE
    }

    fn forgive(&self, from: &SocketAddr) {
        if let IpAddr::V6(ip) = from.ip() {
            let net: [u8; 8] = ip.octets()[..8].try_into().unwrap();
            self.limiter.lock().unwrap().remove(&net);
        }
    }

    fn my_addr_frame(&self) -> Frame {
        Frame::Addrs {
            addrs: local_addrs(self.cfg.loopback)
                .into_iter()
                .map(|a| SocketAddrV6::new(a, self.port, 0, 0).to_string())
                .collect(),
        }
    }

    fn send_read_receipts(&self, contact: i64, s: &Sess) {
        let store = self.store.lock().unwrap();
        for m in store.messages_in(contact, false, &[status::IN_READ_PENDING]).unwrap_or_default() {
            let sig = hex::encode(self.id.sign(&receipt_bytes(&m.mid, status::READ)));
            if s.tx.send(Frame::Ack { mid: m.mid.clone(), kind: status::READ, sig }).is_ok() {
                let _ = store.message_status(contact, &m.mid, false, status::IN_READ);
            }
        }
    }

    /// Records a fresh session and queues everything owed to this contact.
    /// Returns false if an equally good session already exists.
    fn register(&self, contact: i64, s: Sess) -> bool {
        let mut sessions = self.sessions.lock().unwrap();
        if let Some(old) = sessions.get(&contact) {
            // Both sides may dial at once. Both keep the same one of the two.
            if old.preferred && !s.preferred {
                return false;
            }
            old.conn.close(0u32.into(), b"replaced");
        }
        if !matches!(self.store.lock().unwrap().contact(contact), Ok(Some(_))) {
            return false; // deleted while this connection was being set up
        }
        let _ = s.tx.send(self.my_addr_frame());
        {
            let store = self.store.lock().unwrap();
            let owed = store.messages_in(contact, true, &[status::WAITING, status::SENT]).unwrap_or_default();
            for m in owed {
                if let Ok(f) = frame_of(&store, &m) {
                    let _ = s.tx.send(f);
                }
            }
        }
        {
            let store = self.store.lock().unwrap();
            for o in store.owed(contact).unwrap_or_default() {
                if let Ok(f) = serde_json::from_str::<Frame>(&o.frame) {
                    let _ = s.tx.send(f);
                }
            }
        }
        self.send_read_receipts(contact, &s);
        sessions.insert(contact, s);
        true
    }
}

async fn accept_loop(inner: Arc<Inner>) {
    while let Some(incoming) = inner.endpoint.accept().await {
        let from = incoming.remote_address();
        // A caller must first show it really is at the address it claims,
        // so made-up source addresses cannot use up the limits below.
        if !incoming.remote_address_validated() {
            let _ = incoming.retry();
            continue;
        }
        if !inner.allow_call(&from) {
            incoming.ignore(); // no reply at all
            continue;
        }
        let inner = inner.clone();
        let net: Option<[u8; 8]> = match from.ip() {
            IpAddr::V6(ip) => ip.octets()[..8].try_into().ok(),
            _ => None,
        };
        // Counted here, before the task starts, so a burst cannot slip past.
        inner.pending.fetch_add(1, Ordering::Relaxed);
        if let Some(n) = net {
            *inner.pending_nets.lock().unwrap().entry(n).or_insert(0) += 1;
        }
        tokio::spawn(async move {
            let r = tokio::time::timeout(HANDSHAKE_TIMEOUT, answer(&inner, incoming)).await;
            inner.pending.fetch_sub(1, Ordering::Relaxed);
            if let Some(n) = net {
                let mut nets = inner.pending_nets.lock().unwrap();
                if let Some(c) = nets.get_mut(&n) {
                    *c = c.saturating_sub(1);
                    if *c == 0 {
                        nets.remove(&n);
                    }
                }
            }
            if let Ok(Ok(run)) = r {
                inner.forgive(&from);
                inner.incoming_seen.store(true, Ordering::Relaxed);
                run.run(inner).await;
            }
        });
    }
}

struct Ready {
    contact: i64,
    peer: PublicIdentity,
    tx: session::Sender<quinn::SendStream>,
    rx: session::Receiver<quinn::RecvStream>,
    conn: quinn::Connection,
    preferred: bool,
    xfer: [u8; 32],
}

pub(crate) fn binding(conn: &quinn::Connection) -> Result<[u8; 32]> {
    let mut b = [0u8; 32];
    conn.export_keying_material(&mut b, b"dchat channel binding", b"")
        .map_err(|_| anyhow!("could not bind to the TLS session"))?;
    Ok(b)
}

async fn answer(inner: &Arc<Inner>, incoming: quinn::Incoming) -> Result<Ready> {
    let conn = incoming.await?;
    let (send, recv) = conn.accept_bi().await?;
    let bind = binding(&conn)?;
    let name: String = inner.store.lock().unwrap().kv_get("name")?.unwrap_or_default();
    let now = now_ms() / 1000;
    let authorize = |p: &Peer| {
        let store = inner.store.lock().unwrap();
        let fp = p.identity.fingerprint();
        matches!(store.contact_by_fp(&hex::encode(fp)), Ok(Some(_)))
            || p.token.as_deref().is_some_and(|t| store.invite_valid(t, now))
            || moved_contact(&store, p).is_some()
    };
    let invite = |id: &[u8; 16]| inner.store.lock().unwrap().invite_token(id, now);
    let result = session::respond(recv, send, &inner.id, &name, &bind, &inner.chain, invite, authorize).await;
    let (peer, tx, rx, xfer) = match result {
        Ok(x) => x,
        Err(e) => {
            conn.close(0u32.into(), b""); // same close for every failure
            return Err(e);
        }
    };
    let contact = admit(inner, &peer, conn.remote_address(), false)?;
    let preferred = peer.identity.fingerprint() < inner.fp; // the caller has the lower fingerprint
    Ok(Ready { contact, peer: peer.identity, tx, rx, conn, preferred, xfer })
}

/// A contact we know under an older key, if the caller proves with a valid
/// succession chain that it is that account on a new device.
fn moved_contact(store: &Store, peer: &Peer) -> Option<Contact> {
    let new_fp = peer.identity.fingerprint();
    // The signatures are checked before the contact list is consulted, so
    // the time this takes says nothing about who is in the list.
    succession::old_keys(&peer.chain)
        .into_iter()
        .filter(|old| succession::links(old, &peer.chain, &new_fp))
        .find_map(|old| store.contact_by_fp(&hex::encode(old)).ok()?)
}

fn load_chain(store: &Store) -> Result<Vec<Vec<u8>>> {
    let saved: Vec<String> = store.kv_get("chain")?.unwrap_or_default();
    Ok(saved.iter().filter_map(|c| hex::decode(c).ok()).collect())
}

/// Gives an unpacked account (from a backup or a transfer) a fresh identity
/// and records the old key's signature handing the account over to it.
pub(crate) fn rotate_identity(cfg: &Config) -> Result<()> {
    let store = Store::open(&cfg.dir, &cfg.device_secret, None)?;
    let seed: String = store.kv_get("seed")?.context("account data is incomplete")?;
    let old = Identity::from_seed(hex::decode(seed)?.try_into().map_err(|_| anyhow!("damaged identity"))?);
    let new = Identity::generate();
    let mut chain = load_chain(&store)?;
    chain.push(succession::make(&old, &new.public().fingerprint(), now_ms()));
    let keep = chain.len().saturating_sub(succession::MAX_CHAIN);
    let chain: Vec<String> = chain[keep..].iter().map(hex::encode).collect();
    store.kv_set("chain", &chain)?;
    regroup(&store, &hex::encode(old.public().fingerprint()), &hex::encode(new.public().fingerprint()))?;
    store.kv_set("seed", &hex::encode(new.seed()))?;
    Ok(())
}

/// Updates (or, for a valid invite, creates) the contact after a handshake.
fn admit(inner: &Arc<Inner>, peer: &Peer, from: SocketAddr, we_dialed: bool) -> Result<i64> {
    let fp = hex::encode(peer.identity.fingerprint());
    // They moved to a new device: switch to the new key, stop trusting the
    // old one, and ask the person to compare safety numbers again.
    let moved = {
        let store = inner.store.lock().unwrap();
        if store.contact_by_fp(&fp)?.is_none() { moved_contact(&store, peer) } else { None }
    };
    if let Some(mut c) = moved {
        // Limits first, before anything changes: one contact cannot move
        // again and again, and a replaced key is never forgotten.
        let day_ago = now_ms().saturating_sub(24 * 3600 * 1000);
        c.moved.retain(|t| *t > day_ago);
        let known: Vec<String> = inner.store.lock().unwrap().kv_get("revoked")?.unwrap_or_default();
        if c.moved.len() >= MOVES_PER_DAY || known.len() >= MAX_REVOKED {
            bail!("too many device changes");
        }
        c.moved.push(now_ms());
        if let Some(old) = inner.sessions.lock().unwrap().remove(&c.id) {
            old.conn.close(0u32.into(), b"replaced"); // the old device's connection
        }
        let store = inner.store.lock().unwrap();
        let mut revoked: Vec<String> = store.kv_get("revoked")?.unwrap_or_default();
        revoked.push(std::mem::replace(&mut c.fp, fp.clone()));
        regroup(&store, revoked.last().unwrap(), &fp)?;
        store.kv_set("revoked", &revoked)?;
        c.verified = false;
        c.pubkey = None;
        store.contact_rekey(&c)?;
        let note = format!("{} moved to a new device. Compare safety numbers again to be sure it is really them.", c.name);
        let mid = hex::encode(crypto::random::<16>());
        if let Some(m) = store.message_add_full(c.id, &mid, false, status::IN_UNREAD, now_ms(), &note, "system", None, 0)? {
            inner.emit(json!({"t": "message", "contact": c.id, "msg": m}));
        }
    }
    let store = inner.store.lock().unwrap();
    let mut c = match store.contact_by_fp(&fp)? {
        Some(mut c) => {
            // Known only through a group, and now holding a real invite:
            // they become an ordinary contact.
            if c.hidden && peer.token.as_deref().is_some_and(|t| store.invite_use(t, now_ms() / 1000).unwrap_or(false)) {
                c.hidden = false;
            }
            c
        }
        None => {
            let token = peer.token.as_deref().context("not a contact")?;
            if !store.invite_use(token, now_ms() / 1000)? {
                bail!("invite no longer valid");
            }
            Contact {
                id: 0,
                fp,
                name: if peer.name.trim().is_empty() { "New contact".into() } else { peer.name.trim().into() },
                pubkey: None,
                addrs: vec![],
                verified: false,
                token: None,
                created: now_ms(),
                hidden: false,
                moved: vec![],
            }
        }
    };
    c.pubkey = Some(hex::encode(peer.identity.to_bytes()));
    if we_dialed {
        c.token = None; // presented and accepted: no longer needed
    }
    // The address the packets really came from is the best one to remember.
    if let Some(a) = parse_addr(&from.to_string(), inner.cfg.loopback) {
        let a = a.to_string();
        c.addrs.retain(|x| x != &a);
        c.addrs.insert(0, a);
        c.addrs.truncate(if c.hidden { 2 } else { MAX_ADDRS });
    }
    store.contact_put(&mut c)?;
    Ok(c.id)
}

impl Ready {
    async fn run(self, inner: Arc<Inner>) {
        let Ready { contact, peer, mut tx, mut rx, conn, preferred, xfer } = self;
        let sid = inner.next_sid.fetch_add(1, Ordering::Relaxed);
        let (ftx, mut frx) = unbounded_channel::<Frame>();
        let wake = Arc::new(Notify::new());
        wake.notify_one(); // look for unfinished downloads straight away
        if !inner.register(contact, Sess { sid, wake: wake.clone(), tx: ftx.clone(), preferred, conn: conn.clone() }) {
            conn.close(0u32.into(), b"duplicate");
            return;
        }
        inner.emit(json!({"t": "contact", "id": contact}));

        // When the writer began the send it is on now (0 = idle). A peer that
        // stops reading while it keeps sending is cut off by the reader.
        let writing_since = Arc::new(AtomicU64::new(0));
        let written = Arc::new(AtomicU64::new(0));
        let writer = {
            let inner = inner.clone();
            let conn = conn.clone();
            let writing_since = writing_since.clone();
            let written = written.clone();
            tokio::spawn(async move {
                while let Some(f) = frx.recv().await {
                    let bytes = serde_json::to_vec(&f).expect("serialisable");
                    writing_since.store(now_ms(), Ordering::Relaxed);
                    let sent = tx.send(&bytes).await;
                    writing_since.store(0, Ordering::Relaxed);
                    written.fetch_add(1, Ordering::Relaxed);
                    if sent.is_err() {
                        break;
                    }
                    if let Frame::Msg { mid, .. } = f {
                        let changed = inner.store.lock().unwrap().message_status(contact, &mid, true, status::SENT);
                        if matches!(changed, Ok(true)) {
                            inner.emit(json!({"t": "status", "contact": contact, "mid": mid, "status": status::SENT}));
                        }
                    }
                }
                conn.close(0u32.into(), b"");
            })
        };

        let reader = async {
            let (mut window, mut count) = (Instant::now(), 0u32);
            let mut answered = 0u64;
            loop {
                let Ok(bytes) = rx.recv().await else { break };
                let Ok(frame) = serde_json::from_slice::<Frame>(&bytes) else { break };
                // Each frame can cause at most one reply. If far more have
                // been asked for than this peer has taken, it is not reading:
                // stop, instead of holding its replies in memory.
                if matches!(frame, Frame::Msg { .. } | Frame::Group { .. }) {
                    answered += 1;
                }
                if answered.saturating_sub(written.load(Ordering::Relaxed)) > MAX_REPLY_BACKLOG {
                    break;
                }
                // Pace a flood instead of letting replies pile up in memory.
                count += 1;
                if window.elapsed() >= Duration::from_secs(1) {
                    (window, count) = (Instant::now(), 1);
                } else if count > FRAMES_PER_SECOND {
                    tokio::time::sleep(Duration::from_secs(1).saturating_sub(window.elapsed())).await;
                    (window, count) = (Instant::now(), 1);
                }
                let since = writing_since.load(Ordering::Relaxed);
                if since != 0 && now_ms().saturating_sub(since) > WRITER_STUCK_MS {
                    break;
                }
                if handle(&inner, contact, &peer, frame, &ftx, &wake).is_err() {
                    break;
                }
            }
        };
        // Extra streams opened by the other side are requests for file data.
        let serves = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let serving = async {
            while let Ok((send, recv)) = conn.accept_bi().await {
                if serves.fetch_add(1, Ordering::Relaxed) >= MAX_SERVES {
                    serves.fetch_sub(1, Ordering::Relaxed);
                    continue; // dropping the streams refuses the request
                }
                let (inner, serves) = (inner.clone(), serves.clone());
                tokio::spawn(async move {
                    let _ = serve(&inner, contact, xfer, send, recv).await;
                    serves.fetch_sub(1, Ordering::Relaxed);
                });
            }
        };
        let fetching = async {
            loop {
                wake.notified().await;
                let pending = inner.store.lock().unwrap().atts_wanted(contact).unwrap_or_default();
                for att in pending {
                    if fetch(&inner, contact, &xfer, &conn, &ftx, att).await.is_err() {
                        return; // connection trouble: continue in the next session
                    }
                }
            }
        };
        tokio::select! {
            _ = reader => {}
            _ = serving => {}
            _ = fetching => {}
            _ = conn.closed() => {}
            _ = tokio::time::sleep(SESSION_LIFETIME) => {} // reconnect with new keys
        }
        conn.close(0u32.into(), b"");
        writer.abort();
        let mut sessions = inner.sessions.lock().unwrap();
        if sessions.get(&contact).is_some_and(|s| s.sid == sid) {
            sessions.remove(&contact);
        }
        drop(sessions);
        inner.emit(json!({"t": "contact", "id": contact}));
        inner.kick.notify_waiters();
    }
}

fn note(inner: &Inner, store: &Store, chat: i64, text: &str) -> Result<()> {
    let mid = hex::encode(crypto::random::<16>());
    if let Some(m) = store.message_add_full(chat, &mid, false, status::IN_UNREAD, now_ms(), text, "system", None, 0)? {
        inner.emit(json!({"t": "message", "contact": chat, "msg": m}));
    }
    Ok(())
}

/// A group message or change arriving from the contact `from`.
#[allow(clippy::too_many_arguments)]
fn on_group(inner: &Arc<Inner>, from: i64, gid: &str, mid: &str, ts: u64, kind: &str, text: &str, roster: Option<Roster>) -> Result<bool> {
    let store = inner.store.lock().unwrap();
    let sender = store.contact(from)?.context("unknown sender")?;
    let me = hex::encode(inner.fp);
    let known = store.group_by_gid(gid)?;
    // Nothing is confirmed for a group the person has not joined yet, so the
    // sender keeps it and it arrives once they do.
    let roster_epoch = roster.as_ref().map(|r| r.epoch);
    let nothing_to_do = known.is_none() && roster.as_ref().is_some_and(|r| !r.members.iter().any(|m| m.fp == me));
    let is_known = known.as_ref().is_some_and(|g| !g.pending);
    on_group_inner(inner, store, sender, from, me, known, gid, mid, ts, kind, text, roster)?;
    Ok(match (kind, roster_epoch) {
        ("roster", Some(e)) => nothing_to_do || inner.store.lock().unwrap().group_by_gid(gid)?.is_some_and(|g| g.epoch >= e),
        _ => is_known,
    })
}

/// Makes the other members of a joined group into contacts without a chat,
/// so the devices can connect. Keys that were replaced are never let back in.
fn join_members(inner: &Inner, store: &Store, g: &Group) -> Result<()> {
    let me = hex::encode(inner.fp);
    let revoked: Vec<String> = store.kv_get("revoked")?.unwrap_or_default();
    let mut hidden = store.contacts()?.iter().filter(|c| c.hidden).count();
    for m in g.members.iter().filter(|m| m.fp != me && !revoked.contains(&m.fp)) {
        if store.contact_by_fp(&m.fp)?.is_none() && hidden < MAX_HIDDEN_CONTACTS {
            {
                // However many rosters arrive, only so many new members are
                // taken on (and dialled) per hour.
                let mut budget = inner.strangers.lock().unwrap();
                if budget.0.elapsed() >= Duration::from_secs(3600) {
                    *budget = (Instant::now(), 0);
                }
                if budget.1 >= STRANGERS_PER_HOUR {
                    break;
                }
                budget.1 += 1;
            }
            // At most two addresses each, so a roster cannot turn this
            // device into something that knocks on many doors.
            let addrs = m.addrs.iter().filter_map(|a| parse_addr(a, inner.cfg.loopback)).map(|a| a.to_string()).take(2).collect();
            let name = clean_name(&m.name);
            let mut c = Contact {
                id: 0, fp: m.fp.clone(), name: if name == "file" { "Group member".into() } else { name },
                pubkey: None, addrs, verified: false, token: None, created: now_ms(), hidden: true, moved: vec![],
            };
            store.contact_put(&mut c)?;
            inner.fresh.lock().unwrap().insert(c.id); // dial once now
            hidden += 1;
        }
    }
    Ok(())
}

/// Forgets group-only contacts that are no longer in any group this device
/// has joined. Returns their ids so the caller can close their connections.
fn forget_strangers(store: &Store) -> Result<Vec<i64>> {
    let groups: Vec<Group> = store.groups()?.into_iter().filter(|g| !g.left && !g.pending).collect();
    let mut gone = vec![];
    for c in store.contacts()?.into_iter().filter(|c| c.hidden) {
        if !groups.iter().any(|g| g.members.iter().any(|m| m.fp == c.fp)) {
            store.contact_delete(c.id)?;
            gone.push(c.id);
        }
    }
    Ok(gone)
}

fn close_sessions(inner: &Inner, ids: &[i64]) {
    let mut sessions = inner.sessions.lock().unwrap();
    for id in ids {
        if let Some(s) = sessions.remove(id) {
            s.conn.close(0u32.into(), b"");
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn on_group_inner(inner: &Arc<Inner>, store: std::sync::MutexGuard<'_, Store>, sender: Contact, from: i64, me: String,
    known: Option<Group>, gid: &str, mid: &str, ts: u64, kind: &str, text: &str, roster: Option<Roster>) -> Result<()> {
    match (kind, known, roster) {
        ("roster", known, Some(r)) => {
            // Only the admin may say who is in a group, and only moving forward.
            let ok = r.admin == sender.fp
                && r.members.len() <= MAX_GROUP
                && r.members.iter().any(|m| m.fp == r.admin)
                && r.members.iter().all(|m| {
                    m.fp.len() == 64
                        && m.fp.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                        && m.name.chars().count() <= 64
                        && m.addrs.len() <= MAX_ADDRS
                })
                && known.as_ref().is_none_or(|g| g.admin == sender.fp && r.epoch > g.epoch);
            let Ok(name) = pack_name(&r.name) else { return Ok(()) };
            // A group can only be started by someone the person added
            // themselves, never by a fellow member of another group.
            if !ok || sender.hidden {
                return Ok(());
            }
            let inside = r.members.iter().any(|m| m.fp == me);
            let Some(mut g) = known.or_else(|| inside.then(Group::default)) else { return Ok(()) };
            let is_new = g.id == 0;
            if is_new {
                // A new group is only an invitation until the person joins.
                let all = store.groups()?;
                let waiting = all.iter().filter(|x| x.pending && x.admin == sender.fp).count();
                if all.len() >= MAX_GROUPS || waiting >= MAX_INVITES_PER_CONTACT {
                    return Ok(());
                }
                g.pending = true;
            }
            let was_left = g.left;
            let before: HashSet<String> = g.members.iter().map(|m| m.fp.clone()).collect();
            // Put back into a group after being removed: ask again.
            if was_left && inside {
                g.pending = true;
            }
            g.gid = gid.into();
            g.name = name;
            g.admin = r.admin;
            g.epoch = r.epoch;
            g.left = !inside;
            if inside {
                g.members = r.members;
            }
            store.group_put(&mut g)?;
            if inside && !g.pending {
                join_members(inner, &store, &g)?;
            }
            let chat = -g.id;
            if is_new {
                note(inner, &store, chat, &format!("{} invited you to this group.", sender.name))?;
            } else if g.left && !was_left {
                note(inner, &store, chat, "You are no longer in this group.")?;
            } else if was_left && inside {
                note(inner, &store, chat, &format!("{} invited you to this group again.", sender.name))?;
            } else if inside && !g.pending && g.members.iter().any(|m| !before.contains(&m.fp)) {
                let n = g.members.iter().filter(|m| !before.contains(&m.fp)).count();
                note(inner, &store, chat, &format!("{} added {} {} to the group.", sender.name, n, if n == 1 { "person" } else { "people" }))?;
            }
            let gone = forget_strangers(&store)?;
            drop(store);
            close_sessions(inner, &gone);
            inner.emit(json!({"t": "contact", "id": chat}));
            inner.kick.notify_waiters(); // connect to any new members
        }
        ("text", Some(g), _) => {
            // Only from someone who is in the group as this device knows it.
            if g.left || g.pending || !g.members.iter().any(|m| m.fp == sender.fp) || text.trim().is_empty() {
                return Ok(());
            }
            // A name the person never checked is marked as such, so it cannot
            // pass for one of their own contacts.
            let who = if sender.hidden { format!("{} (not in your contacts)", sender.name) } else { sender.name.clone() };
            if let Some(m) = store.message_add_from(-g.id, mid, false, status::IN_UNREAD, ts, text, "text", None, 0, &who)? {
                inner.emit(json!({"t": "message", "contact": -g.id, "msg": m}));
            }
        }
        ("leave", Some(mut g), _) => {
            // A member tells the admin they are leaving.
            if g.admin != me || !g.members.iter().any(|m| m.fp == sender.fp) || sender.fp == me {
                return Ok(());
            }
            g.members.retain(|m| m.fp != sender.fp);
            g.epoch += 1;
            store.group_put(&mut g)?;
            store.owed_drop(from, -g.id)?;
            note(inner, &store, -g.id, &format!("{} left the group.", sender.name))?;
            let frame = Frame::Group {
                gid: g.gid.clone(), mid: format!("roster:{}:{}", g.gid, g.epoch), ts: now_ms(), kind: "roster".into(), text: String::new(),
                roster: Some(Roster { name: g.name.clone(), admin: g.admin.clone(), epoch: g.epoch, members: g.members.clone() }),
            };
            let ack = format!("roster:{}:{}", g.gid, g.epoch);
            let mut later = vec![];
            for m in g.members.iter().filter(|m| m.fp != me) {
                if let Some(c) = store.contact_by_fp(&m.fp)? {
                    store.owed_add(c.id, &Owed { chat: 0, ack: ack.clone(), frame: serde_json::to_string(&frame)? })?;
                    later.push(c.id);
                }
            }
            drop(store);
            // Sent from outside the store lock (lock order: sessions, then store).
            let sessions = inner.sessions.lock().unwrap();
            for id in later {
                if let (Some(s), Ok(f)) = (sessions.get(&id), serde_json::from_str::<Frame>(&serde_json::to_string(&frame)?)) {
                    let _ = s.tx.send(f);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// After a contact (or this account) moves to a new key, group member lists
/// follow.
fn regroup(store: &Store, old_fp: &str, new_fp: &str) -> Result<()> {
    for mut g in store.groups()? {
        let mut changed = false;
        if g.admin == old_fp {
            g.admin = new_fp.into();
            changed = true;
        }
        for m in g.members.iter_mut().filter(|m| m.fp == old_fp) {
            m.fp = new_fp.into();
            changed = true;
        }
        if changed {
            store.group_put(&mut g)?;
        }
    }
    Ok(())
}

fn delivered(inner: &Inner, mid: &str) -> Frame {
    let sig = hex::encode(inner.id.sign(&receipt_bytes(mid, status::DELIVERED)));
    Frame::Ack { mid: mid.into(), kind: status::DELIVERED, sig }
}

fn handle(inner: &Arc<Inner>, contact: i64, peer: &PublicIdentity, frame: Frame, reply: &UnboundedSender<Frame>, wake: &Notify) -> Result<()> {
    match frame {
        Frame::Msg { .. } | Frame::Call { .. } if inner.store.lock().unwrap().contact(contact)?.is_none_or(|c| c.hidden) => {
            // Someone known only through a group can take part in that group
            // and nothing else: no direct messages, files or calls.
        }
        Frame::Msg { mid, ts, text, kind, file, dur } => {
            let kind = if kind.is_empty() { "text".to_string() } else { kind };
            if mid.len() > 64 || text.len() > MAX_TEXT_BYTES || !KINDS.contains(&kind.as_str()) {
                bail!("bad message");
            }
            if (kind == "text") != file.is_none() {
                bail!("bad message");
            }
            // A sender's clock is not trusted to be in the future.
            let ts = ts.min(now_ms());
            let store = inner.store.lock().unwrap();
            let (complete, added) = match store.message_by_mid(contact, &mid)? {
                // A resend. Confirm again once the file (if any) is here.
                Some(m) => (m.file.is_none_or(|f| f.done || f.failed), None),
                None => {
                    let mut att_id = None;
                    let mut complete = true;
                    if let Some(f) = file {
                        let limit = max_bytes(&kind);
                        if store.atts_pending(contact)?.len() >= MAX_PENDING_FILES {
                            bail!("too many unfinished files");
                        }
                        if f.size == 0 || f.size > limit || f.hash.len() != 64 || !f.hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                            bail!("bad file description");
                        }
                        let mut att = Att {
                            id: 0, contact, out: false, mid: mid.clone(), name: clean_name(&f.name),
                            mime: clean_mime(&f.mime), size: f.size, hash: f.hash.to_ascii_lowercase(), have: 0,
                            done: false, failed: false,
                            // Small things arrive by themselves; a large file waits to be asked for.
                            wanted: kind != "file" || f.size <= AUTO_FETCH_BYTES,
                            key: hex::encode(crypto::random::<32>()), blob: hex::encode(crypto::random::<16>()),
                        };
                        // Already have these exact bytes (a sticker seen before).
                        if let Some(same) = store.att_complete(&att.hash)?.filter(|s| s.size == att.size && s.contact == contact) {
                            (att.key, att.blob, att.have, att.done) = (same.key, same.blob, same.size, true);
                        }
                        store.att_put(&mut att)?;
                        complete = att.done;
                        att_id = Some(att.id);
                    }
                    let m = store.message_add_full(contact, &mid, false, status::IN_UNREAD, ts, &text, &kind, att_id, dur.min(3_600_000))?;
                    (complete, m)
                }
            };
            drop(store);
            if complete {
                // Saved (now or earlier): confirm, so the sender stops resending.
                let _ = reply.send(delivered(inner, &mid));
            } else {
                wake.notify_one();
            }
            if let Some(msg) = added {
                inner.emit(json!({"t": "message", "contact": contact, "msg": msg}));
            }
        }
        Frame::Group { gid, mid, ts, kind, text, roster } => {
            if gid.len() > 64 || mid.len() > 128 || text.len() > MAX_TEXT_BYTES {
                bail!("bad group message");
            }
            // Confirmed (so the sender stops repeating it) only for groups
            // this device knows; anything else costs the sender nothing here.
            if on_group(inner, contact, &gid, &mid, ts.min(now_ms()), &kind, &text, roster)? {
                let _ = reply.send(delivered(inner, &mid));
            }
        }
        Frame::Call { id, kind, data, sig } => {
            if !CALL_KINDS.contains(&kind.as_str()) || id.is_empty() || id.len() > 64 || data.len() > 64 * 1024 {
                bail!("bad call message");
            }
            if let Some(bytes) = call_signed_bytes(&id, &kind, &data)? {
                if !peer.verify(&bytes, &hex::decode(sig)?) {
                    bail!("call signature is not valid");
                }
            }
            inner.emit(json!({"t": "call", "contact": contact, "id": id, "kind": kind, "data": data}));
        }
        Frame::Ack { mid, kind, sig } => {
            if kind != status::DELIVERED && kind != status::READ {
                bail!("unknown receipt");
            }
            if !peer.verify(&receipt_bytes(&mid, kind), &hex::decode(sig)?) {
                bail!("receipt signature is not valid");
            }
            let store = inner.store.lock().unwrap();
            match store.owed_done(contact, &mid)? {
                // A group message: "delivered" once every member has it.
                Some(chat) if chat != 0 => {
                    let st = if store.owed_left(&mid)? == 0 { status::DELIVERED } else { status::SENT };
                    store.message_set_status(chat, &mid, st)?;
                    inner.emit(json!({"t": "status", "contact": chat, "mid": mid, "status": st}));
                }
                Some(_) => {}
                None => {
                    if store.message_status(contact, &mid, true, kind)? {
                        inner.emit(json!({"t": "status", "contact": contact, "mid": mid, "status": kind}));
                    }
                }
            }
        }
        Frame::Addrs { addrs } => {
            let store = inner.store.lock().unwrap();
            // A group-only member is reached at the address it connected
            // from; it cannot hand this device a list of places to dial.
            if let Some(mut c) = store.contact(contact)?.filter(|c| !c.hidden) {
                let current = c.addrs.first().cloned(); // where they are right now
                let mut list: Vec<String> = current.into_iter().collect();
                for a in addrs.iter().take(MAX_ADDRS).filter_map(|a| parse_addr(a, inner.cfg.loopback)) {
                    let a = a.to_string();
                    if !list.contains(&a) {
                        list.push(a);
                    }
                }
                list.truncate(MAX_ADDRS);
                c.addrs = list;
                store.contact_put(&mut c)?;
            }
        }
    }
    Ok(())
}

// -------------------------------------------------------------- file transfer
//
// The receiver asks for a file by hash and byte offset on a fresh QUIC stream,
// so chat messages never queue behind a large file. Each stream has its own
// keys, derived from the session's transfer key and a random stream id.

fn stream_keys(xfer: &[u8; 32], sid: &[u8]) -> ([u8; 32], [u8; 32]) {
    (hkdf32(sid, xfer, b"dchat-fetch-request"), hkdf32(sid, xfer, b"dchat-fetch-data"))
}

fn counter(n: u64) -> [u8; 12] {
    let mut c = [0u8; 12];
    c[4..].copy_from_slice(&n.to_be_bytes());
    c
}

fn file_event(inner: &Inner, contact: i64, a: &Att, have: u64) {
    inner.emit(json!({"t": "file", "contact": contact, "mid": a.mid, "id": a.id, "have": have,
        "size": a.size, "done": a.done, "failed": a.failed, "out": a.out}));
}

/// Sends a file's bytes from the requested offset. Only files this device
/// sent to this same contact can be asked for.
async fn serve(inner: &Arc<Inner>, contact: i64, xfer: [u8; 32], mut send: quinn::SendStream, mut recv: quinn::RecvStream) -> Result<()> {
    let sid = read_frame(&mut recv, 16).await?;
    let (k_req, k_data) = stream_keys(&xfer, &sid);
    let req: FetchRequest = serde_json::from_slice(&crypto::open(&k_req, &counter(0), b"", &read_frame(&mut recv, 4096).await?)?)?;
    let found = {
        let store = inner.store.lock().unwrap();
        store.att_outgoing(contact, &req.hash)?.map(|a| (store.blob_path(&a.blob), a))
    };
    let found = found.filter(|(_, a)| req.offset % CHUNK as u64 == 0 && req.offset < a.size);
    let reply = FetchReply { ok: found.is_some(), size: found.as_ref().map_or(0, |(_, a)| a.size) };
    write_frame(&mut send, &crypto::seal(&k_data, &counter(0), b"", &serde_json::to_vec(&reply)?)).await?;
    if let Some((path, att)) = found {
        let mut reader = BlobReader::open(&path, att.key_bytes()?)?;
        let (mut index, mut n, mut sent) = (req.offset / CHUNK as u64, 0u64, req.offset);
        while let Some(chunk) = reader.chunk(index)? {
            n += 1;
            write_frame(&mut send, &crypto::seal(&k_data, &counter(n), b"", &chunk)).await?;
            inner.served.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            sent += chunk.len() as u64;
            index += 1;
            if n % 16 == 0 {
                file_event(inner, contact, &att, sent.min(att.size));
            }
        }
        file_event(inner, contact, &att, att.size);
    }
    send.finish()?;
    let _ = send.stopped().await; // wait until the other side has it all
    Ok(())
}

/// Downloads one file, continuing from what is already stored. An `Err`
/// means the connection failed; a file that cannot be had is marked failed.
async fn fetch(inner: &Arc<Inner>, contact: i64, xfer: &[u8; 32], conn: &quinn::Connection, reply: &UnboundedSender<Frame>, mut att: Att) -> Result<()> {
    let key = att.key_bytes()?;
    let path = inner.store.lock().unwrap().blob_path(&att.blob);
    let chunk = CHUNK as u64;
    let offset = att.have - att.have % chunk;
    let save = |a: &mut Att| inner.store.lock().unwrap().att_put(a);

    let (mut send, mut recv) = conn.open_bi().await?;
    let sid: [u8; 16] = crypto::random();
    let (k_req, k_data) = stream_keys(xfer, &sid);
    write_frame(&mut send, &sid).await?;
    let req = serde_json::to_vec(&FetchRequest { hash: att.hash.clone(), offset })?;
    write_frame(&mut send, &crypto::seal(&k_req, &counter(0), b"", &req)).await?;
    let head: FetchReply = serde_json::from_slice(&crypto::open(&k_data, &counter(0), b"", &read_frame(&mut recv, 4096).await?)?)?;

    let mut bad = !head.ok || head.size != att.size;
    if !bad {
        let mut writer = BlobWriter::open(&path, key, offset / chunk)?;
        att.have = offset;
        let mut n = 0u64;
        let mut result: Result<()> = Ok(());
        while att.have < att.size {
            let frame = match read_frame(&mut recv, CHUNK + 64).await {
                Ok(f) => f,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            };
            n += 1;
            let Ok(data) = crypto::open(&k_data, &counter(n), b"", &frame) else {
                bad = true;
                break;
            };
            if data.len() as u64 != chunk.min(att.size - att.have) {
                bad = true;
                break;
            }
            writer.write_chunk(&data)?;
            att.have += data.len() as u64;
            if n % 16 == 0 {
                save(&mut att)?; // progress survives a crash or restart
                file_event(inner, contact, &att, att.have);
            }
        }
        let _ = writer.sync();
        drop(writer);
        if let Err(e) = result {
            save(&mut att)?;
            return Err(e); // interrupted: the next session continues from `have`
        }
    }
    if !bad {
        // The whole file must match the hash named in the message.
        let p = path.clone();
        bad = match tokio::task::spawn_blocking(move || BlobReader::open(&p, key)?.digest()).await {
            Ok(Ok((hash, size))) => hash != att.hash || size != att.size,
            _ => true,
        };
    }
    if !bad {
        let kind = inner.store.lock().unwrap().message_by_mid(contact, &att.mid)?.map(|m| m.kind);
        bad = match kind.as_deref() {
            Some("sticker") => BlobReader::open(&path, key)?.read_all(2 << 20).map_or(true, |b| blob::check_sticker(&b).is_err()),
            Some("pack") => BlobReader::open(&path, key)?.read_all(MAX_INLINE_BYTES).map_or(true, |b| parse_bundle(&b).is_err()),
            _ => false,
        };
    }
    if bad {
        let _ = std::fs::remove_file(&path);
        (att.have, att.failed) = (0, true);
    } else {
        att.done = true;
    }
    save(&mut att)?;
    file_event(inner, contact, &att, att.have);
    // Either way the sender can stop offering it.
    let _ = reply.send(delivered(inner, &att.mid));
    Ok(())
}

async fn dial_loop(inner: Arc<Inner>) {
    // Group-only members are tried by the clock, about once a minute, so
    // nothing a peer does can make this device dial them faster.
    let mut hidden_at = Instant::now() - HIDDEN_DIAL_EVERY;
    while !inner.stopped.load(Ordering::SeqCst) {
        let hidden_round = hidden_at.elapsed() >= HIDDEN_DIAL_EVERY;
        if hidden_round {
            hidden_at = Instant::now();
        }
        let contacts = inner.store.lock().unwrap().contacts().unwrap_or_default();
        *inner.known_nets.lock().unwrap() = contacts
            .iter()
            .filter(|c| !c.hidden)
            .flat_map(|c| c.addrs.iter())
            .filter_map(|a| a.parse::<SocketAddrV6>().ok())
            .filter_map(|a| a.ip().octets()[..8].try_into().ok())
            .collect();
        for c in contacts {
            if c.hidden && !hidden_round && !inner.fresh.lock().unwrap().remove(&c.id) {
                continue;
            }
            // Someone whose invite we still have to present is dialled even
            // if a connection exists (it may be a group-only one).
            let connected = inner.sessions.lock().unwrap().contains_key(&c.id);
            if (connected && c.token.is_none()) || !inner.dialing.lock().unwrap().insert(c.id) {
                continue;
            }
            let inner = inner.clone();
            tokio::spawn(async move {
                let id = c.id;
                let ready = dial(&inner, c).await;
                inner.dialing.lock().unwrap().remove(&id);
                if let Some(r) = ready {
                    r.run(inner).await;
                }
            });
        }
        tokio::select! {
            _ = tokio::time::sleep(DIAL_EVERY) => {}
            _ = inner.kick.notified() => {}
        }
    }
}

/// Tries all known addresses of a contact at once; the first that proves the
/// right identity wins.
async fn dial(inner: &Arc<Inner>, c: Contact) -> Option<Ready> {
    let expect: [u8; 32] = hex::decode(&c.fp).ok()?.try_into().ok()?;
    let token = c.token.as_deref().and_then(|t| hex::decode(t).ok());
    let name: String = inner.store.lock().unwrap().kv_get("name").ok()?.unwrap_or_default();
    let (tx, mut rx) = tokio::sync::mpsc::channel(MAX_ADDRS);
    for addr in c.addrs.iter().filter_map(|a| parse_addr(a, inner.cfg.loopback)) {
        let (inner, tx, token, name) = (inner.clone(), tx.clone(), token.clone(), name.clone());
        tokio::spawn(async move {
            let attempt = async {
                // With an invite token first. If that is refused, once more
                // without: the other side may already have accepted the
                // invite when an earlier attempt was cut off half-way.
                let tries: Vec<Option<&[u8]>> = match token.as_deref() {
                    Some(t) => vec![Some(t), None],
                    None => vec![None],
                };
                let mut last = anyhow!("no attempt made");
                for t in tries {
                    let one = async {
                        let conn = inner.endpoint.connect_with(inner.client.clone(), addr, "dchat")?.await?;
                        let (send, recv) = conn.open_bi().await?;
                        let bind = binding(&conn)?;
                        match session::initiate(recv, send, &inner.id, &name, &bind, t, &inner.chain, &expect).await {
                            Ok((peer, stx, srx, xfer)) => Ok((peer, stx, srx, conn, xfer)),
                            Err(e) => {
                                conn.close(0u32.into(), b"");
                                Err(e)
                            }
                        }
                    };
                    match tokio::time::timeout(DIAL_TIMEOUT, one).await {
                        Ok(Ok(ok)) => return Ok(ok),
                        Ok(Err(e)) => last = e,
                        Err(_) => last = anyhow!("timed out"),
                    }
                }
                Err(last)
            };
            if let Ok(Ok(ok)) = tokio::time::timeout(DIAL_TIMEOUT * 2, attempt).await {
                let _ = tx.send(ok).await;
            }
        });
    }
    drop(tx);
    let (peer, stx, srx, conn, xfer) = rx.recv().await?;
    // Any slower duplicates are closed when their handles drop.
    tokio::spawn(async move {
        while let Some((_, _, _, extra, _)) = rx.recv().await {
            extra.close(0u32.into(), b"duplicate");
        }
    });
    let contact = admit(inner, &peer, conn.remote_address(), true).ok()?;
    let preferred = inner.fp < expect; // we are the caller
    Some(Ready { contact, peer: peer.identity, tx: stx, rx: srx, conn, preferred, xfer })
}

/// Notices when this device changes network and tells connected contacts.
async fn address_watch(inner: Arc<Inner>) {
    let mut last = local_addrs(inner.cfg.loopback);
    while !inner.stopped.load(Ordering::SeqCst) {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let now = local_addrs(inner.cfg.loopback);
        if now != last {
            last = now;
            for s in inner.sessions.lock().unwrap().values() {
                let _ = s.tx.send(inner.my_addr_frame());
            }
            inner.emit(json!({"t": "net"}));
            inner.kick.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_round_trip() {
        let inv = Invite {
            fp: [3; 32],
            token: [4; 16],
            expires: 99,
            addrs: vec!["[2001:db8::7]:4242".parse().unwrap()],
            name: "Sara".into(),
        };
        let link = encode_invite(&inv);
        let back = decode_invite(&link).unwrap();
        assert_eq!((back.fp, back.token, back.expires, back.name.as_str()), ([3; 32], [4; 16], 99, "Sara"));
        assert_eq!(back.addrs, inv.addrs);
        assert!(decode_invite("dchat:AAAA").is_err());
        assert!(decode_invite("https://example.com").is_err());
    }

    #[test]
    fn sticker_packs_are_checked() {
        let me = Identity::generate();
        let b64 = base64::engine::general_purpose::STANDARD;
        let image = b"GIF89a\x40\x00\x40\x00....\x3b".to_vec();
        let make = |name: &str, signed_name: &str, images: Vec<Vec<u8>>| {
            serde_json::to_vec(&Bundle {
                v: 1,
                pid: "p1".into(),
                name: name.into(),
                author: hex::encode(me.public().to_bytes()),
                author_name: "Sara".into(),
                sig: hex::encode(me.sign(&pack_digest("p1", signed_name, "Sara", &images))),
                stickers: images.iter().map(|i| b64.encode(i)).collect(),
            })
            .unwrap()
        };
        let (p, images) = parse_bundle(&make("Cats", "Cats", vec![image.clone()])).unwrap();
        assert_eq!((p.name.as_str(), images.len()), ("Cats", 1));
        // Changed after signing, a file that is not an image, and plain junk.
        assert!(parse_bundle(&make("Dogs", "Cats", vec![image.clone()])).is_err());
        assert!(parse_bundle(&make("Cats", "Cats", vec![b"MZ program".to_vec()])).is_err());
        assert!(parse_bundle(&make("Cats", "Cats", vec![])).is_err());
        assert!(parse_bundle(b"{not json").is_err());
        assert!(parse_bundle(&[0xff; 100]).is_err());
    }

    #[test]
    fn call_fingerprints_are_what_is_signed() {
        let sdp = "v=0\r\na=fingerprint:sha-256 AA:BB\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=fingerprint:sha-256 AA:BB\r\n";
        let a = call_signed_bytes("c1", "offer", sdp).unwrap().unwrap();
        assert_eq!(String::from_utf8(a.clone()).unwrap(), "dchat-call-v1|c1|offer|sha-256 aa:bb");
        // A swapped certificate, another call or another role changes it.
        assert_ne!(a, call_signed_bytes("c1", "offer", &sdp.replace("BB", "CC")).unwrap().unwrap());
        assert_ne!(a, call_signed_bytes("c2", "offer", sdp).unwrap().unwrap());
        assert_ne!(a, call_signed_bytes("c1", "answer", sdp).unwrap().unwrap());
        assert!(call_signed_bytes("c1", "offer", "v=0\r\n").is_err());
        assert!(call_signed_bytes("c1", "ice", "{}").unwrap().is_none());
    }

    #[test]
    fn file_names_are_made_safe() {
        assert_eq!(clean_name("..\\..\\windows\\evil.exe"), "evil.exe");
        assert_eq!(clean_name("/etc/passwd"), "passwd");
        assert_eq!(clean_name("a<b>:c|d?.txt"), "abcd.txt");
        assert_eq!(clean_name(".."), "file");
        assert_eq!(clean_mime("image/png"), "image/png");
        assert_eq!(clean_mime("text/html\r\nx: y"), "application/octet-stream");
    }

    #[test]
    fn only_routable_ipv6_is_accepted() {
        assert!(parse_addr("[2001:db8::1]:5000", false).is_some());
        assert!(parse_addr("[fd00::1]:5000", false).is_some());
        assert!(parse_addr("[::1]:5000", false).is_none());
        assert!(parse_addr("[::1]:5000", true).is_some());
        assert!(parse_addr("[fe80::1]:5000", false).is_none());
        assert!(parse_addr("192.0.2.1:5000", false).is_none());
        assert!(parse_addr("[::ffff:192.0.2.1]:5000", false).is_none());
        assert!(parse_addr("[2001:db8::1]:0", false).is_none());
    }
}
