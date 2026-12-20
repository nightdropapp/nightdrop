//! End-to-end encryption (`ARCHITECTURE.md` §2): X3DH-style initial agreement plus the
//! Signal Double Ratchet, via vodozemac's Olm [`Session`]. Only sender and receiver can
//! read messages; each message advances the ratchet (forward secrecy + post-compromise
//! security).
//!
//! A session is opened once, after authorization (QR bundle §5a, or a successful PAKE
//! §5b). The first ciphertext is a `PreKey` message that lets the recipient derive the
//! matching session; subsequent messages are `Normal`.
//!
//! **Hybrid post-quantum start** (`docs/design/post-quantum.md`, Option B). When the bundle carries
//! an ML-KEM-768 key, the joiner encapsulates to it and the session's root key is derived from
//! Olm's triple Diffie-Hellman **and** the ML-KEM secret ([`hybrid_root`]); the ciphertext rides
//! in the `Hello` beside the pre-key message. vodozemac's Double Ratchet then runs unchanged from
//! that root. Every later key descends from the root, so a passive recorder who one day breaks
//! X25519 still cannot read the session. A bundle without the key (a build that predates it)
//! starts a classical Olm session exactly as before.

use anyhow::Context as _;
use sha2::Digest as _;
use vodozemac::olm::{OlmMessage, PreKeyMessage, Session, SessionConfig, SessionKeys};
use vodozemac::{Curve25519PublicKey, Curve25519SecretKey};
use zeroize::Zeroizing;

use crate::identity::{LocalIdentity, PreKeyBundle};
use crate::Result;

/// An outbound session and, for a hybrid start, the ML-KEM ciphertext (base64url) the peer needs
/// to derive it — sent as the `Hello`'s `pq` field.
pub struct SessionStart {
    pub session: Session,
    pub pq: Option<String>,
}

/// Open an **outbound** session to a peer from their pre-key bundle. Use this on the
/// side that initiated contact (scanned the QR, or completed the PAKE as the joiner).
pub fn open_outbound(local: &LocalIdentity, bundle: &PreKeyBundle) -> Result<SessionStart> {
    let identity_key =
        Curve25519PublicKey::from_base64(&bundle.identity_key).context("bundle identity key")?;
    let one_time_key =
        Curve25519PublicKey::from_base64(&bundle.one_time_key).context("bundle one-time key")?;
    let Some(pq_key) = &bundle.pq_key else {
        // Fails if the bundle's keys are not contributory (low-order points): a key no honest
        // client generates, which would give an insecure shared secret (vodozemac >= 0.10).
        let session = local
            .account()
            .create_outbound_session(SessionConfig::version_2(), identity_key, one_time_key)
            .context("create outbound session")?;
        return Ok(SessionStart { session, pq: None });
    };
    let kem_public = b64url_decode(pq_key).context("bundle ML-KEM key")?;
    let (ciphertext, kem_secret) = crate::pqkem::encapsulate(&kem_public)?;
    let kem_secret = Zeroizing::new(kem_secret);
    let base_key = Curve25519SecretKey::new();
    // Olm's 3DH, in Olm's order (vodozemac `Shared3DHSecret`), each leg refused if not contributory.
    let dh = triple_dh([
        (local.account().curve25519_secret_key(), &one_time_key),
        (&base_key, &identity_key),
        (&base_key, &one_time_key),
    ])?;
    let session_keys = SessionKeys {
        identity_key: local.curve25519(),
        base_key: Curve25519PublicKey::from(&base_key),
        one_time_key,
    };
    let (root, chain) = hybrid_root(
        &dh,
        &kem_secret,
        &session_keys,
        &identity_key,
        &kem_public,
        &ciphertext,
    );
    // The first ratchet key is fresh, as in Olm: it is advertised in the message, never derived.
    let mut ratchet = Zeroizing::new([0u8; 32]);
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, ratchet.as_mut());
    let session = Session::from_root_key_material(
        SessionConfig::version_2(),
        session_keys,
        &root,
        &chain,
        &ratchet,
    );
    Ok(SessionStart {
        session,
        pq: Some(b64url(&ciphertext)),
    })
}

/// Concatenate three X25519 shared secrets (96 bytes), refusing any non-contributory leg.
fn triple_dh(
    legs: [(&Curve25519SecretKey, &Curve25519PublicKey); 3],
) -> Result<Zeroizing<[u8; 96]>> {
    let mut out = Zeroizing::new([0u8; 96]);
    for (i, (secret, public)) in legs.into_iter().enumerate() {
        let shared = secret
            .diffie_hellman(public)
            .ok_or_else(|| anyhow::anyhow!("a handshake key is not contributory"))?;
        out[i * 32..(i + 1) * 32].copy_from_slice(shared.as_bytes());
    }
    Ok(out)
}

/// The hybrid session root: HKDF-SHA256 over Olm's 3DH secret **and** the ML-KEM secret, so the
/// result is secret unless both X25519 and ML-KEM are broken. The info string binds the whole
/// transcript (both identities, the base and one-time keys, the ML-KEM key and ciphertext), so a
/// ciphertext or key swapped in transit derives an unrelated root and the first message fails.
/// Returns `(root key, first chain key)`, the split Olm's own `OLM_ROOT` expansion makes.
fn hybrid_root(
    dh: &[u8; 96],
    kem_secret: &[u8; 32],
    keys: &SessionKeys,
    responder_identity: &Curve25519PublicKey,
    kem_public: &[u8],
    kem_ciphertext: &[u8],
) -> (Zeroizing<[u8; 32]>, Zeroizing<[u8; 32]>) {
    let mut ikm = Zeroizing::new([0u8; 128]);
    ikm[..96].copy_from_slice(dh);
    ikm[96..].copy_from_slice(kem_secret);
    let mut transcript = sha2::Sha256::new();
    for part in [
        keys.identity_key.as_bytes().as_slice(),
        responder_identity.as_bytes(),
        keys.base_key.as_bytes(),
        keys.one_time_key.as_bytes(),
        kem_public,
        kem_ciphertext,
    ] {
        transcript.update((part.len() as u32).to_be_bytes());
        transcript.update(part);
    }
    let mut info = b"nightdrop/pqxdh/v1/root".to_vec();
    info.extend_from_slice(&transcript.finalize());
    let hk = hkdf::Hkdf::<sha2::Sha256>::new(Some(b"nightdrop/pqxdh/v1"), ikm.as_slice());
    let mut okm = Zeroizing::new([0u8; 64]);
    hk.expand(&info, okm.as_mut())
        .expect("64 bytes is a valid HKDF-SHA256 output length");
    let mut root = Zeroizing::new([0u8; 32]);
    let mut chain = Zeroizing::new([0u8; 32]);
    root.copy_from_slice(&okm[..32]);
    chain.copy_from_slice(&okm[32..]);
    (root, chain)
}

fn b64url(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn b64url_decode(s: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s)?)
}

/// The result of accepting a peer's first (pre-key) message: the established session and
/// the decrypted first plaintext.
pub struct Accepted {
    pub session: Session,
    pub first_plaintext: Vec<u8>,
}

/// Accept an **inbound** session from a peer's first message. `their_identity_key` is the
/// sender's long-term Curve25519 key (base64), authenticated by the handshake. Consumes
/// the matching one-time key, so it can succeed only once per pre-key. `pq` is the `Hello`'s
/// ML-KEM ciphertext: present for a hybrid start, absent from a build that predates it.
pub fn accept_inbound(
    local: &mut LocalIdentity,
    their_identity_key: &str,
    first_message: &OlmMessage,
    pq: Option<&str>,
) -> Result<Accepted> {
    let their_key =
        Curve25519PublicKey::from_base64(their_identity_key).context("peer identity key")?;
    let pre_key = match first_message {
        OlmMessage::PreKey(m) => m,
        OlmMessage::Normal(_) => {
            anyhow::bail!("first message must be a pre-key message to open a session")
        }
    };
    let one_time_key = pre_key.one_time_key().to_base64();
    if let Some(pq) = pq {
        return accept_hybrid(local, their_key, pre_key, first_message, pq);
    }
    // Every Night Drop build opens sessions as version 2 (`open_outbound`), and vodozemac no
    // longer infers it, so it is stated here; a version-1 peer is not one of ours.
    let result = local
        .account_mut()
        .create_inbound_session(SessionConfig::version_2(), their_key, pre_key)
        .context("create inbound session")?;
    // A classical start on a one-time key we paired with an ML-KEM key: a joiner on a build that
    // predates the hybrid start. Accepted for compatibility (an honest current joiner always uses
    // the key it was given, and a passive recorder cannot strip it from a Hello: see
    // `accept_hybrid`); the unused seed goes with the spent one-time key.
    if local.pq_seed(&one_time_key).is_some() {
        crate::diag!("pair: classical session start from an older build (no post-quantum key)");
        local.forget_pq_seed(&one_time_key);
    }
    Ok(Accepted {
        session: result.session,
        first_plaintext: result.plaintext,
    })
}

/// The responder half of [`open_outbound`]'s hybrid start. Mirrors vodozemac's
/// `create_inbound_session`: derive, decrypt the first message to prove the keys, and only then
/// spend the one-time key, so a forged Hello cannot burn a key an honest joiner holds.
fn accept_hybrid(
    local: &mut LocalIdentity,
    their_key: Curve25519PublicKey,
    pre_key: &PreKeyMessage,
    first_message: &OlmMessage,
    pq: &str,
) -> Result<Accepted> {
    if their_key != pre_key.identity_key() {
        anyhow::bail!("the first message names a different identity key");
    }
    let one_time_key = pre_key.one_time_key();
    let otk = one_time_key.to_base64();
    let seed = local
        .pq_seed(&otk)
        .ok_or_else(|| anyhow::anyhow!("no post-quantum key for this one-time key"))?;
    let ciphertext = b64url_decode(pq).context("Hello ML-KEM ciphertext")?;
    let kem_secret = Zeroizing::new(crate::pqkem::decapsulate_with_seed(seed, &ciphertext)?);
    let kem_public = b64url_decode(&crate::pqkem::public_from_seed(seed))?;
    let account = local.account();
    let otk_secret = account
        .find_one_time_key(&one_time_key)
        .ok_or_else(|| anyhow::anyhow!("unknown or spent one-time key"))?;
    let base_key = pre_key.base_key();
    // The same three legs as the sender's, from this side (vodozemac `RemoteShared3DHSecret`).
    let dh = triple_dh([
        (otk_secret, &their_key),
        (account.curve25519_secret_key(), &base_key),
        (otk_secret, &base_key),
    ])?;
    let session_keys = pre_key.session_keys();
    let (root, chain) = hybrid_root(
        &dh,
        &kem_secret,
        &session_keys,
        &account.curve25519_key(),
        &kem_public,
        &ciphertext,
    );
    let mut session = Session::from_root_key_material_inbound(
        SessionConfig::version_2(),
        session_keys,
        &root,
        &chain,
        pre_key.message().ratchet_key(),
    );
    // A Hello whose `pq` was stripped, swapped or forged derives another root: this fails, and the
    // one-time key stays for the honest joiner.
    let first_plaintext = session
        .decrypt(first_message)
        .context("hybrid session start: the first message does not decrypt")?;
    local.account_mut().remove_one_time_key(one_time_key);
    local.forget_pq_seed(&otk);
    Ok(Accepted {
        session,
        first_plaintext,
    })
}

/// Encrypt one message on an established session (advances the ratchet). Fails only if the
/// peer's ratchet key is not contributory (a low-order point): no honest client sends one, so the
/// session is unusable and nothing must be sent on it.
pub fn encrypt(session: &mut Session, plaintext: &[u8]) -> Result<OlmMessage> {
    session
        .encrypt(plaintext)
        .context("encrypt: the peer's ratchet key is unusable")
}

/// Decrypt one message on an established session (advances the ratchet).
pub fn decrypt(session: &mut Session, message: &OlmMessage) -> Result<Vec<u8>> {
    session.decrypt(message).context("decrypt")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Alice opens toward `bundle`, Bob accepts; then both directions ratchet a few rounds.
    fn handshake_and_ratchet(
        alice: &LocalIdentity,
        bob: &mut LocalIdentity,
        bundle: &PreKeyBundle,
    ) {
        let out = open_outbound(alice, bundle).unwrap();
        assert_eq!(out.pq.is_some(), bundle.pq_key.is_some());
        let mut alice_session = out.session;
        let first = encrypt(&mut alice_session, b"hi bob").unwrap();

        let alice_identity = alice.curve25519().to_base64();
        let accepted = accept_inbound(bob, &alice_identity, &first, out.pq.as_deref()).unwrap();
        let mut bob_session = accepted.session;
        assert_eq!(accepted.first_plaintext, b"hi bob");
        assert_eq!(alice_session.session_id(), bob_session.session_id());

        let reply = encrypt(&mut bob_session, b"hi alice").unwrap();
        assert_eq!(decrypt(&mut alice_session, &reply).unwrap(), b"hi alice");
        for i in 0..5 {
            let a = format!("from alice #{i}");
            let m = encrypt(&mut alice_session, a.as_bytes()).unwrap();
            assert_eq!(decrypt(&mut bob_session, &m).unwrap(), a.as_bytes());
            let b = format!("from bob #{i}");
            let m = encrypt(&mut bob_session, b.as_bytes()).unwrap();
            assert_eq!(decrypt(&mut alice_session, &m).unwrap(), b.as_bytes());
        }
    }

    #[test]
    fn hybrid_1to1_handshake_and_bidirectional_ratchet() {
        let alice = LocalIdentity::generate();
        let mut bob = LocalIdentity::generate();
        let bundle = bob.publish_prekey_bundle();
        assert!(
            bundle.pq_key.is_some(),
            "every bundle carries an ML-KEM key"
        );
        handshake_and_ratchet(&alice, &mut bob, &bundle);
        assert!(
            bob.pq_seed(&bundle.one_time_key).is_none(),
            "the seed is spent with the key"
        );
    }

    /// An inviter on a build that predates the hybrid start publishes no ML-KEM key: the classical
    /// Olm session still opens. So does an old joiner ignoring the key a new inviter published.
    #[test]
    fn a_bundle_without_an_ml_kem_key_still_pairs_classically() {
        let alice = LocalIdentity::generate();
        let mut bob = LocalIdentity::generate();
        let classical = PreKeyBundle {
            pq_key: None,
            ..bob.publish_prekey_bundle()
        };
        handshake_and_ratchet(&alice, &mut bob, &classical);
        assert!(
            bob.pq_seed(&classical.one_time_key).is_none(),
            "the unused seed is dropped"
        );
    }

    /// The `pq` ciphertext stripped, swapped or corrupted in transit derives another root: the
    /// Hello is refused, and the one-time key (and its seed) stay for the honest joiner.
    #[test]
    fn a_tampered_or_stripped_ciphertext_is_refused_without_spending_the_key() {
        let alice = LocalIdentity::generate();
        let mut bob = LocalIdentity::generate();
        let bundle = bob.publish_prekey_bundle();
        let alice_identity = alice.curve25519().to_base64();
        let out = open_outbound(&alice, &bundle).unwrap();
        let mut session = out.session;
        let first = encrypt(&mut session, b"hi").unwrap();
        let pq = out.pq.unwrap();

        // Stripped: the classical path derives a different root.
        assert!(accept_inbound(&mut bob, &alice_identity, &first, None).is_err());
        // Swapped for a ciphertext to the same key that Alice did not make.
        let (other, _) =
            crate::pqkem::encapsulate(&b64url_decode(bundle.pq_key.as_deref().unwrap()).unwrap())
                .unwrap();
        assert!(accept_inbound(&mut bob, &alice_identity, &first, Some(&b64url(&other))).is_err());
        // Malformed.
        assert!(accept_inbound(&mut bob, &alice_identity, &first, Some("AAAA")).is_err());
        assert!(accept_inbound(&mut bob, &alice_identity, &first, Some("not base64!")).is_err());
        // Claiming another identity.
        let mallory = LocalIdentity::generate().curve25519().to_base64();
        assert!(accept_inbound(&mut bob, &mallory, &first, Some(&pq)).is_err());

        assert!(
            bob.pq_seed(&bundle.one_time_key).is_some(),
            "nothing was spent"
        );
        let accepted = accept_inbound(&mut bob, &alice_identity, &first, Some(&pq)).unwrap();
        assert_eq!(accepted.first_plaintext, b"hi");
    }

    #[test]
    fn a_one_time_key_cannot_be_reused() {
        for hybrid in [true, false] {
            let alice = LocalIdentity::generate();
            let mut bob = LocalIdentity::generate();
            let mut bundle = bob.publish_prekey_bundle();
            if !hybrid {
                bundle.pq_key = None;
            }
            let alice_identity = alice.curve25519().to_base64();

            let out = open_outbound(&alice, &bundle).unwrap();
            let mut s = out.session;
            let first = encrypt(&mut s, b"once").unwrap();
            assert!(accept_inbound(&mut bob, &alice_identity, &first, out.pq.as_deref()).is_ok());

            // Replaying against the same consumed one-time key must fail.
            let out2 = open_outbound(&alice, &bundle).unwrap();
            let mut s2 = out2.session;
            let replay = encrypt(&mut s2, b"again").unwrap();
            assert!(
                accept_inbound(&mut bob, &alice_identity, &replay, out2.pq.as_deref()).is_err(),
                "hybrid: {hybrid}"
            );
        }
    }

    /// The seeds travel with the account through the state file: an invite published before a
    /// restart is still answered after it.
    #[test]
    fn a_restored_identity_still_accepts_a_hybrid_start() {
        let alice = LocalIdentity::generate();
        let mut bob = LocalIdentity::generate();
        let bundle = bob.publish_prekey_bundle();
        let seeds = bob.pq_prekeys().to_vec();
        let pickle = bob.account().pickle();
        let mut restored =
            LocalIdentity::from_account(vodozemac::olm::Account::from_pickle(pickle));
        restored.restore_pq_prekeys(seeds);
        handshake_and_ratchet(&alice, &mut restored, &bundle);
    }

    /// Seeds are dropped with the one-time keys the account discards past its cap, so they never
    /// outnumber them.
    #[test]
    fn seeds_are_pruned_with_discarded_one_time_keys() {
        let mut bob = LocalIdentity::generate();
        let first = bob.publish_prekey_bundle();
        let second = bob.publish_prekey_bundle();
        // vodozemac holds 100 × its public cap of one-time key secrets before discarding the oldest.
        let store = 100 * bob.account().max_number_of_one_time_keys();
        for _ in 0..store - 1 {
            bob.publish_prekey_bundle();
        }
        let otk = |b: &PreKeyBundle| Curve25519PublicKey::from_base64(&b.one_time_key).unwrap();
        assert!(
            bob.account().find_one_time_key(&otk(&first)).is_none(),
            "discarded by Olm"
        );
        assert!(
            bob.pq_seed(&first.one_time_key).is_none(),
            "and its seed with it"
        );
        assert!(bob.account().find_one_time_key(&otk(&second)).is_some());
        assert!(bob.pq_seed(&second.one_time_key).is_some());
        assert_eq!(bob.pq_prekeys().len(), store);
    }

    /// vodozemac >= 0.10 refuses keys without contributory behaviour (low-order points), which
    /// would give a shared secret an attacker can predict. A bundle carrying one must not open a
    /// session, on either path. (The all-zero point is the simplest low-order point.)
    #[test]
    fn a_bundle_with_a_low_order_key_is_refused() {
        let alice = LocalIdentity::generate();
        let mut bob = LocalIdentity::generate();
        let zero = Curve25519PublicKey::from_bytes([0u8; 32]).to_base64();
        for hybrid in [true, false] {
            let mut good = bob.publish_prekey_bundle();
            if !hybrid {
                good.pq_key = None;
            }
            let bad_identity = PreKeyBundle {
                identity_key: zero.clone(),
                ..good.clone()
            };
            assert!(open_outbound(&alice, &bad_identity).is_err());
            let bad_one_time = PreKeyBundle {
                one_time_key: zero.clone(),
                ..good.clone()
            };
            assert!(open_outbound(&alice, &bad_one_time).is_err());
            assert!(
                open_outbound(&alice, &good).is_ok(),
                "an honest bundle still works"
            );
        }
    }

    #[test]
    fn a_malformed_ml_kem_key_is_refused_before_anything_is_sent() {
        let alice = LocalIdentity::generate();
        let mut bob = LocalIdentity::generate();
        let good = bob.publish_prekey_bundle();
        for bad in ["", "AAAA", "not base64!"] {
            let bundle = PreKeyBundle {
                pq_key: Some(bad.to_string()),
                ..good.clone()
            };
            assert!(open_outbound(&alice, &bundle).is_err(), "{bad:?}");
        }
    }

    /// Both inputs feed the root: change either and the root changes.
    #[test]
    fn the_hybrid_root_depends_on_both_secrets_and_the_transcript() {
        let k = |b| Curve25519PublicKey::from_bytes([b; 32]);
        let keys = SessionKeys {
            identity_key: k(1),
            base_key: k(2),
            one_time_key: k(3),
        };
        let base = hybrid_root(&[5; 96], &[6; 32], &keys, &k(4), b"pk", b"ct");
        let again = hybrid_root(&[5; 96], &[6; 32], &keys, &k(4), b"pk", b"ct");
        assert_eq!(*base.0, *again.0);
        assert_eq!(*base.1, *again.1);
        assert_ne!(*base.0, *base.1, "root and chain are distinct");
        for other in [
            hybrid_root(&[7; 96], &[6; 32], &keys, &k(4), b"pk", b"ct"),
            hybrid_root(&[5; 96], &[7; 32], &keys, &k(4), b"pk", b"ct"),
            hybrid_root(&[5; 96], &[6; 32], &keys, &k(9), b"pk", b"ct"),
            hybrid_root(&[5; 96], &[6; 32], &keys, &k(4), b"pk2", b"ct"),
            hybrid_root(&[5; 96], &[6; 32], &keys, &k(4), b"pk", b"ct2"),
        ] {
            assert_ne!(*base.0, *other.0);
        }
    }
}
