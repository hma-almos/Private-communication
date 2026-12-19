//! Cryptographic building blocks. Only published algorithms from reviewed
//! crates are used here; this file just wires them together.
//!
//! Identity  : Ed25519 + ML-DSA-65 (both signatures must verify)
//! Agreement : X25519 + ML-KEM-768 (both secrets feed the key derivation)
//! Symmetric : (X)ChaCha20-Poly1305, HKDF-SHA-256, Argon2id

use anyhow::{anyhow, bail, Result};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, XChaCha20Poly1305};
use ed25519_dalek::Signer as _;
use hkdf::Hkdf;
use ml_dsa::signature::Keypair as _;
use ml_dsa::MlDsa65;
use ml_kem::kem::{Decapsulate, Encapsulate, Kem, KeyExport, TryKeyInit};
use ml_kem::MlKem768;
use sha2::{Digest, Sha256};
use zeroize::Zeroize;

pub const ED_PUB_LEN: usize = 32;
pub const PQ_PUB_LEN: usize = 1952;
pub const ED_SIG_LEN: usize = 64;
pub const PQ_SIG_LEN: usize = 3309;
pub const KEM_EK_LEN: usize = 1184;
pub const KEM_CT_LEN: usize = 1088;

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("system random number generator failed");
    b
}

pub fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        // Length prefix keeps the parts from running into each other.
        h.update((p.len() as u64).to_be_bytes());
        h.update(p);
    }
    h.finalize().into()
}

/// Public name of an invite token. It is sent in the open so the listener
/// can find the token; the token itself never travels.
pub fn invite_id(token: &[u8]) -> [u8; 16] {
    sha256(&[b"dchat-invite-id", token])[..16].try_into().unwrap()
}

pub fn hkdf(salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) {
    Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, out)
        .expect("hkdf output length is valid");
}

pub fn hkdf32(salt: &[u8], ikm: &[u8], info: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    hkdf(salt, ikm, info, &mut out);
    out
}

/// ChaCha20-Poly1305 with a caller-chosen 96-bit nonce. Callers must never
/// reuse a (key, nonce) pair; the session layer uses a fresh key per message.
pub fn seal(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], msg: &[u8]) -> Vec<u8> {
    let c = ChaCha20Poly1305::new_from_slice(key).expect("32-byte key");
    c.encrypt(nonce.as_slice().try_into().expect("12-byte nonce"), Payload { msg, aad })
        .expect("encryption cannot fail")
}

pub fn open(key: &[u8; 32], nonce: &[u8; 12], aad: &[u8], ct: &[u8]) -> Result<Vec<u8>> {
    let c = ChaCha20Poly1305::new_from_slice(key).expect("32-byte key");
    c.decrypt(nonce.as_slice().try_into().expect("12-byte nonce"), Payload { msg: ct, aad })
        .map_err(|_| anyhow!("decryption failed"))
}

/// XChaCha20-Poly1305 with a random 192-bit nonce in front of the ciphertext.
/// Used for data at rest, where many records share one key.
pub fn seal_random(key: &[u8; 32], aad: &[u8], msg: &[u8]) -> Vec<u8> {
    let nonce: [u8; 24] = random();
    let c = XChaCha20Poly1305::new_from_slice(key).expect("32-byte key");
    let ct = c
        .encrypt(nonce.as_slice().try_into().expect("24-byte nonce"), Payload { msg, aad })
        .expect("encryption cannot fail");
    let mut out = nonce.to_vec();
    out.extend_from_slice(&ct);
    out
}

pub fn open_random(key: &[u8; 32], aad: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 24 + 16 {
        bail!("ciphertext too short");
    }
    let (nonce, ct) = data.split_at(24);
    let c = XChaCha20Poly1305::new_from_slice(key).expect("32-byte key");
    c.decrypt(nonce.try_into().expect("24-byte nonce"), Payload { msg: ct, aad })
        .map_err(|_| anyhow!("decryption failed"))
}

pub fn argon2id(passcode: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let mut out = [0u8; 32];
    argon2::Argon2::default() // Argon2id v19, 19 MiB, 2 passes
        .hash_password_into(passcode.as_bytes(), salt, &mut out)
        .map_err(|e| anyhow!("argon2: {e}"))?;
    Ok(out)
}

// ---------------------------------------------------------------- identity

/// The long-term identity key pair. Never leaves the device unencrypted.
pub struct Identity {
    seed: [u8; 64],
    ed: ed25519_dalek::SigningKey,
    pq: ml_dsa::SigningKey<MlDsa65>,
}

impl Drop for Identity {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}

impl Identity {
    pub fn generate() -> Self {
        Self::from_seed(random())
    }

    pub fn from_seed(seed: [u8; 64]) -> Self {
        let ed_seed: [u8; 32] = seed[..32].try_into().unwrap();
        let pq_seed: [u8; 32] = seed[32..].try_into().unwrap();
        Identity {
            seed,
            ed: ed25519_dalek::SigningKey::from_bytes(&ed_seed),
            pq: ml_dsa::SigningKey::<MlDsa65>::from_seed(&pq_seed.into()),
        }
    }

    pub fn seed(&self) -> &[u8; 64] {
        &self.seed
    }

    pub fn public(&self) -> PublicIdentity {
        PublicIdentity {
            ed: self.ed.verifying_key().to_bytes(),
            pq: self.pq.verifying_key().encode().to_vec(),
        }
    }

    /// Ed25519 signature followed by ML-DSA-65 signature.
    pub fn sign(&self, msg: &[u8]) -> Vec<u8> {
        let mut out = self.ed.sign(msg).to_bytes().to_vec();
        let pq: ml_dsa::Signature<MlDsa65> = ml_dsa::Signer::sign(&self.pq, msg);
        out.extend_from_slice(&pq.encode());
        out
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct PublicIdentity {
    pub ed: [u8; ED_PUB_LEN],
    pub pq: Vec<u8>,
}

impl PublicIdentity {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut v = self.ed.to_vec();
        v.extend_from_slice(&self.pq);
        v
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self> {
        if b.len() != ED_PUB_LEN + PQ_PUB_LEN {
            bail!("bad identity key length");
        }
        Ok(PublicIdentity { ed: b[..ED_PUB_LEN].try_into().unwrap(), pq: b[ED_PUB_LEN..].to_vec() })
    }

    /// 32-byte name of this identity. Contacts are stored and compared by it.
    pub fn fingerprint(&self) -> [u8; 32] {
        sha256(&[b"dchat-identity-v1", &self.ed, &self.pq])
    }

    /// True only if both signatures are valid.
    pub fn verify(&self, msg: &[u8], sig: &[u8]) -> bool {
        if sig.len() != ED_SIG_LEN + PQ_SIG_LEN {
            return false;
        }
        let Ok(ed_key) = ed25519_dalek::VerifyingKey::from_bytes(&self.ed) else { return false };
        let ed_sig = ed25519_dalek::Signature::from_bytes(sig[..ED_SIG_LEN].try_into().unwrap());
        if ed_key.verify_strict(msg, &ed_sig).is_err() {
            return false;
        }
        let Ok(enc) = self.pq.as_slice().try_into() else { return false };
        let pq_key = ml_dsa::VerifyingKey::<MlDsa65>::decode(&enc);
        let Ok(pq_sig) = ml_dsa::Signature::<MlDsa65>::try_from(&sig[ED_SIG_LEN..]) else {
            return false;
        };
        ml_dsa::Verifier::verify(&pq_key, msg, &pq_sig).is_ok()
    }
}

/// Sixty digits that two people compare to confirm nobody sits between them.
/// Both sides compute the same value.
pub fn safety_number(a: &[u8; 32], b: &[u8; 32]) -> String {
    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
    let mut bytes = [0u8; 60];
    hkdf(b"dchat-safety-number-v1", &[lo.as_slice(), hi.as_slice()].concat(), b"", &mut bytes);
    bytes
        .chunks(5)
        .map(|c| {
            let n = c.iter().fold(0u64, |acc, x| (acc << 8) | *x as u64) % 100_000;
            format!("{n:05}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ------------------------------------------------------ hybrid key agreement

/// One side's ephemeral secrets for a single handshake.
pub struct Ephemeral {
    x: x25519_dalek::StaticSecret,
    pub x_pub: [u8; 32],
}

impl Ephemeral {
    pub fn new() -> Self {
        let x = x25519_dalek::StaticSecret::from(random::<32>());
        let x_pub = x25519_dalek::PublicKey::from(&x).to_bytes();
        Ephemeral { x, x_pub }
    }

    pub fn dh(&self, their_pub: &[u8; 32]) -> Result<[u8; 32]> {
        let s = self.x.diffie_hellman(&x25519_dalek::PublicKey::from(*their_pub));
        if !s.was_contributory() {
            bail!("weak key share");
        }
        Ok(s.to_bytes())
    }
}

pub struct KemSecret(<MlKem768 as Kem>::DecapsulationKey);

/// Returns (secret half, public encapsulation key bytes).
pub fn kem_generate() -> (KemSecret, Vec<u8>) {
    let (dk, ek) = MlKem768::generate_keypair();
    (KemSecret(dk), ek.to_bytes().to_vec())
}

/// Returns (ciphertext to send back, shared secret).
pub fn kem_encapsulate(ek: &[u8]) -> Result<(Vec<u8>, [u8; 32])> {
    let ek = <MlKem768 as Kem>::EncapsulationKey::new_from_slice(ek)
        .map_err(|_| anyhow!("bad key share"))?;
    let (ct, ss) = ek.encapsulate();
    Ok((ct.to_vec(), ss.into()))
}

pub fn kem_decapsulate(dk: &KemSecret, ct: &[u8]) -> Result<[u8; 32]> {
    let ss = dk.0.decapsulate_slice(ct).map_err(|_| anyhow!("bad key share"))?;
    Ok(ss.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify() {
        let id = Identity::generate();
        let sig = id.sign(b"hello");
        assert_eq!(sig.len(), ED_SIG_LEN + PQ_SIG_LEN);
        assert_eq!(id.public().pq.len(), PQ_PUB_LEN);
        assert!(id.public().verify(b"hello", &sig));
        assert!(!id.public().verify(b"hellp", &sig));
        // Breaking either half must fail.
        let mut bad = sig.clone();
        bad[0] ^= 1;
        assert!(!id.public().verify(b"hello", &bad));
        let mut bad = sig.clone();
        bad[ED_SIG_LEN + 5] ^= 1;
        assert!(!id.public().verify(b"hello", &bad));
        assert!(!Identity::generate().public().verify(b"hello", &sig));
        // Same seed, same identity.
        assert!(Identity::from_seed(*id.seed()).public() == id.public());
    }

    #[test]
    fn hybrid_agreement() {
        let (a, b) = (Ephemeral::new(), Ephemeral::new());
        assert_eq!(a.dh(&b.x_pub).unwrap(), b.dh(&a.x_pub).unwrap());
        assert!(a.dh(&[0u8; 32]).is_err());
        let (dk, ek) = kem_generate();
        assert_eq!(ek.len(), KEM_EK_LEN);
        let (ct, s1) = kem_encapsulate(&ek).unwrap();
        assert_eq!(ct.len(), KEM_CT_LEN);
        assert_eq!(kem_decapsulate(&dk, &ct).unwrap(), s1);
    }

    #[test]
    fn aead_round_trip() {
        let k = random::<32>();
        let ct = seal_random(&k, b"aad", b"secret");
        assert_eq!(open_random(&k, b"aad", &ct).unwrap(), b"secret");
        assert!(open_random(&k, b"other", &ct).is_err());
        let ct = seal(&k, &[0; 12], b"", b"x");
        assert!(open(&random::<32>(), &[0; 12], b"", &ct).is_err());
    }

    #[test]
    fn safety_number_is_symmetric() {
        let (a, b) = (random::<32>(), random::<32>());
        let n = safety_number(&a, &b);
        assert_eq!(n, safety_number(&b, &a));
        assert_eq!(n.len(), 12 * 5 + 11);
    }
}
