//! The encrypted session between two devices, run inside one QUIC stream.
//!
//! Handshake (sign-then-encrypt, in the style of SIGMA-I / TLS 1.3):
//!
//!   1. I -> R   X25519 share, ML-KEM-768 encapsulation key
//!   2. R -> I   X25519 share, ML-KEM-768 ciphertext
//!        both now hold  shared = X25519 secret || ML-KEM secret
//!        th = hash(msg 1, msg 2, TLS channel binding)
//!   3. I -> R   sealed{ identity keys, name, signature over th }
//!        The key for messages 3 and 4 also depends on something only the
//!        intended listener knows how to pick: the one-time invite token, or
//!        else the listener's own identity fingerprint. So a device that
//!        merely answers at that address cannot read who is calling, and an
//!        invite token is never sent, only used.
//!        R stops here, silently, unless I is an approved contact or holds a
//!        valid invite. R has revealed nothing about who it is.
//!   4. R -> I   sealed{ identity keys, name, signature over th and I's identity }
//!
//! Every later message gets its own key from a one-way chain, so a key taken
//! from memory cannot open earlier messages. New ephemeral secrets on every
//! connection (and connections are refreshed regularly) give the "healing"
//! property of a Diffie-Hellman ratchet. Because this app never stores
//! messages for an offline peer on a server, no ratchet state has to outlive
//! the connection.

use crate::crypto::{self, hkdf, hkdf32, Ephemeral, Identity, PublicIdentity};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeroize::Zeroize;

const MAGIC: &[u8; 4] = b"DCH1";
const MAX_HANDSHAKE_FRAME: usize = 160 * 1024; // room for a succession chain
pub const MAX_FRAME: usize = 256 * 1024;
const PAD_BLOCK: usize = 256;

pub struct Peer {
    pub identity: PublicIdentity,
    pub name: String,
    pub token: Option<Vec<u8>>,
    /// Proof that this identity continues an earlier one (see succession.rs).
    pub chain: Vec<Vec<u8>>,
}

#[derive(Serialize, Deserialize)]
struct AuthBody {
    id: String,
    name: String,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    succ: Vec<String>,
    sig: String,
}

pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8]) -> Result<()> {
    w.write_all(&(data.len() as u32).to_be_bytes()).await?;
    w.write_all(data).await?;
    w.flush().await?;
    Ok(())
}

pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R, max: usize) -> Result<Vec<u8>> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > max {
        bail!("frame too large");
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}

struct Chain {
    ck: [u8; 32],
    n: u64,
}

impl Chain {
    fn next(&mut self) -> ([u8; 32], u64) {
        let mut out = [0u8; 64];
        hkdf(b"", &self.ck, b"dchat-chain-v1", &mut out);
        self.ck.copy_from_slice(&out[..32]);
        let mk: [u8; 32] = out[32..].try_into().unwrap();
        out.zeroize();
        let n = self.n;
        self.n += 1;
        (mk, n)
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.ck.zeroize();
    }
}

pub struct Sender<W> {
    w: W,
    chain: Chain,
}

pub struct Receiver<R> {
    r: R,
    chain: Chain,
}

impl<W: AsyncWrite + Unpin> Sender<W> {
    pub async fn send(&mut self, msg: &[u8]) -> Result<()> {
        // Pad so an observer sees size classes, not exact lengths.
        let mut plain = (msg.len() as u32).to_be_bytes().to_vec();
        plain.extend_from_slice(msg);
        plain.resize(plain.len().div_ceil(PAD_BLOCK) * PAD_BLOCK, 0);
        let (mut mk, n) = self.chain.next();
        let ct = crypto::seal(&mk, &[0u8; 12], &n.to_be_bytes(), &plain);
        mk.zeroize();
        plain.zeroize();
        write_frame(&mut self.w, &ct).await
    }
}

impl<R: AsyncRead + Unpin> Receiver<R> {
    pub async fn recv(&mut self) -> Result<Vec<u8>> {
        let ct = read_frame(&mut self.r, MAX_FRAME + PAD_BLOCK + 64).await?;
        let (mut mk, n) = self.chain.next();
        let plain = crypto::open(&mk, &[0u8; 12], &n.to_be_bytes(), &ct);
        mk.zeroize();
        let plain = plain?;
        if plain.len() < 4 {
            bail!("short message");
        }
        let len = u32::from_be_bytes(plain[..4].try_into().unwrap()) as usize;
        plain.get(4..4 + len).map(|s| s.to_vec()).ok_or_else(|| anyhow!("bad padding"))
    }
}

struct Secrets {
    shared: [u8; 64],
    th: [u8; 32],
}

impl Drop for Secrets {
    fn drop(&mut self) {
        self.shared.zeroize();
    }
}

impl Secrets {
    fn new(dh: [u8; 32], kem: [u8; 32], hello1: &[u8], hello2: &[u8], binding: &[u8]) -> Self {
        let mut shared = [0u8; 64];
        shared[..32].copy_from_slice(&dh);
        shared[32..].copy_from_slice(&kem);
        Secrets { shared, th: crypto::sha256(&[b"dchat-handshake-v1", hello1, hello2, binding]) }
    }

    /// Key for the identity messages. `psk` is the invite token, or the
    /// fingerprint the caller expects the listener to have.
    fn hs_key(&self, who: &[u8], psk: &[u8]) -> [u8; 32] {
        hkdf32(&self.th, &[self.shared.as_slice(), &crypto::sha256(&[psk])].concat(), &[b"dchat-hs2-", who].concat())
    }

    /// The two message chains, plus a key for file-transfer streams.
    fn chains(&self, fp_i: &[u8; 32], fp_r: &[u8; 32]) -> (Chain, Chain, [u8; 32]) {
        let salt = crypto::sha256(&[b"dchat-session-v1", &self.th, fp_i, fp_r]);
        (
            Chain { ck: hkdf32(&salt, &self.shared, b"i2r"), n: 0 },
            Chain { ck: hkdf32(&salt, &self.shared, b"r2i"), n: 0 },
            hkdf32(&salt, &self.shared, b"transfer"),
        )
    }
}

fn auth_seal(key: &[u8; 32], me: &Identity, name: &str, token: Option<&[u8]>, chain: &[Vec<u8>], signed: &[u8]) -> Vec<u8> {
    use base64::Engine as _;
    let body = AuthBody {
        id: hex::encode(me.public().to_bytes()),
        name: name.chars().take(64).collect(),
        token: token.map(hex::encode),
        succ: chain.iter().map(|c| base64::engine::general_purpose::STANDARD.encode(c)).collect(),
        sig: hex::encode(me.sign(signed)),
    };
    crypto::seal(key, &[0u8; 12], b"dchat-auth", &serde_json::to_vec(&body).unwrap())
}

fn auth_open(key: &[u8; 32], frame: &[u8], signed: &[u8]) -> Result<Peer> {
    let body: AuthBody = serde_json::from_slice(&crypto::open(key, &[0u8; 12], b"dchat-auth", frame)?)?;
    let identity = PublicIdentity::from_bytes(&hex::decode(&body.id)?)?;
    if !identity.verify(signed, &hex::decode(&body.sig)?) {
        bail!("identity signature is not valid");
    }
    use base64::Engine as _;
    let chain = body
        .succ
        .iter()
        .take(crate::succession::MAX_CHAIN)
        .map(|c| base64::engine::general_purpose::STANDARD.decode(c))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Peer {
        identity,
        name: body.name.chars().take(64).collect(),
        token: body.token.map(hex::decode).transpose()?,
        chain,
    })
}

/// Builds the two directions of an encrypted channel from agreed keys. Used
/// by the device-to-device account transfer, which has its own handshake.
pub fn channel<R, W>(r: R, w: W, send_key: [u8; 32], recv_key: [u8; 32]) -> (Sender<W>, Receiver<R>) {
    (Sender { w, chain: Chain { ck: send_key, n: 0 } }, Receiver { r, chain: Chain { ck: recv_key, n: 0 } })
}

/// Dial side. Fails unless the other end proves it owns `expect_fp`, or
/// proves with a succession chain that it is that account on a new device.
#[allow(clippy::too_many_arguments)]
pub async fn initiate<R, W>(
    mut r: R,
    mut w: W,
    me: &Identity,
    my_name: &str,
    binding: &[u8],
    token: Option<&[u8]>,
    my_chain: &[Vec<u8>],
    expect_fp: &[u8; 32],
) -> Result<(Peer, Sender<W>, Receiver<R>, [u8; 32])>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let eph = Ephemeral::new();
    let (kem_secret, kem_ek) = crypto::kem_generate();
    let mut hello1 = [MAGIC.as_slice(), &eph.x_pub, &kem_ek].concat();
    if let Some(t) = token {
        hello1.extend_from_slice(&crypto::invite_id(t));
    }
    let psk: &[u8] = token.unwrap_or(expect_fp);
    write_frame(&mut w, &hello1).await?;

    let hello2 = read_frame(&mut r, MAX_HANDSHAKE_FRAME).await?;
    if hello2.len() != 32 + crypto::KEM_CT_LEN {
        bail!("bad handshake reply");
    }
    let dh = eph.dh(hello2[..32].try_into().unwrap())?;
    let kem = crypto::kem_decapsulate(&kem_secret, &hello2[32..])?;
    let s = Secrets::new(dh, kem, &hello1, &hello2, binding);

    let my_fp = me.public().fingerprint();
    // The signature also names who the caller means to reach.
    let signed = [b"dchat-auth-i".as_slice(), &s.th, &crypto::sha256(&[psk])].concat();
    write_frame(&mut w, &auth_seal(&s.hs_key(b"i", psk), me, my_name, None, my_chain, &signed)).await?;

    let frame = read_frame(&mut r, MAX_HANDSHAKE_FRAME).await?;
    let signed = [b"dchat-auth-r".as_slice(), &s.th, &my_fp].concat();
    let mut peer = auth_open(&s.hs_key(b"r", psk), &frame, &signed)?;
    peer.token = None; // only a caller can present an invite
    let their_fp = peer.identity.fingerprint();
    if &their_fp != expect_fp && !crate::succession::links(expect_fp, &peer.chain, &their_fp) {
        bail!("the device at this address is not the expected contact");
    }
    let (i2r, r2i, transfer) = s.chains(&my_fp, &their_fp);
    Ok((peer, Sender { w, chain: i2r }, Receiver { r, chain: r2i }, transfer))
}

/// Listening side. `invite` looks up a still-valid invite token by its public
/// id. `authorize` decides whether the caller may connect; if it says no,
/// this returns an error before anything identifying is sent.
#[allow(clippy::too_many_arguments)]
pub async fn respond<R, W, F, T>(
    mut r: R,
    mut w: W,
    me: &Identity,
    my_name: &str,
    binding: &[u8],
    my_chain: &[Vec<u8>],
    invite: T,
    authorize: F,
) -> Result<(Peer, Sender<W>, Receiver<R>, [u8; 32])>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    F: FnOnce(&Peer) -> bool,
    T: FnOnce(&[u8; 16]) -> Option<Vec<u8>>,
{
    let hello1 = read_frame(&mut r, MAX_HANDSHAKE_FRAME).await?;
    const PLAIN: usize = 4 + 32 + crypto::KEM_EK_LEN;
    if (hello1.len() != PLAIN && hello1.len() != PLAIN + 16) || &hello1[..4] != MAGIC {
        bail!("bad handshake");
    }
    let invite_id: Option<[u8; 16]> = hello1.get(PLAIN..).and_then(|b| b.try_into().ok());
    let eph = Ephemeral::new();
    let dh = eph.dh(hello1[4..36].try_into().unwrap())?;
    let (kem_ct, kem) = crypto::kem_encapsulate(&hello1[36..PLAIN])?;
    let hello2 = [eph.x_pub.as_slice(), &kem_ct].concat();
    write_frame(&mut w, &hello2).await?;
    let s = Secrets::new(dh, kem, &hello1, &hello2, binding);

    let frame = read_frame(&mut r, MAX_HANDSHAKE_FRAME).await?;
    let my_fp = me.public().fingerprint();
    // What the caller may have keyed its message to: the invite token it
    // named, or this account's fingerprint, now or before a device move.
    let token = invite_id.and_then(|id| invite(&id));
    let keys: Vec<Vec<u8>> = match (&invite_id, &token) {
        (Some(_), Some(t)) => vec![t.clone()],
        (Some(_), None) => bail!("unknown invite"),
        (None, _) => std::iter::once(my_fp)
            .chain(crate::succession::old_keys(my_chain).into_iter().rev())
            .map(|f| f.to_vec())
            .collect(),
    };
    let mut opened = None;
    for psk in &keys {
        let signed = [b"dchat-auth-i".as_slice(), &s.th, &crypto::sha256(&[psk])].concat();
        if let Ok(p) = auth_open(&s.hs_key(b"i", psk), &frame, &signed) {
            opened = Some((p, psk));
            break;
        }
    }
    let (mut peer, psk) = opened.ok_or_else(|| anyhow!("caller could not be identified"))?;
    peer.token = token.clone();
    if !authorize(&peer) {
        bail!("caller is not an approved contact");
    }
    let their_fp = peer.identity.fingerprint();
    let signed = [b"dchat-auth-r".as_slice(), &s.th, &their_fp].concat();
    write_frame(&mut w, &auth_seal(&s.hs_key(b"r", psk), me, my_name, None, my_chain, &signed)).await?;
    let (i2r, r2i, transfer) = s.chains(&their_fp, &my_fp);
    Ok((peer, Sender { w, chain: r2i }, Receiver { r, chain: i2r }, transfer))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pair(
        binding_i: &'static [u8],
        binding_r: &'static [u8],
        allow: bool,
        wrong_expect: bool,
        with_token: bool,
    ) -> (Result<[u8; 32]>, Result<[u8; 32]>) {
        let (a, b) = tokio::io::duplex(1 << 16);
        let (ar, aw) = tokio::io::split(a);
        let (br, bw) = tokio::io::split(b);
        let alice = Identity::generate();
        let bob = Identity::generate();
        let expect = if wrong_expect { [7u8; 32] } else { bob.public().fingerprint() };
        let alice_fp = alice.public().fingerprint();
        let i = tokio::spawn(async move {
            let (peer, mut tx, mut rx, key) = initiate(ar, aw, &alice, "Alice", binding_i, with_token.then_some(b"tok".as_slice()), &[], &expect).await?;
            assert_eq!(peer.name, "Bob");
            tx.send(b"one").await?;
            tx.send(&vec![9u8; 5000]).await?;
            assert_eq!(rx.recv().await?, b"two");
            Ok(key)
        });
        let r = tokio::spawn(async move {
            let (peer, mut tx, mut rx, key) = respond(br, bw, &bob, "Bob", binding_r, &[], |id| (id == &crypto::invite_id(b"tok")).then(|| b"tok".to_vec()), |p| {
                assert_eq!(p.token.as_deref(), with_token.then_some(b"tok".as_slice()));
                allow
            })
            .await?;
            assert_eq!(peer.identity.fingerprint(), alice_fp);
            assert_eq!(rx.recv().await?, b"one");
            assert_eq!(rx.recv().await?, vec![9u8; 5000]);
            tx.send(b"two").await?;
            Ok(key)
        });
        (i.await.unwrap(), r.await.unwrap())
    }

    #[tokio::test]
    async fn handshake_and_messages() {
        let (i, r) = pair(b"same", b"same", true, false, true).await;
        assert_eq!(i.unwrap(), r.unwrap());
    }

    #[tokio::test]
    async fn unapproved_caller_learns_nothing() {
        let (i, r) = pair(b"same", b"same", false, false, true).await;
        assert!(i.is_err() && r.is_err());
    }

    #[tokio::test]
    async fn man_in_the_middle_is_detected() {
        // Different TLS sessions on each side means someone sits between.
        let (i, r) = pair(b"left", b"right", true, false, true).await;
        assert!(i.is_err() && r.is_err());
    }

    #[tokio::test]
    async fn wrong_identity_is_rejected() {
        let (i, _) = pair(b"same", b"same", true, true, true).await;
        assert!(i.is_err());
    }

    #[tokio::test]
    async fn known_contacts_connect_without_a_token() {
        let (i, r) = pair(b"same", b"same", true, false, false).await;
        assert_eq!(i.unwrap(), r.unwrap());
    }

    #[tokio::test]
    async fn a_device_that_is_not_the_one_called_cannot_read_the_caller() {
        // The caller wants someone else; this listener cannot even open the
        // identity message, so it learns nothing about who is calling.
        let (i, r) = pair(b"same", b"same", true, true, false).await;
        assert!(i.is_err());
        assert_eq!(r.unwrap_err().to_string(), "caller could not be identified");
    }
}
