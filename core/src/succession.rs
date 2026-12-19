//! Moving an account to a new device.
//!
//! The new device makes a fresh identity key. The old key signs a short
//! statement, "my account continues under this new key". The new device shows
//! that statement to every contact when it connects; a contact that knew the
//! old key switches to the new one and from then on refuses the old key. So
//! a device that was replaced, lost or stolen can no longer act as the user.
//!
//! Several moves in a row form a chain (A -> B -> C), so a contact who was
//! offline for a while can still follow from the key it knows to the current one.

use crate::crypto::{Identity, PublicIdentity, ED_PUB_LEN, ED_SIG_LEN, PQ_PUB_LEN, PQ_SIG_LEN};

const PUB: usize = ED_PUB_LEN + PQ_PUB_LEN;
const SIG: usize = ED_SIG_LEN + PQ_SIG_LEN;
const LEN: usize = PUB + 32 + 8 + SIG;
pub const MAX_CHAIN: usize = 8;

fn signed(new_fp: &[u8; 32], ts: u64) -> Vec<u8> {
    [b"dchat-succession-v1".as_slice(), new_fp, &ts.to_be_bytes()].concat()
}

/// A statement by `old` that the account continues under `new_fp`.
pub fn make(old: &Identity, new_fp: &[u8; 32], ts: u64) -> Vec<u8> {
    let mut c = old.public().to_bytes();
    c.extend_from_slice(new_fp);
    c.extend_from_slice(&ts.to_be_bytes());
    c.extend_from_slice(&old.sign(&signed(new_fp, ts)));
    c
}

/// (fingerprint of the old key, fingerprint of the new key) if the signature holds.
fn check(cert: &[u8]) -> Option<([u8; 32], [u8; 32])> {
    if cert.len() != LEN {
        return None;
    }
    let old = PublicIdentity::from_bytes(&cert[..PUB]).ok()?;
    let new_fp: [u8; 32] = cert[PUB..PUB + 32].try_into().ok()?;
    let ts = u64::from_be_bytes(cert[PUB + 32..PUB + 40].try_into().ok()?);
    old.verify(&signed(&new_fp, ts), &cert[PUB + 40..]).then(|| (old.fingerprint(), new_fp))
}

/// The old keys named in a chain, without checking signatures. Used to find
/// which contact a caller claims to continue.
pub fn old_keys(chain: &[Vec<u8>]) -> Vec<[u8; 32]> {
    chain
        .iter()
        .take(MAX_CHAIN)
        .filter(|c| c.len() == LEN)
        .filter_map(|c| PublicIdentity::from_bytes(&c[..PUB]).ok().map(|p| p.fingerprint()))
        .collect()
}

/// True if the chain leads, by valid signatures and without a gap, from the
/// key `from` to the key `to`.
pub fn links(from: &[u8; 32], chain: &[Vec<u8>], to: &[u8; 32]) -> bool {
    let mut current = *from;
    let mut started = false;
    for cert in chain.iter().take(MAX_CHAIN) {
        let Some((old, new)) = check(cert) else { return false };
        if old != current {
            if started {
                return false;
            }
            continue; // an earlier link, before the key we know
        }
        started = true;
        current = new;
    }
    started && &current == to
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chains_are_followed_and_forgeries_refused() {
        let (a, b, c, thief) = (Identity::generate(), Identity::generate(), Identity::generate(), Identity::generate());
        let fp = |i: &Identity| i.public().fingerprint();
        let ab = make(&a, &fp(&b), 1);
        let bc = make(&b, &fp(&c), 2);
        assert!(links(&fp(&a), &[ab.clone()], &fp(&b)));
        assert!(links(&fp(&a), &[ab.clone(), bc.clone()], &fp(&c)));
        assert!(links(&fp(&b), &[ab.clone(), bc.clone()], &fp(&c))); // contact already knows B
        assert_eq!(old_keys(&[ab.clone(), bc.clone()]), vec![fp(&a), fp(&b)]);

        assert!(!links(&fp(&a), &[ab.clone()], &fp(&c))); // stops short
        assert!(!links(&fp(&a), &[bc.clone()], &fp(&c))); // gap
        assert!(!links(&fp(&a), &[], &fp(&a)));
        // Someone else cannot hand the account to themselves.
        let forged = make(&thief, &fp(&thief), 3);
        assert!(!links(&fp(&a), &[forged], &fp(&thief)));
        let mut tampered = ab.clone();
        tampered[PUB] ^= 1; // point it at another key
        assert!(!links(&fp(&a), &[tampered], &fp(&b)));
        assert!(!links(&fp(&a), &[vec![1, 2, 3]], &fp(&b)));
    }
}
