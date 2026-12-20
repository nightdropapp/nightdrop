//! Pluggable anonymity transport (`ARCHITECTURE.md` §6). Tor (`arti`, embedded — works
//! on iOS without a daemon) is the intended default; this trait leaves room for
//! I2P/Snowflake/etc. and, crucially, an in-memory implementation for tests.
//!
//! The trait is deliberately small and **synchronous/poll-based** so the security core
//! stays sync and testable. A networked implementation (e.g. Tor) runs its own async I/O
//! on a background thread and bridges to this interface via channels — async stays
//! isolated to the transport, never leaking into the ratchet/session logic.

use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use crate::Result;

pub mod client_auth;
pub(crate) mod inbound;
pub mod lan;
pub mod nearby;
pub mod tcp;

#[cfg(feature = "tor")]
pub mod tor;

// Note: the trait is `Send + Sync` so a `Node`/`NightdropCore` holding a boxed transport can
// cross the flutter_rust_bridge opaque boundary (which requires `Sync`).

/// A peer address. For Tor this is a `.onion`; for the in-memory transport it is an
/// arbitrary unique string.
pub type Address = String;

/// What a streamed onion fetch needs to know.
///
/// A struct rather than six positional arguments: `(onion, 80, path, dest, 209715200, 0, &p)` at a
/// call site says nothing about which number is which, and two adjacent `u64`s meaning "cap" and
/// "resume offset" are exactly the pair that gets swapped.
pub struct FileFetch<'a> {
    pub onion: &'a str,
    pub port: u16,
    pub path: &'a str,
    /// Written as bytes arrive, so **unverified while in flight**. Callers must hand over a scratch
    /// path and only publish the result once its hash matches.
    pub dest: &'a std::path::Path,
    pub max_bytes: u64,
    /// Continue an existing `dest` from this offset via HTTP Range; 0 starts fresh.
    pub resume_from: u64,
}

/// Makes a transport abandon network work in flight; see [`Transport::abort_handle`].
pub type AbortHandle = Arc<dyn Fn() + Send + Sync>;

/// Floor for arti's learned circuit-build timeout, in milliseconds (the `cbtmintimeout` network
/// parameter, whose consensus value is 10).
///
/// arti learns the timeout from the builds it sees complete, and a build it abandons is never seen
/// — so on a fast link the estimate only ratchets down, below the real median build time. Each
/// abandoned build past the first hop is charged to its guard as an indeterminate failure
/// (`tor-circmgr` `build.rs`), and past 70% the guard is disabled — for good, on disk. A
/// long-running client can end with every guard disabled, stuck at 85% bootstrap with its onion
/// never published. A floor of two seconds stops the spiral and costs nothing on a healthy build;
/// slower links still learn a higher value above it.
pub const CIRCUIT_TIMEOUT_FLOOR_MS: i32 = 2000;

/// One endpoint on an anonymity network. Frames are opaque, already-encrypted bytes
/// (see [`crate::wire`]); the transport never inspects them.
pub trait Transport: Send + Sync {
    /// The address peers use to reach us.
    fn address(&self) -> Address;

    /// Send a framed message to `peer`. Errors if the peer is unreachable (e.g. offline),
    /// which the caller can treat as "fall back to the relay" (§6).
    fn send(&self, peer: &str, frame: &[u8]) -> Result<()>;

    /// Like [`send`](Transport::send), but never over a connection kept open from earlier traffic:
    /// the frame goes out on a connection this call opened, so `Ok` means the peer's end answered
    /// just now. A write into a kept-open connection whose other end has gone quiet also returns
    /// `Ok` — the bytes left our side, nothing more — and a frame nobody confirms is lost with no
    /// error to fall back on.
    ///
    /// For the frames that get no answer of their own, where that silent loss is permanent:
    /// delivery receipts. A message is covered by its receipt (no receipt in 30 s puts a relay copy
    /// behind it); a receipt is covered by nothing, so a lost one would leave the sender's message
    /// on "Held for delivery" for good.
    ///
    /// Defaults to `send`, which is already this for transports that keep nothing open.
    fn send_fresh(&self, peer: &str, frame: &[u8]) -> Result<()> {
        self.send(peer, frame)
    }

    /// Non-blocking receive of the next inbound `(sender_address, frame)`, if any.
    fn try_recv(&self) -> Option<(Address, Vec<u8>)>;

    /// Whether our address is published/reachable so peers can actually reach us. For Tor this is
    /// false for the ~1–3 min after launch while the onion descriptor (re)publishes; other
    /// transports are reachable immediately (default `true`).
    ///
    /// This is a **UI-facing** question ("can others pair with me yet") and nothing more. It is
    /// deliberately not used to decide that anything is broken: it can read false on a fully
    /// published service, and a guard heal keyed off it would destroy healthy guard sets.
    fn published(&self) -> bool {
        true
    }

    /// Whether `send` completes instantly and locally, so it's safe to run inline while the core
    /// lock is held. True for the in-memory transport (tests/demo); false for any real network
    /// transport, where a dial can block for seconds. A `false` here lets the node deliver
    /// **off the hot path**: it stores the message immediately and hands delivery to the
    /// background poller, so composing a message never blocks the UI on a Tor round-trip (§6).
    fn is_synchronous(&self) -> bool {
        false
    }

    /// Like [`relay_dialer`](Transport::relay_dialer), but every dialer built for the same `group`
    /// shares circuits only with that group — never with other groups or with default traffic.
    /// `None` where the transport has no circuits to isolate (tests/TCP); callers then fall back to
    /// the ordinary client, which is correct there.
    ///
    /// What lets per-pair mailbox handles stay unlinked on the relay: polls in one fragment, or
    /// posts to one recipient, cannot be tied to another fragment or recipient by the circuit they
    /// arrived on (`docs/design/mailbox-handles.md` §5a/§5c).
    fn relay_dialer_isolated(
        &self,
        _addr: &str,
        _group: u64,
    ) -> Option<crate::relay_client::RelayDialer> {
        None
    }

    /// A call that makes this transport abandon network work already in flight —
    /// a peer dial or a relay request — instead of running it to its timeout. `None` for
    /// transports with nothing slow to abandon (tests, TCP).
    ///
    /// For tearing down a core whose poller is **holding the core lock** inside a dial: the usual
    /// close needs that lock, so without a lock-free way in, it waits out the whole dial. See
    /// `retire_previous_tor_core` in `api.rs`.
    fn abort_handle(&self) -> Option<AbortHandle> {
        None
    }

    /// Build a relay round-trip dialer for an **arbitrary** relay address, if this transport can
    /// reach relays by address over its anonymized path (Tor does). Returns `None` for transports
    /// that don't (tests/TCP), so the node falls back to a direct [`RelayClient::new`](crate::relay_client::RelayClient::new). This is
    /// what lets a sender post to a *recipient-chosen* relay set (multi-relay mailboxes, #17).
    fn relay_dialer(&self, _addr: &str) -> Option<crate::relay_client::RelayDialer> {
        None
    }

    /// Fetch a small static file from an onion service over this transport's anonymized path,
    /// for the update check (`crate::update`). `Some(bytes)` on success; `None` means **this
    /// transport cannot fetch anonymously**, and the caller must then do nothing at all.
    ///
    /// `None` deliberately does NOT mean "fall back to something else". A closed transport once
    /// returned `None` from [`relay_dialer`](Transport::relay_dialer) and the node read that as
    /// "use a direct TCP client", which handed an `.onion` hostname to the system resolver — a
    /// clearnet leak from a path that was supposed to be anonymous. The update check exists to
    /// tell users about security fixes; it must never become the thing that deanonymizes them, so
    /// there is no non-Tor path here by construction and the only correct handling of `None` is to
    /// skip the check.
    fn onion_get(&self, onion: &str, port: u16, path: &str) -> Option<Result<Vec<u8>>> {
        self.onion_get_capped(onion, port, path, crate::update::MAX_MANIFEST_BYTES)
    }

    /// As [`onion_get`](Transport::onion_get) but with an explicit size cap, for the one caller
    /// that fetches something big (a build, `crate::update::download`). Split out so the manifest
    /// path keeps its tiny bound by default — a shared cap large enough for an APK would silently
    /// make the every-24h fetch unbounded too.
    fn onion_get_capped(
        &self,
        _onion: &str,
        _port: u16,
        _path: &str,
        _max_bytes: usize,
    ) -> Option<Result<Vec<u8>>> {
        None
    }

    /// As [`onion_get_capped`](Transport::onion_get_capped) but **streamed to a file**, returning
    /// the number of body bytes written. Same `None` contract: no anonymized path, do nothing.
    ///
    /// Exists because a build is tens of megabytes and returning it as a `Vec<u8>` means holding
    /// all of it in memory for the minutes the transfer takes — which on Android is precisely when
    /// the process is backgrounded and the low-memory killer is choosing a victim. Streaming keeps
    /// resident memory at one small buffer.
    ///
    /// `dest` is written as the bytes arrive, so it is **unverified while in flight**. Callers must
    /// hand it a scratch path and only move the result somewhere the user can reach it after the
    /// hash matches — see [`crate::update::download`].
    ///
    /// `progress` is called as body bytes land, with `(bytes_so_far, content_length)`. The length
    /// is what the server claimed and may be `None`; it is for reporting only, never for deciding
    /// the transfer finished. Implementations should call it on every chunk and leave any
    /// throttling to the caller, which knows what it wants to do with the numbers.
    /// `resume_from` asks the server to continue an existing `dest` from that offset (HTTP Range).
    /// Pass 0 to start fresh. A server that ignores the range answers 200 with the whole body, and
    /// the implementation must then discard whatever was already on disk rather than appending to
    /// it — half a build followed by a whole one is not a build. The returned count is the total
    /// size of `dest` afterwards, resumed bytes included.
    fn onion_get_to_file(
        &self,
        _req: FileFetch<'_>,
        _progress: &dyn Fn(u64, Option<u64>),
    ) -> Option<Result<u64>> {
        None
    }

    /// Onion client authorization (#22, Tor only): mint our client descriptor-encryption key for
    /// `peer_onion`'s (possibly restricted) service, returning the **public** half
    /// (`descriptor:x25519:…`) to hand the peer so they can authorize us, and the **secret** for us
    /// to keep. arti uses the key automatically on later connects to that onion. `None` for
    /// transports without restricted discovery (everything but Tor), so the node simply skips the
    /// client-key exchange.
    ///
    /// The secret comes back because we persist it ourselves now, sealed in the store, instead of
    /// leaving it in arti's on-disk keystore — where it sat unencrypted in a directory named after
    /// the peer's onion address (`docs/design/onion-key-at-rest.md`).
    fn make_client_key(&self, _peer_onion: &str) -> Option<Result<(String, [u8; 32])>> {
        None
    }

    /// A **pairing pass** (`docs/design/optional-relay.md` §5): a fresh client descriptor-encryption
    /// keypair, as the public `descriptor:x25519:…` string and the 32-byte secret, **not** installed
    /// anywhere. The side being dialled authorizes the public half on its own onion
    /// ([`authorize_client`](Transport::authorize_client)) and hands the secret to the other side,
    /// which installs it ([`insert_client_key`](Transport::insert_client_key)). Unlike
    /// [`make_client_key`](Transport::make_client_key) it leaves our keystore alone, which holds one
    /// key per onion and must keep the one in use. `None` without restricted discovery (non-Tor).
    fn mint_pass(&self) -> Option<Result<(String, [u8; 32])>> {
        None
    }

    /// Install `secret` as our client key for `peer_onion`, **replacing** any key already held for
    /// it (the keystore holds one per onion). Used at startup to put saved keys back, with the
    /// keystore in memory this is what keeps a restricted peer reachable across restarts, and
    /// during pairing, where an invite's pass is later replaced by our own key.
    fn insert_client_key(&self, _peer_onion: &str, _secret: &[u8; 32]) -> Result<()> {
        Ok(())
    }

    /// Authorize `contact_id` to reach our onion by writing their client public `key` into our
    /// watched authorized-keys directory ([`client_auth`], #22). No-op `Ok(())` where client auth
    /// isn't configured (non-Tor transports, or Tor launched without an auth dir).
    fn authorize_client(&self, _contact_id: &str, _key: &str) -> Result<()> {
        Ok(())
    }

    /// Revoke `contact_id`'s reachability by removing their authorized-key file (#22). No-op where
    /// client auth isn't configured.
    fn revoke_client(&self, _contact_id: &str) -> Result<()> {
        Ok(())
    }

    /// Forget the client key we hold for reaching `peer_onion`'s restricted service (#22) — the
    /// *other* direction from [`revoke_client`](Self::revoke_client), which only drops their
    /// permission to reach us.
    ///
    /// This mattered beyond tidiness while arti kept its keystore on disk (through 0.1.15): the key
    /// sat in a directory **named after the peer's onion address**, so a deleted chat's address
    /// stayed on disk and a wiped identity left a recoverable contact list. With the keystore in
    /// memory it still drops the key for the rest of the run. The key is re-derivable by
    /// re-pairing, so there is nothing to preserve.
    ///
    /// No-op where client auth isn't configured.
    fn forget_peer_key(&self, _peer_onion: &str) -> Result<()> {
        Ok(())
    }

    /// The secret that **is** this device's address — the 64-byte expanded onion identity — so a
    /// backup can carry it and a restore come back on the same `.onion` (ARCHITECTURE.md §1a).
    /// `None` for transports whose address is not a key (memory, TCP, LAN).
    fn onion_identity(&self) -> Option<[u8; 64]> {
        None
    }

    /// Nearby (`docs/design/nearby.md`): the chats with "Also connect on the same Wi-Fi" on, by
    /// peer address. An empty map stops listening. Only [`nearby::NearbyTransport`] acts on it.
    fn set_nearby(&self, _routes: HashMap<String, nearby::NearbyRoute>) {}

    /// Where this device listens for nearby contacts on the local network, while it does.
    fn nearby_address(&self) -> Option<std::net::SocketAddrV4> {
        None
    }

    /// Whether a frame went to or came from `peer` over the local network in the last two minutes.
    fn nearby_reachable(&self, _peer: &str) -> bool {
        false
    }

    /// Whether this contact's authenticated beacon has been heard during the current local
    /// discovery session. Transports without Nearby do not discover local contacts.
    fn nearby_discovered(&self, _peer: &str) -> bool {
        false
    }

    /// Check, in the background, the nearby routes not heard from lately (the token exchange only,
    /// no message), so the chat can say whether the local path works before anything is sent.
    fn nearby_probe(&self) {}

    /// The device's network interfaces and their IPv4 addresses, as the app lists them (Dart's
    /// `NetworkInterface.list`). Nearby uses them to announce the right address — the hotspot or
    /// Wi-Fi, not mobile data — and to recognise a contact on any of our local networks.
    fn set_local_addresses(&self, _interfaces: Vec<(String, std::net::Ipv4Addr)>) {}
}

/// The inert transport a node is left with after [`crate::node::Node::close_transport`]: it
/// reaches no one. Its purpose is to let the *real* transport be dropped — and with it the OS
/// resources it holds — while the node itself stays alive and readable. For Tor that resource
/// is arti's on-disk state lock, which only one instance may hold per state directory (§6).
/// The old address is kept so the UI can still display who we were.
pub struct ClosedTransport {
    address: Address,
}

impl ClosedTransport {
    pub fn new(address: Address) -> Self {
        Self { address }
    }
}

impl Transport for ClosedTransport {
    fn address(&self) -> Address {
        self.address.clone()
    }

    fn send(&self, _peer: &str, _frame: &[u8]) -> Result<()> {
        anyhow::bail!("transport is closed")
    }

    fn try_recv(&self) -> Option<(Address, Vec<u8>)> {
        None
    }

    /// Never reachable — a closed transport publishes nothing.
    fn published(&self) -> bool {
        false
    }

    /// A dialer that always fails — deliberately **not** `None`.
    ///
    /// `None` means "this transport has no relay dialer of its own", and `node::build_relay` reads
    /// that as permission to fall back to a plain **TCP** relay client. For the `.onion` addresses
    /// this app actually uses, that client would
    /// hand the hostname to `TcpStream::connect`, which resolves it through the **system DNS
    /// resolver** — announcing to the resolver, and to anyone watching it, exactly which hidden
    /// service this device is trying to reach. Off Tor entirely.
    ///
    /// Reachable because a closed transport is still consulted: the poller can build a drain plan,
    /// and a send can fall back to the relay, in the window between `close_transport` and the
    /// poller's exit — and any FFI call made against a core that has been shut down.
    ///
    /// A closed Tor transport must **fail**, never downgrade. See `CLAUDE.md`: never a
    /// non-anonymized network path.
    fn relay_dialer(&self, _addr: &str) -> Option<crate::relay_client::RelayDialer> {
        Some(Arc::new(|_request: &str| {
            anyhow::bail!("transport is closed")
        }))
    }
}

type Inbox = Sender<(Address, Vec<u8>)>;

/// A shared in-memory network for tests: endpoints register by address and deliver frames
/// to each other directly. Stands in for Tor so the whole messaging stack is exercisable
/// without any real networking.
#[derive(Clone, Default)]
pub struct MemoryNetwork {
    endpoints: Arc<Mutex<HashMap<Address, Inbox>>>,
    /// Every endpoint ever created, kept so [`MemoryNetwork::reconnect`] can put one back after
    /// [`MemoryNetwork::disconnect`] removed it. Without this, "offline" is a one-way door and a
    /// test cannot exercise anything that has to recover when a peer comes back.
    registry: Arc<Mutex<HashMap<Address, Inbox>>>,
}

impl MemoryNetwork {
    pub fn new() -> Self {
        Self::default()
    }

    /// Create (and register) an endpoint at `address`.
    pub fn endpoint(&self, address: &str) -> MemoryTransport {
        let (tx, rx) = channel();
        self.endpoints
            .lock()
            .unwrap()
            .insert(address.to_string(), tx.clone());
        self.registry
            .lock()
            .unwrap()
            .insert(address.to_string(), tx);
        MemoryTransport {
            address: address.to_string(),
            endpoints: Arc::clone(&self.endpoints),
            rx: Mutex::new(rx),
        }
    }

    /// Drop an endpoint to simulate going offline (sends to it then fail).
    pub fn disconnect(&self, address: &str) {
        self.endpoints.lock().unwrap().remove(address);
    }

    /// Put a [`disconnect`](Self::disconnect)ed endpoint back — the peer came back online. Its
    /// existing receiver is reused, so anything the node already holds keeps working.
    pub fn reconnect(&self, address: &str) {
        if let Some(tx) = self.registry.lock().unwrap().get(address).cloned() {
            self.endpoints
                .lock()
                .unwrap()
                .insert(address.to_string(), tx);
        }
    }
}

/// An in-memory [`Transport`] endpoint produced by [`MemoryNetwork::endpoint`].
pub struct MemoryTransport {
    address: Address,
    endpoints: Arc<Mutex<HashMap<Address, Inbox>>>,
    // Mutex-wrapped so the endpoint is `Sync` (a bare `Receiver` is not).
    rx: Mutex<Receiver<(Address, Vec<u8>)>>,
}

impl Transport for MemoryTransport {
    fn address(&self) -> Address {
        self.address.clone()
    }

    /// In-memory delivery is a channel send — instant and non-blocking, so the node delivers
    /// inline and tests see synchronous send/receive without running a poller.
    fn is_synchronous(&self) -> bool {
        true
    }

    fn send(&self, peer: &str, frame: &[u8]) -> Result<()> {
        let endpoints = self.endpoints.lock().unwrap();
        let inbox = endpoints
            .get(peer)
            .ok_or_else(|| anyhow::anyhow!("peer {peer} is unreachable"))?;
        inbox
            .send((self.address.clone(), frame.to_vec()))
            .map_err(|_| anyhow::anyhow!("peer {peer} closed"))
    }

    fn try_recv(&self) -> Option<(Address, Vec<u8>)> {
        self.rx.lock().unwrap().try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_exchange_frames() {
        let net = MemoryNetwork::new();
        let alice = net.endpoint("alice.onion");
        let bob = net.endpoint("bob.onion");

        alice.send("bob.onion", b"hello").unwrap();
        let (from, frame) = bob.try_recv().expect("bob receives");
        assert_eq!(from, "alice.onion");
        assert_eq!(frame, b"hello");

        bob.send("alice.onion", b"hi back").unwrap();
        assert_eq!(alice.try_recv().unwrap().1, b"hi back");

        // Nothing left to read.
        assert!(alice.try_recv().is_none());
    }

    #[test]
    fn sending_to_offline_peer_errors() {
        let net = MemoryNetwork::new();
        let alice = net.endpoint("alice.onion");
        net.endpoint("bob.onion");
        net.disconnect("bob.onion");
        assert!(alice.send("bob.onion", b"anyone?").is_err());
    }

    /// A closed transport must hand back a **failing** relay dialer, not `None`.
    ///
    /// `None` sends `build_relay` down its plain-TCP fallback, and a TCP connect to a `.onion`
    /// resolves the name through the system DNS resolver — telling it which hidden service this
    /// device wants. The closed transport is still consulted (a poller tick or a relay-fallback
    /// send between `close_transport` and the poller's exit, or any call against a shut-down
    /// core), so "no dialer" here is a silent way off Tor.
    #[test]
    fn a_closed_transport_fails_relay_dials_rather_than_falling_back_off_tor() {
        let closed = ClosedTransport::new("me.onion".to_string());
        let dialer = closed
            .relay_dialer("somerelay.onion")
            .expect("a closed transport must not report 'no dialer' — that means plain TCP");
        assert!(
            dialer("{\"op\":\"peek\"}").is_err(),
            "a closed transport's dialer must fail rather than reach the network"
        );
    }

    /// `published()` answers a UI question and nothing else.
    ///
    /// It used to double as the guard-heal trigger, which cost a healthy guard set on every launch
    /// (CLAUDE.md, "never trust a component's own opinion of its health"): arti's aggregate
    /// onion-service state is bootstrap *progress*, so it read
    /// false on a service sitting on 8/8 HSDirs. The trigger that replaced it — asking arti whether
    /// its client was stuck — was then removed too, once a router-level block of every confirmed
    /// guard showed arti cold-bootstrapping back to `Running` in ~80 s on its own. Nothing in the
    /// transport layer should grow a "therefore the guards are bad" inference again.
    struct Quiet;
    impl Transport for Quiet {
        fn address(&self) -> Address {
            Address::new()
        }
        fn send(&self, _peer: &str, _frame: &[u8]) -> Result<()> {
            Ok(())
        }
        fn try_recv(&self) -> Option<(Address, Vec<u8>)> {
            None
        }
        fn published(&self) -> bool {
            false
        }
    }

    #[test]
    fn an_unpublished_transport_exposes_no_brokenness_signal() {
        // The only thing an unpublished transport says is "not published yet". If some future
        // health check wants to act on it, that has to be a deliberate new decision with its own
        // evidence — not something silently inherited from this bit.
        let t = Quiet;
        assert!(!t.published());
        assert!(!ClosedTransport::new("me.onion".to_string()).published());
        assert!(MemoryNetwork::new().endpoint("alice").published());
    }
}
