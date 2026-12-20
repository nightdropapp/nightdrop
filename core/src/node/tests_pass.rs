//! Pairing passes (`docs/design/optional-relay.md` §5): pairing without a relay when the side being
//! dialled admits only its contacts ("restricted discovery"). The fake transport here enforces
//! restriction the way Tor does in effect: a dial reaches a restricted onion only if its
//! authorized-keys directory holds the public half of the key we installed for it.
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::*;
use crate::transport::{client_auth, MemoryNetwork, MemoryTransport};

/// What every fake onion can see of the others: where each keeps its authorized keys, and which
/// ones admit only those.
#[derive(Default)]
struct World {
    auth_dirs: HashMap<String, PathBuf>,
    restricted: HashSet<String>,
}

struct Restricted {
    inner: MemoryTransport,
    world: Arc<Mutex<World>>,
    /// Our installed client secret per peer onion (arti's keystore: one per onion).
    installed: Mutex<HashMap<String, [u8; 32]>>,
}

/// A well-formed `descriptor:x25519:` string standing for the public half of `secret`.
fn public_of(secret: &[u8; 32]) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let mut s = String::from("descriptor:x25519:");
    for b in &Sha256::digest(secret)[..20] {
        let _ = write!(s, "{b:02X}");
    }
    s
}

impl Restricted {
    fn admits(&self, peer: &str) -> bool {
        let world = self.world.lock().unwrap();
        if !world.restricted.contains(peer) {
            return true;
        }
        let Some(secret) = self.installed.lock().unwrap().get(peer).copied() else {
            return false;
        };
        let want = public_of(&secret);
        let Some(dir) = world.auth_dirs.get(peer) else {
            return false;
        };
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| std::fs::read_to_string(e.path()).is_ok_and(|k| k == want))
    }
}

impl Transport for Restricted {
    fn address(&self) -> Address {
        self.inner.address()
    }
    fn is_synchronous(&self) -> bool {
        true
    }
    fn send(&self, peer: &str, frame: &[u8]) -> Result<()> {
        if !self.admits(peer) {
            anyhow::bail!("descriptor not readable: not authorized");
        }
        self.inner.send(peer, frame)
    }
    fn try_recv(&self) -> Option<(Address, Vec<u8>)> {
        self.inner.try_recv()
    }
    fn mint_pass(&self) -> Option<Result<(String, [u8; 32])>> {
        let mut secret = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut secret);
        Some(Ok((public_of(&secret), secret)))
    }
    fn make_client_key(&self, peer_onion: &str) -> Option<Result<(String, [u8; 32])>> {
        let (public, secret) = self.mint_pass()?.ok()?;
        self.installed
            .lock()
            .unwrap()
            .insert(peer_onion.to_string(), secret);
        Some(Ok((public, secret)))
    }
    fn insert_client_key(&self, peer_onion: &str, secret: &[u8; 32]) -> Result<()> {
        self.installed
            .lock()
            .unwrap()
            .insert(peer_onion.to_string(), *secret);
        Ok(())
    }
    fn authorize_client(&self, contact_id: &str, key: &str) -> Result<()> {
        let dir = self.world.lock().unwrap().auth_dirs[&self.inner.address()].clone();
        client_auth::authorize(&dir, contact_id, key)
    }
    fn revoke_client(&self, contact_id: &str) -> Result<()> {
        let dir = self.world.lock().unwrap().auth_dirs[&self.inner.address()].clone();
        client_auth::revoke(&dir, contact_id)
    }
}

struct Setup {
    net: MemoryNetwork,
    world: Arc<Mutex<World>>,
    base: PathBuf,
}

impl Setup {
    fn new(tag: &str) -> Self {
        let base =
            std::env::temp_dir().join(format!("nightdrop-pass-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        Setup {
            net: MemoryNetwork::new(),
            world: Arc::default(),
            base,
        }
    }

    /// A direct-only node at `name`, its onion restricted (as once it has a contact) if asked.
    fn node(&self, name: &str, restricted: bool) -> Node {
        {
            let mut world = self.world.lock().unwrap();
            world
                .auth_dirs
                .insert(name.to_string(), self.base.join(name));
            if restricted {
                world.restricted.insert(name.to_string());
            }
        }
        std::fs::create_dir_all(self.base.join(name)).unwrap();
        let mut n = Node::new(Box::new(Restricted {
            inner: self.net.endpoint(name),
            world: Arc::clone(&self.world),
            installed: Mutex::default(),
        }));
        n.set_relay_list(Vec::new());
        n.set_require_authorization(true);
        n
    }

    fn auth_files(&self, name: &str) -> usize {
        client_auth::authorized_count(&self.base.join(name))
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

/// The QR payload `inviter` would show, as `create_invite` builds it.
fn qr(inviter: &mut Node) -> String {
    let bundle = inviter.publish_bundle();
    let mut payload = crate::api::pair_link(&inviter.address(), &bundle);
    if let Some(ck) = inviter.issue_pass(&bundle.one_time_key) {
        payload.push_str(&format!("&ck={ck}"));
    }
    payload
}

fn join(joiner: &mut Node, payload: &str) -> String {
    let (addr, bundle) = crate::api::parse_invite(payload).unwrap();
    let id = joiner
        .connect_with_invite(&addr, &bundle, crate::api::parse_invite_extras(payload))
        .unwrap();
    joiner.note_awaiting_approval(&id); // as `connect_via_qr` does
    id
}

/// Without this section a direct-only device could pair once and never again: its onion becomes
/// restricted, and a new contact's Hello is refused with nothing to fall back on.
#[test]
fn a_restricted_onion_pairs_a_new_contact_by_qr_with_no_relay() {
    let s = Setup::new("qr");
    let mut alice = s.node("alice", true);
    let mut bob = s.node("bob", true);
    let payload = qr(&mut alice);
    assert!(payload.contains("&ck="), "the QR carries a pass");
    join(&mut bob, &payload);
    alice.pump().unwrap();
    assert_eq!(
        alice.pending_count(),
        1,
        "the Hello got through, as a request"
    );

    // Accept: onion access both ways, and a conversation, with no relay anywhere.
    let bob_id = bob.identity_key();
    let alice_id = alice.identity_key();
    alice.authorize(&bob_id, true).unwrap();
    bob.pump().unwrap();
    bob.send(&alice_id, "hello alice").unwrap();
    alice.pump().unwrap();
    alice.send(&bob_id, "hello bob").unwrap();
    bob.pump().unwrap();
    let texts = |n: &Node, c: &str| -> Vec<String> {
        n.messages(c)
            .into_iter()
            .filter(|m| !m.from_me && !m.system)
            .map(|m| m.text)
            .collect()
    };
    assert_eq!(texts(&alice, &bob_id), vec!["hello alice"]);
    assert_eq!(texts(&bob, &alice_id), vec!["hello bob"]);
    assert!(
        bob.chats[&alice_id].own_key_pending.is_none(),
        "the joiner now presents its own key, not the invite's pass"
    );
}

#[test]
fn without_the_pass_the_hello_is_refused() {
    let s = Setup::new("nopass");
    let mut alice = s.node("alice", true);
    let mut bob = s.node("bob", false);
    let payload = qr(&mut alice);
    let stripped = payload.split("&ck=").next().unwrap().to_string();
    join(&mut bob, &stripped);
    alice.pump().unwrap();
    assert_eq!(
        alice.pending_count(),
        0,
        "a restricted onion turns a stranger away"
    );
    assert_eq!(bob.pending_control.len(), 1, "held for a retry, not lost");
}

#[test]
fn a_pass_is_single_use_and_lapses_after_a_day() {
    let s = Setup::new("single");
    let mut alice = s.node("alice", true);
    let mut bob = s.node("bob", false);
    let payload = qr(&mut alice);
    assert_eq!(
        s.auth_files("alice"),
        1,
        "the pass is authorized while the QR is up"
    );
    join(&mut bob, &payload);
    alice.pump().unwrap();
    assert_eq!(s.auth_files("alice"), 0, "spent by the Hello that used it");

    // A second scan of the same QR (a screenshot posted online) knocks on a locked door.
    let mut carol = s.node("carol", false);
    join(&mut carol, &payload);
    alice.pump().unwrap();
    assert_eq!(alice.pending_count(), 1, "only Bob's request");

    // An unused one lapses.
    qr(&mut alice);
    assert_eq!(s.auth_files("alice"), 1);
    alice.expire_passes(crate::api::now_secs() + PASS_TTL_SECS + 1);
    assert_eq!(s.auth_files("alice"), 0);
}

#[test]
fn a_declined_request_gets_no_access_either_way() {
    let s = Setup::new("decline");
    let mut alice = s.node("alice", true);
    let mut bob = s.node("bob", true);
    let payload = qr(&mut alice);
    join(&mut bob, &payload);
    alice.pump().unwrap();
    let bob_id = bob.identity_key();
    assert_eq!(
        s.auth_files("alice"),
        0,
        "nothing of Bob's authorized while pending"
    );

    alice.authorize(&bob_id, false).unwrap();
    assert_eq!(s.auth_files("alice"), 0, "and nothing after a decline");
    let alice_id = alice.identity_key();
    bob.send(&alice_id, "anyone there?").unwrap_or_default();
    alice.pump().unwrap();
    assert!(!alice.chats.contains_key(&bob_id));
}

#[test]
fn passes_and_waiting_keys_survive_a_restart() {
    let s = Setup::new("restart");
    let mut alice = s.node("alice", true);
    let mut bob = s.node("bob", true);
    let payload = qr(&mut alice);
    join(&mut bob, &payload);
    alice.pump().unwrap();
    qr(&mut alice); // a second invite, still unused
    let key = [5u8; 32];
    let state = alice.export(&key);
    drop(alice);
    let mut alice = Node::restore(
        &state,
        Box::new(Restricted {
            inner: s.net.endpoint("alice"),
            world: Arc::clone(&s.world),
            installed: Mutex::default(),
        }),
        &key,
    )
    .unwrap();
    assert_eq!(
        alice.passes.len(),
        1,
        "the unused pass is remembered, so it can still lapse"
    );
    let bob_id = bob.identity_key();
    assert!(alice.chats[&bob_id].peer_key_pending.is_some());
    assert!(alice.chats[&bob_id].pass_pending.is_some());
    alice.authorize(&bob_id, true).unwrap();
    bob.pump().unwrap();
    let alice_id = alice.identity_key();
    assert!(
        bob.chats[&alice_id]
            .history
            .iter()
            .any(|m| m.kind == "approved"),
        "the approval reaches Bob through his reply pass"
    );
}

#[test]
fn a_short_code_response_carries_a_pass_too() {
    let s = Setup::new("short");
    let mut alice = s.node("alice", true);
    // Short codes meet on a relay (direct only has none, §5), so Alice keeps Night Drop here.
    alice.set_relay_list(vec![RelayEntry::NightDrop]);
    alice.set_relay(crate::relay_client::RelayClient::new(
        "127.0.0.1:9".to_string(),
    ));
    alice
        .stage_short_code_invite("slot", "secret words", Duration::from_secs(600))
        .unwrap();
    let payload = alice.pending_invites[0].payload.clone();
    assert!(crate::api::parse_invite_extras(&payload).pass.is_some());
}

/// Alice and Bob paired by QR and accepted, both onions restricted.
fn paired(s: &Setup) -> (Node, Node) {
    let mut alice = s.node("alice", true);
    let mut bob = s.node("bob", true);
    join(&mut bob, &qr(&mut alice));
    alice.pump().unwrap();
    let bob_id = bob.identity_key();
    alice.authorize(&bob_id, true).unwrap();
    bob.pump().unwrap();
    alice.pump().unwrap();
    bob.pump().unwrap();
    (alice, bob)
}

fn reaches(from: &mut Node, to: &mut Node, text: &str) -> bool {
    let (to_id, from_id) = (to.identity_key(), from.identity_key());
    let _ = from.send(&to_id, text);
    let _ = to.pump();
    to.messages(&from_id).iter().any(|m| m.text == text)
}

/// A QR join that goes no further than the key request (lost, or forged) must not cost the contact
/// it names their access to our onion, nor us ours to theirs.
#[test]
fn an_unfinished_qr_join_leaves_an_existing_contact_alone() {
    let s = Setup::new("rejoin");
    let (mut alice, mut bob) = paired(&s);
    assert!(reaches(&mut alice, &mut bob, "before"));
    let bundle = alice.publish_bundle();
    let _ = bob.pq_key_request("alice", &bundle, Some(&[9u8; 32]), "hash");
    assert!(reaches(&mut alice, &mut bob, "they still reach us"));
    bob.cancel_pq_key_request(&bundle.one_time_key);
    assert!(reaches(&mut bob, &mut alice, "we still reach them"));
    // Deleting the chat takes every slot with it.
    let alice_id = alice.identity_key();
    bob.delete_chat(&alice_id).unwrap();
    assert_eq!(s.auth_files("bob"), 0);
}

/// Someone holding an invite cannot swap the key we use for another contact's onion.
#[test]
fn an_invite_or_key_request_naming_a_contacts_onion_keeps_our_key_for_it() {
    let s = Setup::new("hijack");
    let (mut alice, mut bob) = paired(&s);
    let bundle = alice.publish_bundle();
    let junk = crate::node::encode_secret(&[9u8; 32]);
    alice.answer_pq_key_request("mallory", "bob", &bundle.one_time_key, Some(&junk));
    assert!(reaches(&mut alice, &mut bob, "after a hostile request"));
    let mut mallory = s.node("mallory", false);
    let forged = mallory.publish_bundle();
    let _ = bob.pq_key_request("alice", &forged, Some(&[9u8; 32]), "hash");
    assert!(reaches(&mut bob, &mut alice, "after a forged QR"));
}

/// A contact last seen on 0.1 who has since updated shows a new QR: the request must go out.
#[test]
fn a_key_request_is_not_held_for_an_outdated_contact() {
    let s = Setup::new("outdated");
    let (mut alice, mut bob) = paired(&s);
    let alice_id = alice.identity_key();
    bob.note_legacy_frame(&alice_id);
    let bundle = alice.publish_bundle();
    let hash = crate::pqkem::key_hash(bundle.pq_key.as_ref().unwrap()).unwrap();
    let request = bob.pq_key_request("alice", &bundle, None, &hash);
    bob.send_pq_key_request("alice", &alice_id, &request)
        .unwrap();
    alice.pump().unwrap();
    bob.pump().unwrap();
    assert_eq!(bob.take_pq_key(&bundle.one_time_key), bundle.pq_key);
}

/// A junk answer that arrives first must not end the join.
#[test]
fn a_wrong_key_does_not_displace_the_right_one() {
    let s = Setup::new("junk");
    let mut alice = s.node("alice", false);
    let mut bob = s.node("bob", false);
    let bundle = alice.publish_bundle();
    let pq = bundle.pq_key.clone().unwrap();
    let hash = crate::pqkem::key_hash(&pq).unwrap();
    let _ = bob.pq_key_request("alice", &bundle, None, &hash);
    let otk = &bundle.one_time_key;
    bob.receive_pq_key(otk, "junk".into());
    assert_eq!(bob.take_pq_key(otk), None);
    assert!(bob.pq_key_mismatched(otk));
    bob.receive_pq_key(otk, pq.clone());
    assert_eq!(bob.take_pq_key(otk), Some(pq));
}

#[test]
fn a_pq_seed_is_not_printed() {
    let seed = crate::storage::PersistedPqPrekey {
        one_time_key: "otk".into(),
        seed: "VERYSECRETSEED".into(),
    };
    assert!(!format!("{seed:?}").contains("VERYSECRETSEED"));
}

/// Let both sides poll until held frames, approvals and receipts have crossed.
fn settle(a: &mut Node, b: &mut Node) {
    for _ in 0..6 {
        let _ = a.pump();
        let _ = a.flush_held();
        let _ = b.pump();
        let _ = b.flush_held();
    }
}

fn delivery_of(node: &Node, contact: &str, text: &str) -> String {
    let found = node.messages(contact).into_iter().find(|m| m.text == text);
    found.map(|m| m.delivery).unwrap_or_default()
}

fn copies_of(node: &Node, contact: &str, text: &str) -> usize {
    node.messages(contact)
        .iter()
        .filter(|m| m.text == text)
        .count()
}

/// A message not yet delivered when a chat is paired again is sealed for the old session: it must
/// be sealed again, or the other side drops it and the sender waits for ever (S25/S10, 2026-12-20).
#[test]
fn the_inviters_undelivered_message_survives_a_re_pair() {
    let s = Setup::new("repair-inviter");
    let (mut alice, mut bob) = paired(&s);
    let (alice_id, bob_id) = (alice.identity_key(), bob.identity_key());
    s.net.disconnect("bob");
    alice.send(&bob_id, "in flight").unwrap();
    s.net.reconnect("bob");
    join(&mut bob, &qr(&mut alice));
    settle(&mut alice, &mut bob);
    assert_eq!(copies_of(&bob, &alice_id, "in flight"), 1);
    assert_eq!(delivery_of(&alice, &bob_id, "in flight"), "delivered");
}

#[test]
fn the_joiners_undelivered_message_survives_a_re_pair() {
    let s = Setup::new("repair-joiner");
    let (mut alice, mut bob) = paired(&s);
    let (alice_id, bob_id) = (alice.identity_key(), bob.identity_key());
    s.net.disconnect("alice");
    bob.send(&alice_id, "in flight").unwrap();
    s.net.reconnect("alice");
    join(&mut bob, &qr(&mut alice));
    settle(&mut alice, &mut bob);
    assert_eq!(copies_of(&alice, &bob_id, "in flight"), 1);
    assert_eq!(delivery_of(&bob, &alice_id, "in flight"), "delivered");
}
