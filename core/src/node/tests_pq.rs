//! The hybrid post-quantum session start, end to end through [`Node`] (`crypto::open_outbound`,
//! `docs/design/post-quantum.md` Option B).
use super::*;
use crate::storage;
use crate::transport::MemoryNetwork;

/// Pair `bob` to `alice` from the link `alice` shows, after `alice` restarts from `state`. Returns
/// whether Alice got the request, and both nodes.
fn pair_across_restart(
    tweak: impl FnOnce(&mut storage::PersistedState),
) -> (bool, Node, Node, String) {
    let key: storage::StoreKey = [3u8; 32];
    let net = MemoryNetwork::new();
    let mut alice = Node::new(Box::new(net.endpoint("alice")));
    alice.set_require_authorization(true);
    let mut bob = Node::new(Box::new(net.endpoint("bob")));
    let link = crate::api::pair_link("alice", &alice.publish_bundle());
    assert!(
        link.contains("&pq="),
        "the invite carries an ML-KEM key: {link}"
    );

    let mut state = alice.export(&key);
    tweak(&mut state);
    drop(alice);
    let mut alice = Node::restore(&state, Box::new(net.endpoint("alice")), &key).unwrap();
    alice.set_require_authorization(true);

    let (addr, bundle) = crate::api::parse_invite(&link).unwrap();
    let alice_id = bob
        .connect_with_invite(&addr, &bundle, crate::api::parse_invite_extras(&link))
        .unwrap();
    let _ = alice.pump();
    let got_request = alice.pending_count() == 1;
    (got_request, alice, bob, alice_id)
}

#[test]
fn an_invite_pairs_over_a_hybrid_session_across_an_inviter_restart() {
    let (got_request, mut alice, mut bob, alice_id) = pair_across_restart(|_| {});
    assert!(got_request, "the Hello was accepted after the restart");
    let bob_id = bob.identity_key();
    alice.authorize(&bob_id, true).unwrap();
    bob.pump().unwrap();
    alice.send(&bob_id, "quantum-safe hello").unwrap();
    bob.pump().unwrap();
    assert!(bob
        .messages(&alice_id)
        .iter()
        .any(|m| m.text == "quantum-safe hello"));
    bob.send(&alice_id, "and back").unwrap();
    alice.pump().unwrap();
    assert!(alice.messages(&bob_id).iter().any(|m| m.text == "and back"));
}

/// Proves the session really is hybrid: without the inviter's ML-KEM seed, the Hello cannot be
/// opened at all — nothing is shown, and no classical fallback silently takes over.
#[test]
fn without_the_ml_kem_seed_the_hello_is_refused() {
    let (got_request, alice, _, _) = pair_across_restart(|s| {
        assert_eq!(s.pq_prekeys.len(), 1, "the seed is in the sealed state");
        s.pq_prekeys.clear();
    });
    assert!(!got_request);
    assert!(alice.contacts().is_empty());
}

/// A session built from hybrid root material survives the state file on both ends — including the
/// inviter's before it has ever replied (vodozemac's inactive sending chain) — and keeps ratcheting.
#[test]
fn a_hybrid_session_survives_a_restart_on_both_sides() {
    let key: storage::StoreKey = [4u8; 32];
    let (got_request, alice, bob, alice_id) = pair_across_restart(|_| {});
    assert!(got_request);
    let bob_id = bob.identity_key();
    // Restart both (on a fresh network) before Alice has sent anything on her side of the session.
    let (alice_state, bob_state) = (alice.export(&key), bob.export(&key));
    drop((alice, bob));
    let net = MemoryNetwork::new();
    let mut alice = Node::restore(&alice_state, Box::new(net.endpoint("alice")), &key).unwrap();
    let mut bob = Node::restore(&bob_state, Box::new(net.endpoint("bob")), &key).unwrap();
    alice.authorize(&bob_id, true).unwrap();
    bob.pump().unwrap();
    alice.send(&bob_id, "after restart").unwrap();
    bob.pump().unwrap();
    assert!(bob
        .messages(&alice_id)
        .iter()
        .any(|m| m.text == "after restart"));
    bob.send(&alice_id, "both ways").unwrap();
    alice.pump().unwrap();
    assert!(alice
        .messages(&bob_id)
        .iter()
        .any(|m| m.text == "both ways"));
}
