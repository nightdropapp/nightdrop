//! High-level surface — the only boundary the Flutter app sees (`ARCHITECTURE.md` §3). This is what
//! `flutter_rust_bridge` mirrors into Dart; keep it small and coarse, and keep the DTOs in sync
//! with `app/lib/src/core/models.dart`.
//!
//! [`NightdropCore`] wraps a real [`Node`](crate::node::Node) (identity, Olm sessions, framed
//! messaging over a [`Transport`](crate::transport)). Production cores run over Tor and hold `demo:
//! None`; the dev path and the unit tests can use the in-process fallback in [`demo::Demo`], which
//! stands up auto-replying peers over a [`MemoryNetwork`] and lives entirely in that module.

mod demo;
use demo::Demo;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use rand::seq::SliceRandom;
use rand::Rng;

use crate::frb_generated::StreamSink;
use crate::identity::{LocalIdentity, PreKeyBundle};
use crate::lifecycle::{ExitGuard, StopSignal};
use crate::node::{drain_relay_mailboxes, Node, RelayHarvest};
use crate::relay_client::{RelayClient, RelayServer};
use crate::transport::{MemoryNetwork, Transport};
use crate::Result;

/// A push event from the core to the UI (flutter_rust_bridge stream). The real transport
/// uses this to surface unsolicited messages and incoming requests; the UI reacts by
/// re-reading state. `kind` is one of "request", "message", "contacts" (all three: re-read
/// state), or "update_progress" (a download's progress, which must not trigger a re-read).
///
/// `contacts` names the chats whose **message history** actually changed, so the UI can re-pull
/// only those instead of every conversation (§1.5.5). Empty means "unknown / refresh broadly" —
/// e.g. roster changes (the contact/request lists are cheap to re-read) or control-frame churn
/// whose affected chat isn't individually tracked.
#[derive(Clone, Debug)]
pub struct AppEvent {
    pub kind: String,
    pub contacts: Vec<String>,
    /// Set only on `update_progress`. `None` on every other event, which is most of them.
    pub progress: Option<TransferProgress>,
}

/// Bytes moved so far by a long-running transfer, for a progress indicator.
///
/// `total` is what the server claimed and may be absent, so the UI must be able to show progress
/// without it. It is advisory in the strong sense: nothing decides a transfer is finished or
/// correct from it — the published SHA-256 does that.
#[derive(Clone, Debug)]
pub struct TransferProgress {
    pub done: u64,
    pub total: Option<u64>,
}

/// The UI event sink, kept OUTSIDE the `NightdropCore` opaque on purpose: a streaming
/// function holds the opaque's lock for the stream's whole lifetime, which would deadlock
/// every other `NightdropCore` call. A module-global keeps `subscribe` cheap and lock-free
/// w.r.t. the core.
static EVENTS: Mutex<Option<StreamSink<AppEvent>>> = Mutex::new(None);

/// When true, the background poller slows down (app is backgrounded). Set via
/// [`NightdropCore::set_background`].
static BACKGROUND: AtomicBool = AtomicBool::new(false);

/// One-shot "poll the relay on the next tick" signal, set when the app returns to the
/// foreground so queued offline messages appear immediately (fetch-on-open, §11.3)
/// without keeping the steady-state relay cadence hot.
static RELAY_POLL_NOW: AtomicBool = AtomicBool::new(true);

/// How often the poller does a relay round-trip (a Tor circuit exchange per polling fragment — the
/// expensive part of the loop; pumping the transport is a cheap local check). Online messages
/// arrive over the direct stream regardless, so this only bounds how quickly offline mail shows up.
///
/// Background is five minutes, the cadence `mailbox-handles.md` §5c/§8 costs the design at; a
/// faster one multiplies every fragment's request and drains the battery. Opening the app polls at
/// once ([`RELAY_POLL_NOW`]), so waiting mail is never five minutes away for someone looking at it.
const RELAY_POLL_FOREGROUND: Duration = Duration::from_secs(15);
const RELAY_POLL_BACKGROUND: Duration = Duration::from_secs(5 * 60);

/// While a short-code invite is outstanding, the inviter polls the rendezvous this often so
/// answering a joiner's SPAKE2 opener feels near-instant (pairing is a brief, attended flow).
const RELAY_POLL_PAIRING: Duration = Duration::from_secs(2);

/// How long [`NightdropCore::shutdown`] waits for the poller thread to exit before returning
/// anyway.
///
/// Sized from measurement, not from the poll loop: the exit drops the **last** `Arc<Runtime>`, and
/// shutting that runtime down unwinds every arti task — which is the work that releases the on-disk
/// state lock. It takes about 3 s on a desktop after a bootstrap and can be slower on a phone; too
/// short a bound lets a rebuild race the lock.
///
/// It is *not* sized to the duress wipe, which caps its own wait on the Dart side: what the wipe
/// needs (the poller stopped, its last save done) is over long before the arti teardown finishes.
const POLLER_EXIT_TIMEOUT: Duration = Duration::from_secs(8);

/// How long [`NightdropCore::shutdown`] will try for the core lock before proceeding without it.
///
/// Short on purpose. The lock is held for the length of a poller tick, and a tick that is dialling
/// a dead peer or a dead relay can run for tens of seconds — waiting that out is exactly the hang
/// this bound exists to prevent. Missing the early close only costs a late transport teardown; the
/// second attempt, after the poller has exited, almost always gets it.
const LOCK_TRY_TIMEOUT: Duration = Duration::from_millis(750);

/// Cover traffic (#4). A process-wide flag like `BACKGROUND`: the poller reads it every tick, so
/// toggling it takes effect without restarting anything. False until the app sets it from the
/// user's saved choice, which setup starts on for a new identity that uses a relay.
static COVER_TRAFFIC: AtomicBool = AtomicBool::new(false);

/// Mean gap between cover posts. Intervals are drawn from an **exponential** distribution around
/// this, not spaced evenly: a fixed cadence is its own fingerprint, and an observer can subtract
/// every post that lands on a 30-minute boundary and read what is left. Exponential is memoryless,
/// so the next post says nothing about the last.
const COVER_MEAN: Duration = Duration::from_secs(30 * 60);

/// Floor on the sampled interval. The tail of an exponential draws arbitrarily short gaps, and a
/// burst of them costs the user battery and the relay operator — who is usually a volunteer —
/// bandwidth, for no extra concealment.
const COVER_MIN: Duration = Duration::from_secs(5 * 60);

/// Draw the next cover interval: exponential with mean [`COVER_MEAN`], floored at [`COVER_MIN`].
fn next_cover_delay() -> Duration {
    // Inverse-transform sampling: -mean * ln(U), U in (0,1].
    let u: f64 = 1.0 - rand::random::<f64>(); // (0,1], never 0 -> never infinite
    let secs = -(COVER_MEAN.as_secs_f64()) * u.ln();
    Duration::from_secs_f64(secs.max(COVER_MIN.as_secs_f64()))
}

/// How long a staged short-code invite is honored, and how long a joiner waits for the
/// inviter to answer before giving up (§5b). Both sides are attended during pairing. The join
/// waits four minutes, not two: a Tor state that is new, or that just changed networks, takes about
/// two and a half to reach the relay (`POST_ESTABLISH_TIMEOUT`), and the inviter's may be one too.
const SHORT_CODE_TTL: Duration = Duration::from_secs(600);
const SHORT_CODE_JOIN_TIMEOUT: Duration = Duration::from_secs(240);

/// Subscribe to push events from the core (flutter_rust_bridge stream). Call once at
/// startup; the UI refreshes its view whenever an event arrives.
pub fn subscribe(sink: StreamSink<AppEvent>) {
    *EVENTS.lock().unwrap() = Some(sink);
}

/// Drop the event sink (closes the stream). Call on app/teardown so no port lingers.
pub fn unsubscribe() {
    *EVENTS.lock().unwrap() = None;
}

/// Turn on opt-in operational diagnostics (`crate::diag`) — off unless a debugging build asks
/// for it. These lines record protocol outcomes (which leg ran, how many relays answered), never
/// identity keys, onion addresses, invite codes, or names; the identity-linked `devlog!` lines
/// stay compiled out of release builds either way.
pub fn set_diagnostics(enabled: bool) {
    crate::diag::set_enabled(enabled);
    crate::diag!("diagnostics enabled");
}

/// Also keep every diagnostic line in a file at `path` on the device; an empty `path` stops.
///
/// **Diagnostic builds only** — the app calls this solely when `NIGHTDROP_DIAG` is set, and a
/// normal build deletes any file a diagnostic build left behind. A phone's logcat holds minutes of
/// history, so a field repro away from a PC was lost before anyone could pull it. The file carries
/// exactly the logcat lines (outcomes only, onion addresses redacted) with UTC timestamps, rotating
/// at 8 MB to one `.1` backup. See `crate::diag::set_log_file`.
pub fn set_diagnostics_log_file(path: String) -> Result<()> {
    let path = (!path.is_empty()).then(|| std::path::PathBuf::from(path));
    let on = path.is_some();
    crate::diag::set_log_file(path)?;
    if on {
        crate::diag!("diagnostics: also writing to the on-device log file");
    }
    Ok(())
}

/// Write one line to the diagnostics channel from the **app layer**.
///
/// Without this the Dart side is invisible in a field log: the core narrates what it does, while
/// the decisions *around* it — a heal declining to fire, a menu action taking an early return —
/// leave no trace at all, so a feature that silently does nothing looks identical to one that ran
/// and didn't help. Same rules as any other diagnostic: outcomes only, never keys, codes, names or
/// addresses (onion addresses are redacted here regardless), and silent unless diagnostics are on.
pub fn diag_note(line: String) {
    crate::diag!("{line}");
}

/// Delete arti's entry-guard state under `state_dir` — but NOT the onion keystore, so the device
/// keeps its `.onion`. The next bootstrap picks fresh entry guards. This is the recovery for a
/// **wedged guard set** (guards that have churned out of the network): a client stuck on them can
/// neither publish its onion nor reach the relay, and a plain re-bootstrap reuses them (§6). Call
/// with the core shut down, then build a fresh core. No-op if the file is absent.
///
/// **`circuit_timeouts.json` is left alone.** It holds arti's learned circuit-build times, which
/// have nothing to do with which guards we use; deleting it puts the new client on conservative
/// defaults, slower exactly when the network is already bad.
///
/// A **last resort**: guards are meant to be sticky for weeks, since rotating them spends anonymity
/// margin, and anything that can cause unreachability could then force rotation. arti recovers from
/// a single unreachable guard on its own; use this only when the client stays stuck (see
/// [`NightdropCore::direct_path_wedged`]).
pub fn reset_tor_guards(state_dir: String) {
    let dir = std::path::Path::new(&state_dir)
        .join("arti-state")
        .join("state");
    let _ = std::fs::remove_file(dir.join("guards.json"));
    crate::diag!("tor: reset entry-guard state (kept onion identity and circuit timings)");
}

fn emit(kind: &str) {
    emit_chats(kind, Vec::new());
}

/// Emit an event naming the chats whose message history changed (§1.5.5), so the UI re-pulls
/// only those. An empty `contacts` means "refresh broadly" (see [`AppEvent`]).
fn emit_chats(kind: &str, contacts: Vec<String>) {
    // Recover from poisoning (§1.5.3): a panicked emit must not wedge every future one.
    let guard = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sink) = guard.as_ref() {
        let _ = sink.add(AppEvent {
            kind: kind.to_string(),
            contacts,
            progress: None,
        });
    }
}

/// Report how far a running download has got, so the UI can show a real progress bar rather than
/// a spinner that says nothing for two minutes.
///
/// Deliberately carries no contacts: the Dart side must route this **away** from its roster/history
/// refresh, which reloads every chat and would otherwise run on every tick of a download.
fn emit_progress(done: u64, total: Option<u64>) {
    let guard = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sink) = guard.as_ref() {
        let _ = sink.add(AppEvent {
            kind: "update_progress".to_string(),
            contacts: Vec::new(),
            progress: Some(TransferProgress { done, total }),
        });
    }
}

/// An anonymous, device-held identity handle (just its public id for the UI).
#[derive(Clone, Debug)]
pub struct Identity {
    pub id: String,
}

/// A pairing invite shown to the other person (§5). `short_code` is the Wormhole-style
/// `slot-secret-words`; `qr_payload` embeds the inviter's address + a real pre-key bundle.
#[derive(Clone, Debug)]
pub struct PairingInvite {
    pub short_code: String,
    pub qr_payload: String,
}

/// The result of enabling an opt-in server backup (§7c). `password` is the randomly generated
/// recovery secret — shown **once**, never persisted; it is the only way to restore, and the
/// relay never receives it (it holds an opaque blob addressed by a password-derived handle).
/// `expires_at_secs` is the exact Unix time the server copy is dropped, for the acknowledgment
/// screen the invariant requires.
#[derive(Clone, Debug)]
pub struct ServerBackupInfo {
    pub password: String,
    pub expires_at_secs: u64,
}

/// A 1:1 conversation partner. Names default to "Anon" and are per-chat (§4).
#[derive(Clone, Debug)]
pub struct Contact {
    pub id: String,
    pub their_name: String,
    pub my_name: String,
    pub remote_storage: bool,
    /// Per-chat disappearing-messages timer in seconds (0 = off). A shared setting: changing
    /// it is synced to the peer so both devices delete messages older than this horizon.
    pub disappearing_secs: u64,
    /// Whether **we** have this chat in a backup (#7). Drives the logout signal: an un-backed
    /// chat's peer is told the chat is closed on identity deletion (§11.6). UI can badge it.
    pub backed_up: bool,
    /// Whether the **peer** told us they keep a (Full) backup of this chat (#7) — a transparency
    /// signal; the UI shows a persistent warning that our messages may persist in their backup.
    pub peer_backed_up: bool,
    /// Whether the user has **verified the safety number** for this contact out-of-band
    /// (key-verification design). Per-identity-key, so a re-paired contact starts unverified.
    pub verified: bool,
    /// Whether the **peer** told us *they* verified this chat's safety number — **informational
    /// only**: the UI shows "the other person marked this verified", but it never sets our own
    /// `verified`. Each side must still confirm the number itself, so a compromised device can't
    /// forge a verified badge on the other. Resets on a re-pair (new session), like `verified`.
    pub peer_verified: bool,
    /// Whether the **peer's** device cannot tell them about screenshots (#1): `Some(true)` means a
    /// capture on their side raises no notice, so their silence proves nothing about whether what
    /// you send has been captured.
    ///
    /// `None` means they have not said — an older build, or a chat that predates the signal. The UI
    /// must render that as unknown and NOT as "captures are visible": inferring the reassuring
    /// answer from silence is precisely the false guarantee this exists to remove.
    pub peer_captures_silent: Option<bool>,
    /// Whether the **peer** blocks captures ("Block screenshots"): `Some(true)` means our app blocks
    /// screenshots, recording and casting while their chat is open, as they asked. `None` = they
    /// have not said (an older build).
    pub peer_blocks_capture: Option<bool>,
    /// Whether the user chose to allow screenshots in this chat although the peer blocks them
    /// ([`set_capture_override`](NightdropCore::set_capture_override)); the peer is told.
    pub capture_override: bool,
    /// Nearby (`docs/design/nearby.md`): whether we turned "Also connect on the same Wi-Fi" on for
    /// this chat ([`set_nearby`](NightdropCore::set_nearby)), whether they did, and whether a frame
    /// went over the local network either way in the last two minutes.
    pub nearby: bool,
    pub peer_nearby: bool,
    pub nearby_connected: bool,
    /// The onions in the peer's relay set (`Frame::RelaySet`); whether it also includes the Night
    /// Drop relay is in [`peer_relay_state`](Self::peer_relay_state).
    pub peer_relays: Vec<String>,
    /// Where the peer receives offline mail (`docs/design/optional-relay.md` §3): `"relays"`,
    /// `"direct"` (no relay: they receive only while their app is online, and our messages wait on
    /// this device until then), or `"unknown"` (not told yet: messages wait too).
    pub peer_relay_state: String,
    /// Whether opt-in server storage can be turned on for this chat: it needs relays on both
    /// sides (§6). The UI hides the switch otherwise, and says why.
    pub server_storage_available: bool,
    /// The peer runs a release this one cannot talk to (0.1.x): known from the version they
    /// announced, or from a frame of theirs in the older wire format. Messages to them wait on
    /// this device ("update") until they update; the chat says so.
    pub peer_outdated: bool,
    /// Whether the peer's build understands burn messages. `None` = they have not said (an older
    /// build, or a chat predating the signal), and the UI must treat that as **unsupported**:
    /// offering a burn that silently lands as a permanent message is the one failure this
    /// feature must not have.
    pub peer_supports_burn: Option<bool>,
    /// The Night Drop version the peer last announced (`Frame::Version`, e.g. `"0.2.0"`). `None`
    /// means they have not said: an older build, or no announcement received yet.
    pub peer_app_version: Option<String>,
    /// Whether opt-in server storage (§6) is actually working: `false` when it is enabled but the
    /// last send couldn't reach any relay to store the copy (the message still reached the peer
    /// directly). Lets the UI downgrade the storage banner to "not currently stored" instead of
    /// implying a server copy exists. Always `true` when server storage is off. Ephemeral.
    pub remote_storage_healthy: bool,
    /// A nickname **you** gave this contact, or empty. Local only: it is never sent, never
    /// announced, and never leaves the device — only you know that this key is the person you met,
    /// and the peer cannot supply that knowledge. Takes precedence over `their_name` in the UI.
    pub local_name: String,
    /// Six characters derived from this contact's identity key, to tell two unnamed contacts apart
    /// (`docs/design/contact-naming.md`). **Not verification** — it is short enough to grind, so a
    /// matching tag proves nothing and the UI must never let it look like the safety number does.
    /// Derived rather than random so it *changes* when the identity does.
    pub identity_tag: String,
    /// Unix seconds of the last **authenticated** contact from this peer — a message we decrypted
    /// or a control frame that verified on their ratchet, including the silent delivery `Ack` that
    /// says their device drained our mailbox. `0` when we have no reading yet.
    ///
    /// Drives the "no sign of them" notice. It reports **silence, not a cause**: a wiped identity,
    /// a seized phone, a lost phone and a flat battery all look the same from here, and the UI must
    /// not imply otherwise. That ambiguity is deliberate — see `docs/design/silence-detection.md`.
    pub last_seen_secs: u64,
    /// This contact's app predates private mailbox addressing (`docs/design/mailbox-handles.md`
    /// §5.4): offline mail between you still goes to their permanent address, which a relay can
    /// link across senders and days. Set only on evidence — they have been active well after our
    /// agreement frame reached them and never answered it — so an offline contact is never
    /// reported as outdated. Their app cannot show a notice of its own; this is how they hear.
    pub peer_on_old_version: bool,
}

/// One entry of our relay list (`docs/design/optional-relay.md` §2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayListEntry {
    /// The Night Drop relay (the baked-in one plus the signed directory's); `onion` is then empty.
    pub nightdrop: bool,
    /// An onion address the user added, when `nightdrop` is false.
    pub onion: String,
}

/// What this device's relay list allows (`docs/design/optional-relay.md` §6), for the UI to show
/// or hide each feature with its reason.
#[derive(Clone, Debug)]
pub struct RelayFeatures {
    /// No relay at all: messages wait on the sender until both apps are online.
    pub direct_only: bool,
    /// Short-code pairing (needs a relay for the rendezvous; QR always works).
    pub short_codes: bool,
    /// Server backup (lives on the Night Drop relay, where a new device looks for it).
    pub server_backup: bool,
    /// Cover traffic (covers a relay mailbox; there is none without a relay).
    pub cover_traffic: bool,
    /// How many entries the list may hold.
    pub max_relays: u32,
}

/// Reachability of one of our relays (#17), for the UI's relay-status surface.
#[derive(Clone, Debug)]
pub struct RelayHealth {
    /// The relay address we advertise (as entered by the user; `.onion` or host:port).
    pub address: String,
    /// Whether it answered our mailbox drain on the last poll. `false` = likely offline.
    pub reachable: bool,
}

/// Result of the update check (`crate::update`), for the UI's "a newer release exists" notice.
#[derive(Clone, Debug)]
pub struct AppUpdate {
    /// The version this build reports itself as.
    pub current: String,
    /// The version our onion site publishes.
    pub latest: String,
    /// Whether `latest` is strictly newer. `false` means say nothing at all.
    pub update_available: bool,
}

/// One message in a conversation (UI-facing).
#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub from_me: bool,
    pub text: String,
    /// A local system notice (deletion/approval) rather than an exchanged message. The UI
    /// renders these centered, without a sender name or bubble side.
    pub system: bool,
    /// Message kind: "text" (default), "image", or "video". For media, `text` is empty and
    /// the bytes live in a sealed file fetched via [`media_bytes`](NightdropCore::media_bytes).
    pub kind: String,
    /// MIME type for a media message (e.g. "image/png", "video/mp4"); empty for text.
    pub mime: String,
    /// Opaque id of the sealed media file for this message; empty for text. For a video
    /// still in transit this is empty (the bytes haven't arrived yet) — see `thumb_id`.
    pub media_id: String,
    /// Size of the media in bytes (for display); 0 for text.
    pub media_size: u64,
    /// Correlates a `MediaIncoming` placeholder with its later `Media` payload.
    pub transfer_id: String,
    /// Sealed-file id of a small preview thumbnail (videos); empty if none. While a video is
    /// in transit, the UI shows this with a spinner until `media_id` is filled.
    pub thumb_id: String,
    /// Delivery state of an outgoing (`from_me`) message:
    ///
    /// * `""` — n/a (incoming or system).
    /// * `"sent"` — handed to the peer's onion, which answered. **Not** a claim that their device
    ///   has it. Transient: with no receipt within `RECEIPT_TIMEOUT`, the core puts a relay copy
    ///   behind it and it becomes `"queued"`.
    /// * `"queued"` — held on a relay until they collect it.
    /// * `"waiting"` — held on this device: no relay connects us and they were offline. Sent
    ///   directly once they are online (`docs/design/optional-relay.md` §4); never expires.
    /// * `"delivered"` — the **only** state that means arrival, set only by a
    ///   [`Frame::Delivered`](crate::wire::Frame::Delivered) naming this message. A dial
    ///   succeeding, a message from them, or their relay `Ack` mean "they are alive", not this.
    /// * `"expired"` — sat queued past the relay's 24h TTL uncollected (§11.3).
    pub delivery: String,
    /// Random per-message token shared by both sides (rides inside the wire frame), so an
    /// [`edit_message`](NightdropCore::edit_message) can name its target. Empty for system
    /// notices and messages that predate editing.
    pub msg_id: String,
    /// True once the text was replaced by a sender edit — the UI shows an "edited" tag.
    pub edited: bool,
    /// Unix timestamp (seconds) when this message was created locally (sent) or received.
    /// Drives the edit window, the "expired" badge, and the ephemeral-chat time-bomb.
    /// 0 for messages persisted before timestamps existed (they never expire/edit).
    pub at: u64,
    /// Burn timer in seconds (`docs/design/burn-messages.md`); 0 = an ordinary message. The UI
    /// renders a burn message **blurred** until revealed — never behind a padlock, which would
    /// claim an enforcement this does not have (`SECURITY.md`).
    pub burn_secs: u64,
    /// Unix seconds when a burn message was first revealed; 0 = not yet viewed. The countdown
    /// runs from here in **wall-clock** time and does not pause when the app is backgrounded —
    /// a timer that stopped off-screen would make "30 seconds" mean nothing.
    pub viewed_at: u64,
}

/// Unix time in seconds (message timestamps).
pub(crate) fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// [`now_secs`] rounded **up**. For a burn message's view time: rounding down would start its
/// countdown up to a second before it was actually shown, and delete it that much early.
pub(crate) fn now_secs_ceil() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() + u64::from(d.subsec_nanos() > 0))
        .unwrap_or(0)
}

impl ChatMessage {
    /// A plain text message with a fresh timestamp; `msg_id` correlates edits.
    pub(crate) fn text(from_me: bool, text: String, msg_id: String) -> Self {
        Self {
            from_me,
            text,
            system: false,
            kind: "text".to_string(),
            mime: String::new(),
            media_id: String::new(),
            media_size: 0,
            transfer_id: String::new(),
            thumb_id: String::new(),
            delivery: String::new(),
            msg_id,
            edited: false,
            at: now_secs(),
            burn_secs: 0,
            viewed_at: 0,
        }
    }

    /// A local system notice (deletion/approval/etc), rendered centered.
    pub(crate) fn system(text: String) -> Self {
        Self {
            from_me: false,
            text,
            system: true,
            kind: "text".to_string(),
            mime: String::new(),
            media_id: String::new(),
            media_size: 0,
            transfer_id: String::new(),
            thumb_id: String::new(),
            delivery: String::new(),
            msg_id: String::new(),
            edited: false,
            at: now_secs(),
            burn_secs: 0,
            viewed_at: 0,
        }
    }

    /// A system notice tagged with a `kind` marker so it can be located and removed later —
    /// e.g. the "awaiting approval" hint (cleared on approval or the first received message) and
    /// the "approved" notice (cleared on the first received message). The UI renders any `system`
    /// message the same way (centered, via `_SystemNotice`), ignoring `kind`.
    pub(crate) fn system_tagged(text: String, kind: &str) -> Self {
        let mut m = Self::system(text);
        m.kind = kind.to_string();
        m
    }

    /// A media (image/video) message; bytes live in sealed files named `media_id`/`thumb_id`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn media(
        from_me: bool,
        kind: String,
        mime: String,
        media_id: String,
        media_size: u64,
        transfer_id: String,
        thumb_id: String,
    ) -> Self {
        Self {
            from_me,
            text: String::new(),
            system: false,
            kind,
            mime,
            media_id,
            media_size,
            transfer_id,
            thumb_id,
            delivery: String::new(),
            msg_id: String::new(),
            edited: false,
            at: now_secs(),
            burn_secs: 0,
            viewed_at: 0,
        }
    }
}

/// Internal mutable state, shared with the background poller in real mode.
struct Inner {
    me: Node,
    /// The in-process demo harness (auto-replying peers over an in-memory network), or `None`
    /// for a real-transport core. All demo behaviour is gated on this being `Some`.
    demo: Option<Demo>,
    /// A backup blob created by [`create_backup`](NightdropCore::create_backup) and waiting for
    /// the user to choose a save location (so the password is acknowledged first, §7).
    pending_backup: Option<Vec<u8>>,
    /// When set, the device state is auto-saved to this encrypted file after every change,
    /// so identity + chats survive an app restart. The key is held by the OS secure store
    /// on the Dart side; here it only encrypts the at-rest blob.
    persist: Option<Persist>,
}

/// Encrypted at-rest persistence target plus the debounce bookkeeping (§1.5.4). Each write
/// re-serializes the whole state (`Node::export`) and atomically replaces the file (§1.5.1), so
/// it is O(total history). User-initiated mutations still write synchronously (durability), but the
/// high-frequency **background** churn — delivery acks, "delivered" flips, renames, sweeps arriving
/// on the poller — is coalesced: at most one write per [`PERSIST_DEBOUNCE`], with a `pending` flag
/// the poller flushes once the window elapses. New *messages* and roster changes bypass the debounce.
struct Persist {
    path: String,
    /// The at-rest key (from the OS keystore, or unwrapped by the app lock). Held for the core's lifetime so the state file can
    /// be re-sealed on every change; [zeroized on drop](Persist::drop) so it doesn't linger in freed
    /// memory after logout/shutdown. (Transient by-value copies of this `Copy` array — e.g. the one
    /// [`save`](Inner::save) hands to `save_to_file` — are short-lived stack values we can't all
    /// wipe; this covers the long-lived holder, which is the meaningful exposure.)
    key: crate::storage::StoreKey,
    /// When we last actually wrote to disk (initialized in the past so the first save writes now).
    last_write: std::time::Instant,
    /// A debounced background change is waiting to be flushed once the window elapses.
    pending: bool,
}

impl Persist {
    fn new(path: String, key: crate::storage::StoreKey) -> Self {
        Self {
            path,
            key,
            // As if the last write was a full window ago, so the first save is not delayed.
            // `checked_sub`: `Instant` counts from boot, and subtracting past it panics.
            last_write: std::time::Instant::now()
                .checked_sub(PERSIST_DEBOUNCE)
                .unwrap_or_else(std::time::Instant::now),
            pending: false,
        }
    }
}

impl Drop for Persist {
    fn drop(&mut self) {
        use zeroize::Zeroize as _;
        self.key.zeroize();
    }
}

/// Coalescing window for high-frequency background persistence (§1.5.4).
const PERSIST_DEBOUNCE: Duration = Duration::from_secs(3);

impl Inner {
    /// Persist the full device state to the encrypted file **now**, if persistence is enabled.
    /// Best-effort: a write failure is logged, never propagated into a UI action. Used for
    /// user-initiated mutations and message/roster changes (durability); background churn goes
    /// through [`save_soon`](Self::save_soon).
    fn save(&mut self) {
        let Some((path, key)) = self.persist.as_ref().map(|p| (p.path.clone(), p.key)) else {
            return;
        };
        let state = self.me.export(&key);
        if let Err(e) = crate::storage::save_to_file(&path, &key, &state) {
            eprintln!("[nightdrop] persist: save to {path} failed: {e}");
        }
        if let Some(p) = self.persist.as_mut() {
            p.last_write = std::time::Instant::now();
            p.pending = false;
        }
    }

    /// Debounced persistence for high-frequency **background** changes (§1.5.4): write immediately
    /// if the last write was more than [`PERSIST_DEBOUNCE`] ago, otherwise just mark a pending write
    /// for the poller to flush later ([`maybe_flush`](Self::maybe_flush)). Coalesces a burst of acks
    /// / delivery flips into a single write instead of one O(history) rewrite each.
    fn save_soon(&mut self) {
        let Some(p) = self.persist.as_ref() else {
            return;
        };
        if p.last_write.elapsed() >= PERSIST_DEBOUNCE {
            self.save();
        } else if let Some(p) = self.persist.as_mut() {
            p.pending = true;
        }
    }

    /// Write a pending debounced save **now**, ignoring the window. For teardown: a core being shut
    /// down has no poller left to flush it later, so a save still waiting out [`PERSIST_DEBOUNCE`]
    /// — a delivery receipt, a burn clock — would otherwise be lost with the process.
    fn flush_pending(&mut self) {
        if self.persist.as_ref().is_some_and(|p| p.pending) {
            self.save();
        }
    }

    /// Flush a pending debounced write once its window has elapsed (called by the poller each tick).
    fn maybe_flush(&mut self) {
        let due = self
            .persist
            .as_ref()
            .is_some_and(|p| p.pending && p.last_write.elapsed() >= PERSIST_DEBOUNCE);
        if due {
            self.save();
        }
    }

    /// One poll cycle: deliver inbound transport (and optionally relay) messages, let demo
    /// peers echo, and emit a "message" event if anything new arrived. This is the same
    /// code path whether driven synchronously (demo) or by the background poller (real).
    fn drive(&mut self, poll_relay: bool) -> Result<()> {
        // Synchronous callers (tests, the demo path) already hold the lock and do no Tor I/O, so
        // draining here is fine. The background poller instead drains **off** the lock and hands
        // us the harvest via `apply_tick` (§1.5.2).
        let harvest = if poll_relay {
            self.me
                .relay_drain_plan()
                .map(|plan| crate::node::drain_relay_mailboxes(&plan))
        } else {
            None
        };
        let sent = self
            .me
            .plan_pending_sends()
            .map(|plan| crate::node::execute_sends(&plan));
        // Answer short-code openers too: the poller does this on its own job (§5b).
        if poll_relay {
            if let Some(plan) = self.me.invite_service_plan() {
                let outcome = crate::node::service_invites(&plan);
                self.me.apply_invite_service(outcome);
            }
        }
        let result = self.apply_tick(poll_relay, harvest, sent);
        // Receipts for what that tick received. The poller sends these after releasing the lock;
        // a synchronous caller already holds it, so they go now — after the tick has emitted.
        for s in self.me.take_receipt_sends() {
            s.execute();
        }
        result
    }

    /// The state-mutating half of a poll cycle: pump the transport, apply any relay blobs already
    /// drained (off-lock) by the poller, let demo peers echo, and emit/persist on change. Runs
    /// under the core lock; the blocking relay **reads** happened before this (§1.5.2). When
    /// `relay_due` is set, also run the relay-cadence chores and the time-sweep. (Short-code
    /// pairing is not one of them: the poller answers openers on its own job, `drive` inline.)
    fn apply_tick(
        &mut self,
        relay_due: bool,
        harvest: Option<RelayHarvest>,
        sent: Option<crate::node::SendOutcomes>,
    ) -> Result<()> {
        // Counts only (no contact clones): this runs on every poller tick (~80ms).
        let before_requests = self.me.pending_count();
        let before_contacts = self.me.contact_count();

        // Track whether *durability-critical* content arrived — new messages, or a roster change
        // (a new pending request / contact). These bypass the persistence debounce (§1.5.4); the
        // rest of the churn (acks, "delivered" flips, renames, sweeps) is coalesced. Also collect
        // the chats that gained messages so the UI re-pulls only those (§1.5.5).
        let mut affected: Vec<String> = Vec::new();
        for (id, _) in self.me.pump()? {
            if !affected.contains(&id) {
                affected.push(id);
            }
        }
        if let Some(harvest) = harvest {
            for (id, _) in self.me.apply_relay_harvest(harvest)? {
                if !affected.contains(&id) {
                    affected.push(id);
                }
            }
        }
        // Messages composed since the last tick (§6). The dialling already happened **without this
        // lock** (see `plan_pending_sends`/`execute_sends`); all that is left here is recording
        // what it found. Doing the dial inline is what used to hold the lock for minutes on a
        // device whose circuits were timing out.
        if let Some(sent) = sent {
            for id in self.me.apply_send_outcomes(sent) {
                if !affected.contains(&id) {
                    affected.push(id);
                }
            }
        }
        let mut messages_arrived = !affected.is_empty();
        // Nearby's local side (listen, beacons, probes): every tick, not behind the relay round.
        self.me.nearby_local();
        // Burn timers are short (10s and up), so they cannot wait for the relay cadence. Cheap
        // enough to run every tick; `sweep_time` still runs it again as the slower backstop.
        let burned = self.me.sweep_burns();
        if relay_due {
            // Standing announcements, each sent to a chat only when it differs from what that chat
            // confirmed (so a launch tells nobody we are online, `ANNOUNCE_ONLINE_ON_START`), and
            // re-sent on later ticks until it lands.
            //
            // That this build can burn: here rather than at startup, so the transport has warmed
            // up; a chat paired before the feature shipped would otherwise never hear it.
            self.me.announce_burns();
            // Our app version (`Frame::Version`), same cadence and the same guard.
            self.me.announce_version();
            // And our address: repairs a contact holding a stale one.
            self.me.reannounce_address();
            // Whether we can report screenshots, to any chat that missed it.
            self.me.reannounce_captures();
            // And whether we block captures.
            self.me.reannounce_block();
            // Nearby: listen or stop, notice a new local address, tell whoever has not heard.
            self.me.nearby_tick();
            // v2 mailbox handles (`mailbox-handles.md`): offer our contribution to every chat not
            // yet confirmed. Once per run per chat, retried while undelivered — the same shape as
            // the burn announce, and the heal for a lost agreement frame.
            self.me.announce_mailbox();
            // Contacts still on 0.1.x: tell each, once and in its own format, that we updated.
            self.me.send_upgrade_notices();
            // Our relay set to any chat that has not confirmed the current one (`optional-relay.md`
            // §3 rule 4): the retry for a change that did not land, and the first 0.2 launch.
            self.me.announce_relay_set();
            // (The inviter side of short-code pairing runs on its own job in the poller loop, on
            // the pairing cadence — not here, where it waited for whole drain rounds.)
            // Retry messages that couldn't reach the peer or any relay when first sent (arti was
            // cold): now that Tor has had time to warm, re-queue them so they finally deliver.
            for id in self.me.flush_held() {
                if !affected.contains(&id) {
                    affected.push(id);
                }
                messages_arrived = true;
            }
            // Retry any chat-delete Closed signal (§11.6) that couldn't reach the peer or a relay
            // when the chat was deleted (arti cold / relay briefly down), so it isn't lost.
            self.me.flush_pending_control();
            // Put a relay copy behind any message the peer's onion accepted but never receipted:
            // a successful dial is not delivery, and a frame lost to a torn-down core would
            // otherwise never be asked for again.
            for id in self.me.sweep_unconfirmed() {
                if !affected.contains(&id) {
                    affected.push(id);
                }
                messages_arrived = true;
            }
            // Same cadence: flip long-queued messages to "expired" and run the ephemeral
            // time-bomb (§11.3/§11.4). Reported via the dirty flag below.
            self.me.sweep_time();
        }
        let mut changed = messages_arrived || burned;
        // Demo mode only: let the in-process peers echo, then pump again to pick the
        // echoes up. In real mode there is no demo harness and the first pump drained
        // everything (anything arriving mid-drive is caught by the next tick).
        if let Some(demo) = self.demo.as_mut() {
            let echoed = demo.echo_tick(&mut self.me)?;
            messages_arrived |= echoed;
            changed |= echoed;
        }
        // Silent control frames (delivery acks, renames, deletions) mutate state without
        // producing a "received message"; refresh on those too.
        changed |= self.me.take_dirty();
        // An inbound `Hello` creates a pending request (no "received message"), so also
        // refresh the UI when the request/contact counts change.
        let roster_changed = self.me.pending_count() != before_requests
            || self.me.contact_count() != before_contacts;
        changed |= roster_changed;

        if changed {
            // New messages / roster changes persist immediately; background-only churn debounces.
            if messages_arrived || roster_changed {
                self.save();
            } else {
                self.save_soon();
            }
            // Name the changed chats so the UI re-pulls only those (§1.5.5). Empty when only
            // control-frame churn / roster changed → the UI refreshes broadly (cheap list re-read).
            emit_chats("message", std::mem::take(&mut affected));
        }
        Ok(())
    }
}

/// The application core. State lives behind a mutex so a background poller can drive the
/// live (real-transport) flow concurrently with UI calls.
///
/// Explicitly opaque: flutter_rust_bridge exposes its methods but never inspects fields.
#[flutter_rust_bridge::frb(opaque)]
pub struct NightdropCore {
    inner: Arc<Mutex<Inner>>,
    /// Set while a background poller thread is running (real mode). Stopping it is not enough —
    /// [`shutdown`](NightdropCore::shutdown) waits for it to actually exit.
    poller: Option<Arc<StopSignal>>,
}

impl Default for NightdropCore {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for NightdropCore {
    fn drop(&mut self) {
        // Ask the poller to stop, but never *wait* here: a drop can run on any thread (Dart frees
        // the core from a finalizer) and must not block. Anything that needs the poller to be gone
        // before it continues — anything rebuilding a core over the same Tor state dir — calls
        // `shutdown()`, which does wait.
        if let Some(poller) = &self.poller {
            poller.stop();
        }
    }
}

impl NightdropCore {
    /// Demo core: a fresh identity on an in-memory network with auto-replying peers and
    /// **no** background poller (so messaging is synchronous and flutter_rust_bridge
    /// stream tests don't see continuous events). Used for UI work (a bare `flutter run`) and
    /// tests; every real build runs [`new_tor`](Self::new_tor) instead.
    pub fn new() -> Self {
        let (demo, transport) = Demo::new();
        let mut me = Node::new(transport);
        me.set_require_authorization(true); // approve strangers first (§5)
                                            // Local relay so the opt-in 24h server-storage toggle works in the demo.
        if let Ok(addr) = RelayServer::spawn("127.0.0.1:0") {
            me.set_relay(RelayClient::new(addr.to_string()));
        }
        let inner = Inner {
            me,
            demo: Some(demo),
            pending_backup: None,
            persist: None,
        };
        Self {
            inner: Arc::new(Mutex::new(inner)),
            poller: None,
        }
    }

    /// Real core: run on an injected transport (e.g. Tor) with an optional relay. Inbound
    /// messages arrive asynchronously, delivered by the poll loop and surfaced via the
    /// event stream. `background` spawns the poller thread; pass `false` in tests and call
    /// [`poll_once`](Self::poll_once) deterministically.
    #[flutter_rust_bridge::frb(ignore)]
    pub fn new_with_transport(
        transport: Box<dyn Transport>,
        relay: Option<RelayClient>,
        background: bool,
    ) -> Self {
        let mut me = Node::with_identity(LocalIdentity::generate(), transport);
        me.set_require_authorization(true);
        if let Some(relay) = relay {
            me.set_relay(relay);
        }
        let inner = Arc::new(Mutex::new(Inner {
            me,
            demo: None,
            pending_backup: None,
            persist: None,
        }));
        // `Some` only when a thread actually exists to signal its exit. Setting it regardless made
        // `shutdown()` wait out its whole timeout on a `background: false` core — nothing would
        // ever mark the exit — and then report the poller as stuck, which is a false sighting of
        // the very bug that wait exists to catch.
        let poller = background.then(|| {
            let signal = StopSignal::new();
            spawn_poller(Arc::clone(&inner), Arc::clone(&signal));
            signal
        });
        Self { inner, poller }
    }

    /// Wrap a ready node into a running core: save it (which creates the state file on a first
    /// run, and re-seals it under the device key after a restore), start the background poller,
    /// and — for a Tor core — register it so the next launch in this process can retire it first.
    fn start(me: Node, persist: Option<Persist>, tor: bool) -> Self {
        let inner = Arc::new(Mutex::new(Inner {
            me,
            demo: None,
            pending_backup: None,
            persist,
        }));
        inner.lock().unwrap_or_else(|e| e.into_inner()).save();
        let poller = StopSignal::new();
        spawn_poller(Arc::clone(&inner), Arc::clone(&poller));
        #[cfg(any(feature = "tor", test))]
        if tor {
            register_tor_core(&inner, &poller);
        }
        #[cfg(not(any(feature = "tor", test)))]
        let _ = tor;
        Self {
            inner,
            poller: Some(poller),
        }
    }

    /// Restore a core from a password-encrypted backup file (§7). `listen_addr` +
    /// `relay_addr` select the real networked transport (as in [`new_networked`](Self::new_networked)); omit
    /// both for the in-process demo. Runs the background poll loop.
    pub fn restore_backup(
        path: String,
        password: String,
        listen_addr: Option<String>,
        relay_addr: Option<String>,
    ) -> Result<NightdropCore> {
        let blob = std::fs::read(&path)?;
        let (transport, relay): (Box<dyn Transport>, Option<RelayClient>) =
            match (listen_addr, relay_addr) {
                (Some(listen), Some(relay)) => (
                    Box::new(crate::transport::tcp::TcpTransport::bind(&listen)?),
                    Some(RelayClient::new(relay)),
                ),
                _ => (Box::new(MemoryNetwork::new().endpoint("me")), None),
            };
        let mut me = Node::restore_from_backup(&blob, &password, transport)?;
        me.set_require_authorization(true);
        if let Some(relay) = relay {
            me.set_relay(relay);
        }
        Ok(Self::start(me, None, false))
    }

    /// Real networked core over plain TCP (for the desktop two-client demo / LAN). Binds a
    /// listener at `listen_addr` (e.g. `127.0.0.1:7001`) and uses the relay at `relay_addr`
    /// for rendezvous + offline delivery. Runs the background poll loop. Development only;
    /// production uses [`new_tor`](Self::new_tor).
    pub fn new_networked(listen_addr: String, relay_addr: String) -> Result<NightdropCore> {
        let transport = crate::transport::tcp::TcpTransport::bind(&listen_addr)?;
        let relay = RelayClient::new(relay_addr);
        Ok(Self::new_with_transport(
            Box::new(transport),
            Some(relay),
            true,
        ))
    }

    /// A core over the **LAN-only transport** (`transport::lan`): plain TCP on the local network,
    /// no Tor. Kept for the device integration tests, which need two real cores talking over
    /// sockets; the app's same-Wi-Fi path is Nearby (`docs/design/nearby.md`), which runs beside
    /// Tor instead of replacing it.
    ///
    /// Binds `port` (`0` = ephemeral) on all interfaces and advertises the detected LAN IP.
    /// `relay_addr` is optional; persistence (`persist_path` + base64 `persist_key`) behaves as in
    /// [`new_tor`](Self::new_tor). Not anonymized: a local observer sees two IPs talking.
    pub fn new_lan(
        port: u16,
        relay_addr: Option<String>,
        persist_path: Option<String>,
        persist_key: Option<String>,
    ) -> Result<NightdropCore> {
        let transport = crate::transport::lan::LanTransport::bind(port)?;
        let relay = relay_addr.map(RelayClient::new);

        let persist = match (persist_path, persist_key) {
            (Some(path), Some(key)) => Some((path, decode_store_key(&key)?)),
            _ => None,
        };
        let restore = persist
            .as_ref()
            .filter(|(path, _)| std::path::Path::new(path).exists());
        let mut me = match restore {
            Some((path, key)) => {
                let state = crate::storage::load_from_file(path, key)?;
                Node::restore(&state, Box::new(transport), key)?
            }
            None => fresh_identity(Box::new(transport), None),
        };
        me.set_require_authorization(true);
        if let Some(relay) = relay {
            me.set_relay(relay);
        }
        if let Some((path, key)) = &persist {
            me.set_media_store(media_store_dir(path), *key);
        }
        me.announce_address_if_changed();

        Ok(Self::start(
            me,
            persist.map(|(p, k)| Persist::new(p, k)),
            false,
        ))
    }

    /// Real core over the **embedded Tor transport** (the production WAN path, §6): this
    /// device gets a reachable `.onion`, so two peers pair and converse over any network
    /// (LTE included) with no public IP or port-forwarding. Requires the crate built with
    /// `--features tor`; bootstrapping a circuit can take tens of seconds. QR pairing needs
    /// no relay (the QR carries the inviter's `.onion`); an optional `relay_addr` (itself
    /// reachable over Tor) would enable short-code rendezvous + offline delivery.
    /// `state_dir` is a writable base directory for Tor's state/cache — required on Android
    /// (pass the app's support directory); pass `None` on desktop for arti's defaults.
    ///
    /// When `persist_path` + `persist_key` (base64 32-byte key) are given, the device state
    /// is persisted to that encrypted file: if the file already exists it is **restored**
    /// (same identity + chats survive a restart); otherwise a fresh identity is created and
    /// saved. The key is held by the OS secure store on the Dart side. The Tor onion address
    /// itself persists separately via arti's `state_dir`.
    ///
    /// `initial_relays` is the relay list chosen on the setup page (`optional-relay.md` §7), used
    /// only when this creates a **new** identity; a restored one keeps its own.
    pub fn new_tor(
        state_dir: Option<String>,
        relay_addr: Option<String>,
        persist_path: Option<String>,
        persist_key: Option<String>,
        initial_relays: Option<Vec<RelayListEntry>>,
    ) -> Result<NightdropCore> {
        #[cfg(feature = "tor")]
        {
            retire_previous_tor_core();
            if let Some(dir) = state_dir.as_deref() {
                crate::storage::restrict_dir(std::path::Path::new(dir));
            }
            // The store key is needed BEFORE Tor starts now: the onion identity is sealed under it
            // and has to be in the keystore before the service launches, or arti generates a new
            // one and our address changes (`onion-key-at-rest.md` §4).
            let persist = match (persist_path, persist_key) {
                (Some(path), Some(key)) => Some((path, decode_store_key(&key)?)),
                _ => None,
            };
            // Only when an identity is actually being restored. A NEW identity means a new address,
            // so a sealed key left on disk belongs to an identity being abandoned; it will not
            // unseal under the new store key, and `read_onion_key` fails hard on that (see its doc)
            // — which would land on "set up a new identity", the one way off the load-error screen.
            // The stale file is overwritten below, once the fresh identity has a key of its own.
            // Restoring an identity, or creating one? The state file is the only signal — the same
            // one the node uses below — and it decides both whether a sealed onion key may be read
            // and whether arti's on-disk keystore may still speak for us.
            let restoring = persist
                .as_ref()
                .is_some_and(|(path, _)| std::path::Path::new(path).exists());
            let saved_onion_key = match (state_dir.as_deref(), persist.as_ref()) {
                (Some(dir), Some((_, key))) => onion_key_for_start(dir, key, restoring)?,
                _ => None,
            };
            if let Some(dir) = state_dir.as_deref() {
                drop_superseded_keystore(dir, saved_onion_key.is_some(), restoring);
            }
            let transport = crate::transport::tor::TorTransport::bootstrap(
                "nightdrop",
                state_dir.as_deref(),
                // Authorized-client keys for onion client authorization (#22) live under the
                // Tor state dir; empty/absent → a normal public onion.
                state_dir
                    .as_deref()
                    .map(|s| format!("{s}/client-auth"))
                    .as_deref(),
                saved_onion_key,
            )?;
            // First run: arti generated the identity, so capture it into our sealed store. Without
            // this the in-memory keystore forgets it and the next start is a different address.
            if saved_onion_key.is_none() {
                if let (Some(dir), Some((_, key))) = (state_dir.as_deref(), persist.as_ref()) {
                    seal_onion_identity(&transport, dir, key)?;
                }
            }
            // Reach the relay over Tor: build a dialer from the transport's arti client before it
            // is moved into the node (a relay `.onion` can't be reached over plain TCP).
            let relay = relay_addr.map(|onion| {
                RelayClient::with_dialer_for(onion.clone(), transport.make_relay_dialer(onion))
            });
            // Restore from the existing file, or start a fresh identity.
            let restore = persist
                .as_ref()
                .filter(|(path, _)| std::path::Path::new(path).exists());
            let mut me = match restore {
                Some((path, key)) => {
                    let state = crate::storage::load_from_file(path, key)?;
                    Node::restore(&state, crate::transport::nearby::over_tor(transport), key)?
                }
                None => fresh_identity(
                    crate::transport::nearby::over_tor(transport),
                    initial_relays,
                ),
            };
            me.set_require_authorization(true);
            if let Some(sd) = &state_dir {
                me.set_tor_state_dir(sd.clone()); // so backups can fold in the onion keystore
            }
            if let Some(relay) = relay {
                me.set_relay(relay);
            }
            // Store attachments as sealed files in a sibling dir of the state file.
            if let Some((path, key)) = &persist {
                me.set_media_store(media_store_dir(path), *key);
            }
            // If our onion changed since last run (rebuilt keystore), tell contacts the new
            // address in-band so they can still reach us (#11). No-op on first run / no change.
            me.announce_address_if_changed();
            // The keystore is in memory now, so the per-peer client keys have to be put back
            // before any connection is attempted (`onion-key-at-rest.md`).
            me.restore_client_keys();

            Ok(Self::start(
                me,
                persist.map(|(p, k)| Persist::new(p, k)),
                true,
            ))
        }
        #[cfg(not(feature = "tor"))]
        {
            let _ = (
                state_dir,
                relay_addr,
                persist_path,
                persist_key,
                initial_relays,
            );
            anyhow::bail!(
                "this build was compiled without Tor support (rebuild with --features tor)"
            )
        }
    }

    /// Import a password-encrypted backup onto the **Tor transport** with persistence
    /// (§7 / logout-recovery): decrypt the backup, re-encrypt it as the at-rest state file
    /// under `persist_key`, then bootstrap Tor and restore from it (so it also survives
    /// future restarts). This is the Tor counterpart of [`restore_backup`](Self::restore_backup).
    pub fn restore_backup_tor(
        backup_path: String,
        password: String,
        state_dir: Option<String>,
        relay_addr: Option<String>,
        persist_path: String,
        persist_key: String,
    ) -> Result<NightdropCore> {
        #[cfg(feature = "tor")]
        {
            retire_previous_tor_core();
            let blob = std::fs::read(&backup_path)?;
            // Decrypt the backup FIRST (password-derived key). This also lets us restore the
            // onion keystore onto disk *before* Tor bootstraps, so the device comes back up on
            // the SAME `.onion` — otherwise the peer's stored address is stale and unreachable.
            let (state, bkey) = Node::open_backup(&blob, &password)?;
            // The identity the backup carries (0.1.29 on) goes straight to arti. A backup from
            // 0.1.15 or earlier carries arti's keystore files instead, written to disk for arti to
            // read once. One from 0.1.16–0.1.28 carries neither, so arti mints a new address and
            // the startup announcement tells contacts
            // (`docs/advisories/2026-10-07-backups-lost-the-onion-address.md`).
            let identity = state
                .onion_identity
                .as_deref()
                .map(decode_onion_identity)
                .transpose()?;
            if identity.is_none() {
                if let Some(sd) = &state_dir {
                    Node::write_onion_keys(&state.onion_keys, sd)?;
                }
            }
            let transport = crate::transport::tor::TorTransport::bootstrap(
                "nightdrop",
                state_dir.as_deref(),
                // Authorized-client keys for onion client authorization (#22) live under the
                // Tor state dir; empty/absent → a normal public onion.
                state_dir
                    .as_deref()
                    .map(|s| format!("{s}/client-auth"))
                    .as_deref(),
                identity,
            )?;
            let key = decode_store_key(&persist_key)?;
            if let Some(dir) = state_dir.as_deref() {
                seal_onion_identity(&transport, dir, &key)?;
            }
            // Build the relay dialer over Tor before the transport is moved into the node.
            let relay = relay_addr.map(|onion| {
                RelayClient::with_dialer_for(onion.clone(), transport.make_relay_dialer(onion))
            });
            // Rebuild the node from the same decrypted state (pickles decrypt with bkey).
            let mut me =
                Node::restore(&state, crate::transport::nearby::over_tor(transport), &bkey)?;
            me.set_require_authorization(true);
            if let Some(sd) = &state_dir {
                me.set_tor_state_dir(sd.clone());
            }
            if let Some(relay) = relay {
                me.set_relay(relay);
            }
            // Sealed-file media store beside the state file.
            me.set_media_store(media_store_dir(&persist_path), key);
            // A backup without an identity comes back on a new address; say so now, because the
            // save in `start` records the new one as ours and no later start would see a change.
            me.announce_address_if_changed();
            // With the identity handed to arti the keystore is in memory, so the per-peer client
            // keys have to be put back before any connection is attempted.
            me.restore_client_keys();
            // `start` re-exports under the store key: the at-rest file now uses the device key
            // (not the backup password), so the restored identity survives future restarts.
            Ok(Self::start(me, Some(Persist::new(persist_path, key)), true))
        }
        #[cfg(not(feature = "tor"))]
        {
            let _ = (
                backup_path,
                password,
                state_dir,
                relay_addr,
                persist_path,
                persist_key,
            );
            anyhow::bail!(
                "this build was compiled without Tor support (rebuild with --features tor)"
            )
        }
    }

    /// Recover from an opt-in **server backup** on a fresh device (§7c): bootstrap Tor, fetch the
    /// opaque blob from the relay by its password-derived handle, decrypt it with the recovery
    /// `password`, and rebuild identity and chats, persisted under `persist_key`. The relay
    /// counterpart of [`restore_backup_tor`](Self::restore_backup_tor).
    ///
    /// The relay is reachable only once Tor is up, so this device bootstraps before it has the
    /// backup's onion key and comes back on a **new** `.onion`; the startup address announcement
    /// tells contacts. The relay copy is taken on fetch and put back if restoring it fails; a wrong
    /// password derives a different handle and finds nothing.
    pub fn restore_server_backup_tor(
        password: String,
        state_dir: Option<String>,
        relay_addr: String,
        persist_path: String,
        persist_key: String,
    ) -> Result<NightdropCore> {
        #[cfg(feature = "tor")]
        {
            retire_previous_tor_core();
            let key = decode_store_key(&persist_key)?;
            let transport = crate::transport::tor::TorTransport::bootstrap(
                "nightdrop",
                state_dir.as_deref(),
                // Authorized-client keys for onion client authorization (#22) live under the
                // Tor state dir; empty/absent → a normal public onion.
                state_dir
                    .as_deref()
                    .map(|s| format!("{s}/client-auth"))
                    .as_deref(),
                // No identity to hand over: the backup can only be fetched once Tor is up, so
                // arti mints a new one here (the device comes back on a new address, above).
                None,
            )?;
            // Seal it now, or the next start finds no sealed key and mints yet another address.
            if let Some(dir) = state_dir.as_deref() {
                seal_onion_identity(&transport, dir, &key)?;
            }
            // Build the relay dialer before the transport is moved into the node; it both
            // fetches the backup and stays attached for store-and-forward afterwards.
            let relay = RelayClient::with_dialer_for(
                relay_addr.clone(),
                transport.make_relay_dialer(relay_addr),
            );
            let mut me = Node::restore_from_server(
                &relay,
                &password,
                crate::transport::nearby::over_tor(transport),
            )?;
            me.set_require_authorization(true);
            if let Some(sd) = &state_dir {
                me.set_tor_state_dir(sd.clone());
            }
            me.set_relay(relay);
            me.set_media_store(media_store_dir(&persist_path), key);
            // We came up on a new onion (see above) — announce it so contacts can still reach us.
            me.announce_address_if_changed();
            // The keystore is in memory now, so the per-peer client keys have to be put back
            // before any connection is attempted (`onion-key-at-rest.md`).
            me.restore_client_keys();
            // `start` re-encrypts at rest under the device key so the restored identity persists.
            Ok(Self::start(me, Some(Persist::new(persist_path, key)), true))
        }
        #[cfg(not(feature = "tor"))]
        {
            let _ = (password, state_dir, relay_addr, persist_path, persist_key);
            anyhow::bail!(
                "this build was compiled without Tor support (rebuild with --features tor)"
            )
        }
    }

    /// Stop the background poller and tear down the network side (see
    /// [`crate::node::Node::close_transport`]), releasing Tor's on-disk state lock.
    ///
    /// Call this before building a second core over the same `state_dir` — restoring a backup and
    /// the guard heal both do — because arti will not launch a second onion service while the first
    /// holds the lock. Dropping the core is not enough, and neither is *asking* the poller to stop:
    /// it drains relays off the core lock (§1.5.2), and each relay client on Tor holds an
    /// `Arc<TorClient>` and the runtime, so a poller inside a drain keeps the lock alive. The
    /// replacement client then runs **read-only** and cannot persist the guards a heal just picked,
    /// so the heal repeats forever.
    ///
    /// So: stop the poller, tear the transport down (which also aborts an in-flight relay dial —
    /// see [`TorTransport::make_relay_dialer`]), then **wait, bounded**, for the poller to exit.
    /// The wait is capped at [`POLLER_EXIT_TIMEOUT`] because this path also runs the duress wipe,
    /// where hanging is worse; on expiry it says so in the diagnostics and carries on.
    ///
    /// Idempotent; the core stays readable afterwards but can no longer send or receive.
    ///
    /// [`RelayClient`]: crate::relay_client::RelayClient
    /// [`TorTransport::make_relay_dialer`]: crate::transport::tor::TorTransport::make_relay_dialer
    pub fn shutdown(&self) {
        shutdown_core(&self.inner, self.poller.as_ref());
    }

    /// Send the entries an API call queued and is waiting on ([`Node::take_caller_outbox`]), with
    /// the lock released, then record what happened. `Err` if any of them reached neither the peer
    /// nor a relay — what the call used to return when it dialled inline, under the lock.
    fn send_for_caller(&self, sends: Vec<crate::node::Outbound>) -> Result<()> {
        self.send_for_caller_reached(sends).map(|_| ())
    }

    /// [`send_for_caller`](Self::send_for_caller), also saying whether every frame reached the peer
    /// or a relay. A miss to a peer with no relay route is held, not an error, but a caller that
    /// repeats its own frame (the QR key request) wants to know, to try again soon.
    fn send_for_caller_reached(&self, sends: Vec<crate::node::Outbound>) -> Result<bool> {
        if sends.is_empty() {
            return Ok(true);
        }
        let finished = crate::node::run_outbox(sends);
        let failed = finished.iter().any(|f| f.caller_failed());
        let reached = !finished
            .iter()
            .any(|f| matches!(f.delivery, crate::node::Delivery::Failed));
        let affected = {
            let mut g = self.lock();
            let affected = g.me.apply_outbound(finished);
            g.save_soon();
            affected
        };
        if !affected.is_empty() {
            emit_chats("message", affected);
        }
        if failed {
            anyhow::bail!("peer offline and no relay accepted the message");
        }
        Ok(reached)
    }

    /// Acquire the inner lock, **recovering from poisoning** (§1.5.3): a thread that panicked while
    /// holding it must not make every later FFI call panic too. One operation may have left partial
    /// state behind, which is far better than a core that answers nothing until restart.
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run one poll cycle. Used by tests of the real flow; harmless otherwise.
    #[flutter_rust_bridge::frb(ignore)]
    pub fn poll_once(&self) -> Result<()> {
        self.lock().drive(true)
    }

    /// This device's public identity handle.
    pub fn identity(&self) -> Identity {
        Identity {
            id: self.lock().me.identity_id(),
        }
    }

    /// Whether this device's address is published/reachable yet. On Tor it is `false` for the
    /// ~1–3 min after launch while the onion descriptor (re)publishes — the UI shows a "still
    /// publishing, others can't pair yet" banner until this is `true`.
    pub fn onion_ready(&self) -> bool {
        self.lock().me.onion_published()
    }

    /// Whether the **direct** onion-to-onion path looks wedged: several sends in a row have failed
    /// to reach a peer and none has succeeded this run.
    ///
    /// The companion to [`onion_ready`](Self::onion_ready), which only asks whether *our* service
    /// published: a device can publish perfectly while every circuit it builds to anyone else dies
    /// in its guard set, and then every message silently goes by relay.
    pub fn direct_path_wedged(&self) -> bool {
        self.lock().me.direct_path_wedged()
    }

    /// This device's address others dial (its `.onion` on a Tor transport).
    #[flutter_rust_bridge::frb(ignore)]
    pub fn address(&self) -> String {
        self.lock().me.address()
    }

    /// All current contacts.
    pub fn contacts(&self) -> Vec<Contact> {
        self.lock().me.contacts()
    }

    /// Messages for a contact, oldest first.
    pub fn messages(&self, contact_id: &str) -> Vec<ChatMessage> {
        self.lock().me.messages(contact_id)
    }

    /// The human-comparable **safety number** for a contact (12×5 digits, identical on both
    /// devices) — compare it out-of-band to confirm no MITM on pairing (key-verification design).
    pub fn safety_number(&self, contact_id: &str) -> Result<String> {
        self.lock().me.safety_number(contact_id)
    }

    /// The raw safety fingerprint (base64url) to render as a QR for scan-to-verify.
    pub fn safety_qr(&self, contact_id: &str) -> Result<String> {
        self.lock().me.safety_qr(contact_id)
    }

    /// Compare a scanned safety-QR payload against this contact; on a match, mark verified and
    /// persist. Returns whether it matched.
    pub fn verify_safety_qr(&self, contact_id: &str, scanned: String) -> Result<bool> {
        let mut g = self.lock();
        let matched = g.me.verify_safety_qr(contact_id, &scanned)?;
        if matched {
            g.save();
            emit("contacts");
        }
        Ok(matched)
    }

    /// Set the contact's verified flag (after comparing the safety number by hand) and persist.
    pub fn set_verified(&self, contact_id: &str, verified: bool) {
        let mut g = self.lock();
        g.me.set_verified(contact_id, verified);
        g.save();
        emit("contacts");
    }

    /// Our relay list, in order (`docs/design/optional-relay.md` §2): where we receive offline
    /// mail. Empty = direct only.
    pub fn relay_list(&self) -> Vec<RelayListEntry> {
        self.lock()
            .me
            .relay_list()
            .into_iter()
            .map(|e| match e {
                crate::node::RelayEntry::NightDrop => RelayListEntry {
                    nightdrop: true,
                    onion: String::new(),
                },
                crate::node::RelayEntry::Onion(onion) => RelayListEntry {
                    nightdrop: false,
                    onion,
                },
            })
            .collect()
    }

    /// Replace our relay list. At most [`RelayFeatures::max_relays`] entries; blank and repeated
    /// onions are dropped. Contacts are told the new set (E2E), a removed relay is still drained
    /// for 24 h, and an empty list makes this device direct only. Persists at once; the frames go
    /// out through the outbox, so this never waits on Tor.
    pub fn set_relay_list(&self, entries: Vec<RelayListEntry>) -> Result<()> {
        let list = relay_entries(entries);
        let mut distinct: Vec<&crate::node::RelayEntry> = Vec::new();
        for e in &list {
            if !distinct.contains(&e) {
                distinct.push(e);
            }
        }
        if distinct.len() > crate::node::MAX_RELAYS {
            anyhow::bail!("at most {} relays", crate::node::MAX_RELAYS);
        }
        {
            let mut g = self.lock();
            g.me.set_relay_list(list);
            g.save();
        }
        self.lock().me.announce_relay_set();
        emit("contacts");
        Ok(())
    }

    /// What our relay list allows (`docs/design/optional-relay.md` §6).
    pub fn relay_features(&self) -> RelayFeatures {
        let g = self.lock();
        let direct_only = g.me.direct_only();
        RelayFeatures {
            direct_only,
            short_codes: !g.me.rendezvous_relays().is_empty(),
            server_backup: g.me.uses_nightdrop_relay(),
            cover_traffic: !direct_only,
            max_relays: crate::node::MAX_RELAYS as u32,
        }
    }

    /// Generate this device's **access key** for a PRIVATE relay (restricted discovery, §3.2).
    /// Returns the public `descriptor:x25519:…` string to give the relay operator, who runs
    /// `nightdrop-relay authorize-client <name> <key>`; arti presents the private half whenever
    /// this device dials that relay. Asking again returns the same key, kept in the sealed store.
    /// Only meaningful on the Tor transport; harmless for a public relay.
    pub fn create_relay_access_key(&self, relay_onion: String) -> Result<String> {
        let onion = relay_onion.trim();
        let mut g = self.lock();
        let key = match g.me.relay_access_key(onion) {
            Some(result) => result?,
            None => anyhow::bail!("relay access keys require the Tor transport"),
        };
        g.save();
        Ok(key)
    }

    /// Keep a signing key a manifest rotated to (`keyroll.rs`), so an older one is refused from now on.
    fn remember_update_key(&self, moved: Option<crate::keyroll::Trust>) {
        if let Some(trust) = moved {
            crate::diag!(
                "update: the signing key was rotated (sequence {})",
                trust.seq
            );
            let mut g = self.lock();
            g.me.update_key = Some(trust);
            g.save();
        }
    }

    /// Ask our onion site whether a newer release exists (`crate::update`).
    ///
    /// `None` means **no answer, say nothing**: either this transport has no anonymized path, or
    /// the site did not respond. Both are silence, never a warning — a user taught to dismiss
    /// update notices will dismiss the one that matters.
    ///
    /// Pass the app's own version (the pubspec string, `"0.2.0+416"`, is fine — the build suffix is
    /// ignored). Call it at most daily; it is a network round trip, not a getter.
    pub fn check_for_update(&self, current_version: String) -> Option<AppUpdate> {
        // Take a transport handle under the lock, then DROP the lock before any network I/O. A
        // Tor fetch bounded at 30s would otherwise pin the core lock for 30s and freeze every
        // other FFI call and the poller behind it (§6).
        let (transport, learned) = {
            let g = self.lock();
            (g.me.transport_handle(), g.me.update_key.clone())
        };
        match crate::update::check_trusting(transport.as_ref(), &current_version, learned.as_ref())
        {
            Ok(Some((s, moved))) => {
                self.remember_update_key(moved);
                Some(AppUpdate {
                    current: s.current,
                    latest: s.latest,
                    update_available: s.update_available,
                })
            }
            // Site down, Tor slow, malformed JSON, or a transport that cannot fetch anonymously.
            // All the same to the user: nothing to report.
            Ok(None) => None,
            Err(e) => {
                crate::diag!("update check failed (ignored): {e:#}");
                None
            }
        }
    }

    /// Download the published build **for this device** over Tor and write it to `dest_path`,
    /// verifying its SHA-256 against the manifest first. Returns the byte count.
    ///
    /// Which build is not a parameter on purpose: it comes from
    /// [`update::native_build`](crate::update::native_build), which reads the OS and architecture
    /// this core was compiled for — the Android APK for this ABI, the AppImage on Linux, the
    /// installer on Windows. The caller cannot know better, and getting it wrong produces a build
    /// that will not install (or, on a PC, an Android APK) after a download of minutes.
    ///
    /// Nothing is installed or run: the file is handed to the user, who chooses. Android verifies
    /// the signature itself and refuses to replace Night Drop with anything not signed by our
    /// release key, so the app never becomes the thing that decides what code runs.
    ///
    /// Slow by nature — tens of megabytes over Tor — so call it off the UI path and expect it to
    /// take minutes on a poor circuit.
    ///
    /// Single-flight: a second call while one runs is refused. Both would stream into the same
    /// hash-keyed scratch file, and the loser would keep writing into the build after the winner
    /// verified and published it (`update::part_path`). The Dart side joins a running download
    /// instead of calling twice; this makes the property hold whoever the caller is.
    pub fn download_update(&self, dest_path: String) -> Result<u64> {
        static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        struct Running;
        impl Drop for Running {
            fn drop(&mut self) {
                RUNNING.store(false, std::sync::atomic::Ordering::Release);
            }
        }
        if RUNNING.swap(true, std::sync::atomic::Ordering::AcqRel) {
            anyhow::bail!("an update download is already running");
        }
        let _running = Running;
        // Same rule as check_for_update, and it matters far more here: this can run for minutes.
        // Holding the core lock across it would freeze the entire app for the whole download.
        let transport = self.lock().me.transport_handle();
        let Some(fetched) = transport.onion_get(
            crate::update::UPDATE_ONION,
            crate::update::UPDATE_PORT,
            crate::update::MANIFEST_PATH,
        ) else {
            anyhow::bail!("this transport cannot fetch anonymously");
        };
        let learned = self.lock().me.update_key.clone();
        let (manifest, moved) =
            crate::update::parse_manifest_trusting(&fetched?, learned.as_ref())?;
        self.remember_update_key(moved);
        // The manifest is fetched again here, so a check that saw a newer release proves nothing
        // about this one. A host replaying an older signed manifest would otherwise hand a desktop
        // user an old, perhaps vulnerable, genuinely signed build (Android refuses a downgrade
        // itself). Only strictly newer than what is running, and nothing if that is unknown.
        let current = self.lock().me.app_version().map(str::to_string);
        crate::update::ensure_newer(current.as_deref(), &manifest.latest)?;
        crate::update::download(
            transport.as_ref(),
            &manifest,
            crate::update::native_build(),
            std::path::Path::new(&dest_path),
            &emit_progress,
        )
    }

    /// Health of each of our advertised extra relays (#17), as of the last relay poll: `(address,
    /// reachable)`. A relay that stops answering our mailbox drain (e.g. a self-hosted one that
    /// went down) reports `reachable = false`, so the UI can warn the user and suggest adding a
    /// backup relay. A not-yet-polled relay reports `true` (optimistic).
    pub fn relay_health(&self) -> Vec<RelayHealth> {
        self.lock()
            .me
            .relay_health()
            .into_iter()
            .map(|(address, reachable)| RelayHealth { address, reachable })
            .collect()
    }

    /// Contacts whose inbound chat request awaits the user's approval (§5).
    pub fn incoming_requests(&self) -> Vec<Contact> {
        self.lock().me.pending_authorizations()
    }

    /// Create a pairing invite: a `slot-secret-words` short code plus a QR payload that
    /// embeds our address and a real pre-key bundle (§5a). In demo mode it also simulates
    /// a peer joining, producing a request to approve.
    pub fn create_invite(&self) -> Result<PairingInvite> {
        let mut g = self.lock();
        let bundle = g.me.publish_bundle();
        let mut qr_payload = qr_link(&g.me.address(), &bundle);
        // A pass for our onion (`optional-relay.md` §5): lets the joiner's Hello through even once
        // our onion admits only contacts. Single-use, and gone in a day if nobody scans it.
        if let Some(ck) = g.me.issue_pass(&bundle.one_time_key) {
            qr_payload.push_str(&format!("&ck={ck}"));
        }
        let short_code = random_short_code();
        // Remember the code so an approval can echo it back to the joiner (§5).
        g.me.set_last_invite_code(short_code.clone());
        {
            let inner = &mut *g;
            if let Some(demo) = inner.demo.as_mut() {
                demo.simulate_join(&mut inner.me, &bundle)?;
                emit("request");
            }
        }
        g.save(); // publishing a bundle consumed a one-time key — persist the account
        Ok(PairingInvite {
            short_code,
            qr_payload,
        })
    }

    /// Join from a scanned QR payload (pre-authorized, §5a):
    /// `nightdrop://pair?addr=...&ik=...&otk=...`. Opens a session and sends the Hello. This
    /// is the relay-free pairing path used over Tor (the QR carries the inviter's `.onion`).
    pub fn connect_via_qr(&self, payload: &str) -> Result<Contact> {
        // Mail and chat apps wrap a long link. No field contains whitespace, so it is all removed.
        let payload: String = payload.split_whitespace().collect();
        let payload = payload.as_str();
        let (addr, mut bundle) = parse_invite(payload)?;
        let invite = parse_invite_extras(payload);
        // A QR carries only the hash of the inviter's ML-KEM key: fetch the key and check it before
        // anything is spent. Never a classical fallback: no key, no join.
        if bundle.pq_key.is_none() {
            if let Some(hash) = invite_param(payload, "pqh") {
                if let Some(contact) = self.same_qr_join(&bundle.one_time_key) {
                    return Ok(contact);
                }
                bundle.pq_key =
                    Some(self.fetch_pq_key(&addr, &bundle, invite.pass.as_ref(), hash)?);
            }
        }
        let otk = bundle.one_time_key.clone();
        let (contact, sends) = {
            let mut g = self.lock();
            let contact_id = match g.me.connect_with_invite(&addr, &bundle, invite) {
                Ok(id) => id,
                Err(e) => {
                    g.me.cancel_pq_key_request(&otk);
                    return Err(e);
                }
            };
            g.me.finish_qr_join(&otk, &contact_id);
            // The recipient must accept before anything is delivered (they always require
            // approval, §5), just like a short-code join — show the waiting notice until we hear
            // back (cleared on the approval signal or the first received message).
            g.me.note_awaiting_approval(&contact_id);
            g.save(); // new chat (and a consumed session) — persist
            let contact =
                g.me.contacts()
                    .into_iter()
                    .find(|c| c.id == contact_id)
                    .ok_or_else(|| anyhow::anyhow!("chat not created"))?;
            (contact, g.me.take_caller_outbox())
        };
        // The Hello is held and retried by the poller (`pending_control`), so a cold Tor does not
        // fail the join; anything else this call queued for its caller is sent here, off the lock.
        self.send_for_caller(sends)?;
        Ok(contact)
    }

    /// A join of this QR already under way (the code scanned again while it connects) or done: wait
    /// for it and return its chat. `None` if there is none, or it failed, so this scan joins afresh.
    /// Without this a second scan started its own fetch, the first took the key, and the second
    /// waited out [`PQ_KEY_WAIT`] to report "Couldn't reach" for a pairing that had worked.
    fn same_qr_join(&self, otk: &str) -> Option<Contact> {
        let deadline = std::time::Instant::now() + PQ_KEY_WAIT + Duration::from_secs(5);
        loop {
            {
                let g = self.lock();
                if let Some(id) = g.me.qr_joined(otk) {
                    return g.me.contacts().into_iter().find(|c| &c.id == id);
                }
                if !g.me.pq_fetch_pending(otk) || std::time::Instant::now() >= deadline {
                    return None;
                }
            }
            thread::sleep(Duration::from_millis(250));
        }
    }

    /// Ask the inviter for the ML-KEM key a QR invite names by its hash (`pqh=`), and wait for it
    /// (`docs/design/post-quantum.md` §4.3). The answer is a dial back to our onion, so it can take
    /// a while; the request is repeated in case one went nowhere. Runs without the core lock held,
    /// so the poller can take the answer in.
    fn fetch_pq_key(
        &self,
        addr: &str,
        bundle: &PreKeyBundle,
        pass: Option<&[u8; 32]>,
        hash: &str,
    ) -> Result<String> {
        let otk = &bundle.one_time_key;
        let request = self.lock().me.pq_key_request(addr, bundle, pass, hash);
        let deadline = std::time::Instant::now() + PQ_KEY_WAIT;
        let mut next_send = std::time::Instant::now();
        loop {
            let now = std::time::Instant::now();
            if now >= next_send {
                next_send = now + PQ_KEY_RESEND;
                let (queued, sends) = {
                    let mut g = self.lock();
                    let queued =
                        g.me.send_pq_key_request(addr, &bundle.identity_key, &request);
                    (queued, g.me.take_caller_outbox())
                };
                let reached = queued.and_then(|()| self.send_for_caller_reached(sends));
                if !matches!(reached, Ok(true)) {
                    // A failed dial has already cost PEER_DIAL_TIMEOUT: try again soon rather than
                    // sit out the rest of the slot.
                    crate::diag!(
                        "pair: post-quantum key request did not get through; retrying soon"
                    );
                    next_send = std::time::Instant::now() + PQ_KEY_RETRY;
                }
            }
            // Bound first: in the `if let` itself the guard would live through the block, and the
            // cancel below would lock again (deadlock).
            let arrived = self.lock().me.take_pq_key(otk);
            // `receive_pq_key` keeps only the key the invite's hash names.
            if let Some(pq) = arrived {
                return Ok(pq);
            }
            if std::time::Instant::now() >= deadline {
                let mismatched = self.lock().me.pq_key_mismatched(otk);
                self.lock().me.cancel_pq_key_request(otk);
                if mismatched {
                    anyhow::bail!(
                        "The other device sent a security key that doesn't match its QR code, so \
                         pairing was stopped. Create a new invite and scan it again."
                    );
                }
                anyhow::bail!(
                    "Couldn't reach the other device to finish pairing. Keep Night Drop open on \
                     both devices, check they're online, then scan the code again. If it keeps \
                     failing, ask them for a new invite."
                );
            }
            thread::sleep(Duration::from_millis(250));
        }
    }

    /// Create a short-code invite via the rendezvous mailbox (§5b/§5c). Returns the full
    /// `slot-secret-words` code to read out; the secret never reaches the relay. Returns
    /// immediately — the background poller completes the interactive SPAKE2 handshake with a
    /// joiner (`node::service_invites`), so this device must stay reachable meanwhile.
    pub fn create_short_code_invite(&self) -> Result<String> {
        let slot = random_slot();
        let secret = random_secret_words();
        let code = format!("{slot}-{secret}");
        let mut g = self.lock();
        g.me.stage_short_code_invite(&slot, &secret, SHORT_CODE_TTL)?;
        // Remember the code so the approval signal can echo it back to the joiner (§5).
        g.me.set_last_invite_code(code.clone());
        g.save();
        RELAY_POLL_NOW.store(true, std::sync::atomic::Ordering::Relaxed); // answer joiners promptly
        Ok(code)
    }

    /// Join a chat from a `slot-secret-words` short code (§5b): run the interactive SPAKE2
    /// handshake through the rendezvous, then open a session toward the inviter. The handshake
    /// blocks on relay round-trips, so it runs **without** the core lock held; only the brief
    /// identity-mutating steps (relay lookup, session open) take the lock.
    pub fn join_via_short_code(&self, code: &str) -> Result<Contact> {
        // Codes are generated in lowercase (slot alphabet and words alike), so a keyboard's
        // auto-capitalised first letter or stray spaces must not turn the right code into a wrong
        // one — and spend one of the inviter's three guesses doing it.
        let code = code.trim().to_ascii_lowercase();
        let (slot, secret) = code
            .split_once('-')
            .ok_or_else(|| anyhow::anyhow!("malformed short code"))?;
        // Snapshot the rendezvous relay set (primary + our extras, §3.1) under a brief lock, then
        // release it for the blocking handshake, which broadcasts across the whole set.
        let relays = self.lock().me.rendezvous_relays();
        if relays.is_empty() {
            anyhow::bail!("short codes need a relay; with direct only, add contacts by QR code");
        }
        let payload =
            crate::node::run_join_handshake(&relays, slot, secret, SHORT_CODE_JOIN_TIMEOUT)?;
        let (contact, sends) = {
            let mut g = self.lock();
            let contact = g.me.connect_from_invite_payload(&payload)?;
            // Short-code pairing needs the inviter to accept before anything is delivered — show
            // a notice until we hear back (cleared on approval or the first received message).
            g.me.note_awaiting_approval(&contact.id);
            g.save();
            (contact, g.me.take_caller_outbox())
        };
        // The Hello is held and retried by the poller (`pending_control`), so a cold Tor does not
        // fail the join; anything else this call queued for its caller is sent here, off the lock.
        self.send_for_caller(sends)?;
        Ok(contact)
    }

    /// Approve or decline a pending inbound request. On approval it becomes a contact.
    pub fn authorize(&self, contact_id: &str, accept: bool) -> Result<()> {
        let sends = {
            let mut g = self.lock();
            g.me.authorize(contact_id, accept)?;
            if !accept {
                if let Some(demo) = g.demo.as_mut() {
                    demo.drop_peer(contact_id);
                }
            }
            g.save();
            g.me.take_caller_outbox()
        };
        emit("contacts");
        // The approval itself, without the lock (§6): a peer dial, and a relay post if that fails.
        self.send_for_caller(sends)
    }

    /// Open a new chat against a fresh in-process peer (demo only): stands up a real `Node`
    /// over the in-memory network and performs the genuine bundle handshake. Errors on a real
    /// core, which has no demo harness — real chats are opened by pairing (QR / short code).
    pub fn open_chat(&self, _code: Option<String>) -> Result<Contact> {
        let mut g = self.lock();
        let inner = &mut *g;
        let demo = inner
            .demo
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("open_chat is only available in the in-process demo"))?;
        let contact_id = demo.open_chat(&mut inner.me)?;
        inner
            .me
            .contacts()
            .into_iter()
            .find(|c| c.id == contact_id)
            .ok_or_else(|| anyhow::anyhow!("chat not created"))
    }

    /// Send a message. In demo mode the reply is produced synchronously and returned; in
    /// real mode the reply arrives asynchronously via the poll loop + event stream.
    pub fn send_message(&self, contact_id: &str, text: &str) -> Result<Vec<ChatMessage>> {
        let mut g = self.lock();
        g.me.send(contact_id, text)?;
        if g.demo.is_some() {
            g.drive(false)?;
        }
        g.save();
        Ok(g.me.messages(contact_id))
    }

    /// Send a **burn message** (`docs/design/burn-messages.md`): it arrives blurred, and is
    /// deleted `burn_secs` after the recipient first reveals it — or after 24h if they never do.
    ///
    /// **Errors if the contact's build cannot burn**, and the caller must surface that rather
    /// than quietly sending a normal message. There are no read receipts here by design, so send
    /// time is the only moment anyone can learn the feature would not have worked.
    ///
    /// Not a security control. The recipient can screenshot or photograph the screen, exactly as
    /// with any other message — `SECURITY.md`'s rule that the UI must never imply otherwise
    /// applies here too.
    pub fn send_burn_message(
        &self,
        contact_id: &str,
        text: &str,
        burn_secs: u64,
    ) -> Result<Vec<ChatMessage>> {
        let mut g = self.lock();
        g.me.send_burn(contact_id, text, burn_secs)?;
        if g.demo.is_some() {
            g.drive(false)?;
        }
        g.save();
        Ok(g.me.messages(contact_id))
    }

    /// Send an attachment as a **burn message** (see [`send_burn_message`](Self::send_burn_message)).
    ///
    /// No thumbnail is sent: a preview of a message that has not been revealed would give away
    /// the very thing being withheld. The recipient sees a hidden tile until they open it.
    pub fn send_burn_media(
        &self,
        contact_id: &str,
        data: Vec<u8>,
        mime: String,
        kind: String,
        burn_secs: u64,
    ) -> Result<Vec<ChatMessage>> {
        let mut g = self.lock();
        g.me.send_burn_media(contact_id, &data, &mime, &kind, burn_secs)?;
        g.save();
        Ok(g.me.messages(contact_id))
    }

    /// Turn **burn-view receipts** on or off. Off by default, and deliberately the recipient's
    /// choice: it is their reading behaviour being disclosed.
    ///
    /// With it on, opening a burn message tells the sender, so their copy goes at that moment
    /// instead of living out its 24h. Note that the early deletion **is** the disclosure — a
    /// sender watching their own copy vanish learns when it was read whether or not any UI says
    /// so, which is why this is opt-in rather than silent.
    ///
    /// Nothing depends on the receipt arriving: the 24h horizon remains the guarantee.
    pub fn set_burn_receipts(&self, enabled: bool) -> Result<()> {
        self.lock().me.set_burn_receipts(enabled);
        Ok(())
    }

    /// Whether burn-view receipts are on.
    pub fn burn_receipts_enabled(&self) -> Result<bool> {
        Ok(self.lock().me.burn_receipts_enabled())
    }

    /// The recipient revealed a burn message at `viewed_at` (unix seconds, 0 = now): start its
    /// countdown from there. Pass the moment the UI showed it, so the deletion clock and the
    /// countdown on screen share one start. Idempotent — reopening a chat does not restart a clock
    /// that is already running.
    pub fn mark_burn_viewed(
        &self,
        contact_id: &str,
        msg_id: &str,
        viewed_at: u64,
    ) -> Result<Vec<ChatMessage>> {
        let (history, sends) = {
            let mut g = self.lock();
            if g.me.mark_burn_viewed(contact_id, msg_id, viewed_at) {
                g.save();
            }
            (g.me.messages(contact_id), g.me.take_detached_sends())
        };
        // The opt-in view receipt is a Tor dial, and on failure a relay post — seconds at best.
        // Off the lock and off this call, so neither the reveal nor anything else waits on it.
        if !sends.is_empty() {
            thread::spawn(move || {
                for s in sends {
                    s.execute();
                }
            });
        }
        Ok(history)
    }

    /// Send an image/video attachment (E2E-encrypted, sealed at rest). `kind` is
    /// "image"/"video", `mime` like "image/jpeg". Capped at 100 MB.
    pub fn send_media(
        &self,
        contact_id: &str,
        data: Vec<u8>,
        mime: String,
        kind: String,
        thumb: Vec<u8>,
    ) -> Result<()> {
        let mut g = self.lock();
        g.me.send_media(contact_id, &data, &mime, &kind, &thumb)?;
        g.save();
        Ok(())
    }

    /// Decrypt and return an attachment's bytes (for inline image display).
    pub fn media_bytes(&self, media_id: &str) -> Result<Vec<u8>> {
        self.lock().me.media_bytes(media_id)
    }

    /// Decrypt an attachment to a temp file and return its path (to open a video/file in the
    /// system player without copying the bytes back through the bridge).
    pub fn media_to_file(&self, media_id: &str, ext: String) -> Result<String> {
        self.lock().me.media_to_file(media_id, &ext)
    }

    /// Begin an encrypted backup: build the blob, hold it pending, and return the
    /// **recovery password to show once** (§7). Randomly generated, never persisted; losing
    /// it loses the backup. `full` picks the content matrix (#7): `true` = Full (history +
    /// media included), `false` = Lite (identity + onion + contacts + sessions only). The UI
    /// shows the password for acknowledgment, then calls [`save_backup`](Self::save_backup).
    pub fn create_backup(&self, full: bool) -> Result<String> {
        let mut g = self.lock();
        let password = crate::storage::random_password();
        let blob = g.me.backup_with_mode(&password, full)?;
        g.pending_backup = Some(blob);
        // Mark every chat backed up (#7) and, for a Full backup, tell each peer so they see the
        // transparency warning. Persist the flags so they survive a restart.
        let ids: Vec<String> = g.me.contacts().into_iter().map(|c| c.id).collect();
        g.me.mark_backed_up(&ids, full);
        g.save();
        Ok(password)
    }

    /// Write the backup prepared by [`create_backup`](Self::create_backup) to `path` (the
    /// location chosen by the user after acknowledging the password, §7).
    pub fn save_backup(&self, path: String) -> Result<()> {
        let mut g = self.lock();
        let blob = g
            .pending_backup
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("no backup prepared; create one first"))?;
        // Cleared only once written: the password was shown once already, so a failed write (a
        // full disk, a revoked folder) must leave the prepared backup there to retry, not lose it.
        std::fs::write(&path, blob)?;
        g.pending_backup = None;
        Ok(())
    }

    /// Return the prepared backup blob (already password-encrypted) so the UI can hand it to
    /// the OS file picker — needed on Android, where the app can only write to a user-chosen
    /// location (Documents/Downloads) via the Storage Access Framework, not a private path.
    /// Leaves the pending blob in place so a cancelled save can be retried.
    pub fn backup_bytes(&self) -> Result<Vec<u8>> {
        self.lock()
            .pending_backup
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no backup prepared; create one first"))
    }

    /// Begin a **single-chat scoped backup** (#8): prepare a blob carrying only `contact_id`'s
    /// chat (history + media if `full`) and return the one-time recovery password. Held pending
    /// exactly like [`create_backup`](Self::create_backup) — acknowledge the password, then
    /// [`save_backup`](Self::save_backup) / [`backup_bytes`](Self::backup_bytes) to write it.
    pub fn create_chat_backup(&self, contact_id: &str, full: bool) -> Result<String> {
        let mut g = self.lock();
        let password = crate::storage::random_password();
        let blob = g.me.backup_chat(contact_id, &password, full)?;
        g.pending_backup = Some(blob);
        g.me.mark_backed_up(&[contact_id.to_string()], full);
        g.save();
        Ok(password)
    }

    /// Report a **screenshot** of this chat (#1) — log it locally and tell the peer.
    /// Fire-and-forget from the UI's point of view; a chat that no longer exists is ignored.
    ///
    /// Called only where blocking is off (it is on by default on Android) or impossible. Only
    /// Android 14+ can detect a screenshot, so a peer's silence proves nothing — the UI must not
    /// imply otherwise.
    pub fn report_screenshot(&self, contact_id: String) -> Result<()> {
        let mut g = self.lock();
        g.me.report_screenshot(&contact_id);
        g.save();
        Ok(())
    }

    /// Report that this device's screen is being recorded while the chat with `contact_id` is open
    /// (Android 15+ can tell; call once per recording). Same delivery and caveats as
    /// [`report_screenshot`](Self::report_screenshot).
    pub fn report_screen_recording(&self, contact_id: String) -> Result<()> {
        let mut g = self.lock();
        g.me.report_screen_recording(&contact_id);
        g.save();
        Ok(())
    }

    /// Tell the core which Night Drop version this is (the pubspec form, `"0.2.0+416"`), so it can
    /// announce it to contacts (`Frame::Version`). Until this is called nothing is announced. Safe
    /// to call on every launch.
    pub fn set_app_version(&self, version: String) -> Result<()> {
        self.lock().me.set_app_version(&version);
        Ok(())
    }

    /// Tell peers whether this device can report screenshots at all (#1).
    ///
    /// `visible` is what the platform can actually do — Android 14+ only. It goes to the PEER, not
    /// to us: we already know when we take a screenshot. The party who needs it is the one deciding
    /// what to send, because on a device that cannot report captures the peer's silence means
    /// nothing, and silence reading as "nothing happened" is a guarantee this app does not make.
    ///
    /// Safe to call on every launch: a chat is sent the value only when it differs from what
    /// that chat confirmed.
    pub fn set_capture_reporting(&self, visible: bool) -> Result<()> {
        let mut g = self.lock();
        g.me.announce_captures(visible);
        g.save();
        Ok(())
    }

    /// Allow screenshots in this chat on this phone although the contact blocks them, or block them
    /// again. The contact is told either way. No-op if nothing changes.
    pub fn set_capture_override(&self, contact_id: String, allow: bool) -> Result<()> {
        let mut g = self.lock();
        if g.me.set_capture_override(&contact_id, allow) {
            g.save();
        }
        Ok(())
    }

    /// Turn "Also connect on the same Wi-Fi" on or off for one chat (`docs/design/nearby.md`). Off by
    /// default: it shows the contact this device's local address, and anyone on that network that
    /// the two devices talk. The contact is told; the local path is used once they turn it on too.
    pub fn set_nearby(&self, contact_id: String, enabled: bool) -> Result<()> {
        let mut g = self.lock();
        if g.me.set_nearby(&contact_id, enabled) {
            g.save();
        }
        Ok(())
    }

    /// The device's network interfaces, as `"name=ipv4"` strings (Dart's `NetworkInterface.list`),
    /// for Nearby: the core announces the best one — Wi-Fi or this phone's own hotspot, never
    /// mobile data or a VPN — and recognises a contact on any of them. Malformed entries are
    /// skipped; at most 64 are kept. Cheap; call it whenever the interfaces may have changed.
    pub fn set_local_addresses(&self, interfaces: Vec<String>) -> Result<()> {
        let parsed: Vec<(String, std::net::Ipv4Addr)> = interfaces
            .iter()
            .filter_map(|e| {
                let (name, ip) = e.rsplit_once('=')?;
                Some((name.chars().take(64).collect(), ip.trim().parse().ok()?))
            })
            .take(64)
            .collect();
        self.lock().me.set_local_addresses(parsed);
        Ok(())
    }

    /// Tell the core whether this device blocks captures ("Block screenshots"), so contacts' apps
    /// block them too while our chat is open there. Safe to call on every launch and on each change:
    /// a chat is sent the value only when it differs from what that chat confirmed.
    pub fn set_capture_block(&self, blocked: bool) -> Result<()> {
        let mut g = self.lock();
        g.me.announce_block(blocked);
        g.save();
        Ok(())
    }

    /// Merge a scoped backup file at `path` into the **current** identity (#8): add the chat(s)
    /// it carries without disturbing our identity or any active session (existing chats only
    /// gain missing history). Returns how many messages were merged.
    pub fn merge_backup(&self, path: String, password: String) -> Result<u32> {
        let blob = std::fs::read(&path)?;
        let mut g = self.lock();
        let added = g.me.merge_from_backup(&blob, &password)?;
        g.save();
        emit("contacts");
        Ok(added as u32)
    }

    /// Enable an **opt-in server backup** (§7c invariant): post an opaque, password-encrypted
    /// backup blob to the relay for `ttl_hours` (clamped to 1..=36; default 24). The recovery
    /// `password` is randomly generated here, returned to be shown **once**, and never
    /// persisted — the relay never sees it. The returned exact expiry drives the acknowledgment
    /// screen the invariant requires. Losing the password loses the backup, by design.
    pub fn create_server_backup(&self, ttl_hours: u64, full: bool) -> Result<ServerBackupInfo> {
        let hours = ttl_hours.clamp(1, 36);
        let password = crate::storage::random_password();
        // Build under the lock, post without it: the post is a Tor round trip (§6).
        let (relay, (handle, blob, ttl)) = {
            let g = self.lock();
            // On the Night Drop relay, where a new device looks for it (`optional-relay.md` §6).
            if !g.me.uses_nightdrop_relay() {
                anyhow::bail!("server backup uses the Night Drop relay, which is not in your list");
            }
            let relay =
                g.me.relay_client()
                    .ok_or_else(|| anyhow::anyhow!("server backup needs a relay (Tor mode)"))?;
            let parts =
                g.me.server_backup_parts(&password, Some(Duration::from_secs(hours * 3600)), full)?;
            (relay, parts)
        };
        relay.post(&handle, &blob, ttl)?;
        // The blob is posted, so mark the chats backed up (#7) + notify peers of a Full backup.
        let mut g = self.lock();
        let ids: Vec<String> = g.me.contacts().into_iter().map(|c| c.id).collect();
        g.me.mark_backed_up(&ids, full);
        g.save();
        Ok(ServerBackupInfo {
            password,
            expires_at_secs: now_secs() + hours * 3600,
        })
    }

    /// Peer-facing logout (#7 / §11.6): tell the peer of every **un-backed** chat that it's
    /// closed (so their mail isn't lost to a since-deleted identity), leave backed-up chats
    /// silent (their mail queues until we restore within 24h), and clear all chats. The app
    /// then wipes the local state file + secure key. Call **before** deleting local files.
    ///
    /// Returns the number of un-backed chats whose "chat deleted" notice we could **not** get out
    /// (neither queued on a relay nor sent directly), so the UI can warn "some contacts may not
    /// have been notified" (§1.3). `0` means every notice was queued/sent.
    pub fn logout(&self) -> u32 {
        let mut g = self.lock();
        let failed = g.me.logout();
        emit("contacts");
        failed as u32
    }

    /// [`logout`](Self::logout) for the **duress wipe** (#3): same teardown, but *every* live chat
    /// is told, not just un-backed ones, since no restore is coming. The notice is the ordinary
    /// "chat deleted" — never anything that identifies this as a duress event.
    ///
    /// Best-effort by design. The caller must wipe regardless of the count returned: a wipe that
    /// can be prevented by taking the phone off the network is not a wipe.
    pub fn duress_logout(&self) -> u32 {
        let mut g = self.lock();
        let failed = g.me.duress_logout();
        emit("contacts");
        failed as u32
    }

    /// Delete a chat: signal the peer (who then sees a "chat deleted" notice) and
    /// remove it locally. Creating a new chat is required to talk again.
    pub fn delete_chat(&self, contact_id: &str) -> Result<()> {
        let mut g = self.lock();
        g.me.delete_chat(contact_id)?;
        if let Some(demo) = g.demo.as_mut() {
            demo.drop_peer(contact_id);
        }
        g.save();
        emit("contacts");
        Ok(())
    }

    /// Edit the text of one of our own messages (`msg_id` from [`ChatMessage`]). Allowed
    /// within 15 minutes of sending, or at any time while the message is still queued on
    /// the relay (the peer never saw it — the queued blob is recalled and replaced).
    /// The message is marked `edited`; the peer's copy updates via an E2E edit frame.
    pub fn edit_message(&self, contact_id: &str, msg_id: &str, text: &str) -> Result<()> {
        // Three steps so no network round runs under the lock (§6): check and edit locally, recall
        // any still-queued relay copies without the lock, then seal the frame the recall calls for.
        let plan = self.lock().me.begin_edit(contact_id, msg_id, text)?;
        let recalled = plan.map(|p| p.run());
        let sends = {
            let mut g = self.lock();
            g.me.finish_edit(contact_id, msg_id, text, recalled)?;
            g.save();
            g.me.take_caller_outbox()
        };
        emit_chats("message", vec![contact_id.to_string()]);
        self.send_for_caller(sends)
    }

    /// Unsend ("delete for both") one of our own messages (`msg_id` from [`ChatMessage`]).
    /// Same eligibility as [`edit_message`](Self::edit_message): within 15 minutes, or while
    /// still queued (then the relay blob is recalled so the peer never receives it). The
    /// message becomes a "deleted" tombstone (`kind == "deleted"`) on both sides.
    pub fn unsend_message(&self, contact_id: &str, msg_id: &str) -> Result<()> {
        // The same three steps as `edit_message`.
        let plan = self.lock().me.begin_unsend(contact_id, msg_id)?;
        let recalled = plan.map(|p| p.run());
        let sends = {
            let mut g = self.lock();
            g.me.finish_unsend(contact_id, msg_id, recalled)?;
            g.save();
            g.me.take_caller_outbox()
        };
        emit_chats("message", vec![contact_id.to_string()]);
        self.send_for_caller(sends)
    }

    /// Set the local user's display name within one chat (§4).
    pub fn set_my_name(&self, contact_id: &str, name: &str) -> Result<()> {
        let mut g = self.lock();
        g.me.set_my_name(contact_id, name)?;
        g.save();
        Ok(())
    }

    /// Give a contact a nickname that only you see (`contact-naming.md`). Never sent, so a peer
    /// can neither read it nor set it; empty clears it. This is the answer to a contact list of
    /// identical "Anon"s — the peer's own name is their choice, and may be missing or duplicated.
    pub fn set_local_name(&self, contact_id: &str, name: &str) -> Result<()> {
        let mut g = self.lock();
        g.me.set_local_name(contact_id, name)?;
        g.save();
        Ok(())
    }

    /// Toggle opt-in 24h server storage for a chat (§6).
    pub fn set_remote_storage(&self, contact_id: &str, enabled: bool) -> Result<()> {
        let mut g = self.lock();
        g.me.set_remote_storage(contact_id, enabled)?;
        g.save();
        Ok(())
    }

    /// Set a chat's disappearing-messages timer (`secs`, 0 = off). A shared setting: messages
    /// older than the timer are deleted on both devices, and the new value is synced to the
    /// peer. Common values: 3600 (1h), 86400 (1d), 604800 (1w).
    pub fn set_disappearing(&self, contact_id: &str, secs: u64) -> Result<()> {
        let sends = {
            let mut g = self.lock();
            g.me.set_disappearing(contact_id, secs)?;
            g.save();
            g.me.take_caller_outbox()
        };
        emit_chats("message", vec![contact_id.to_string()]);
        // Sent before returning, so a message typed next cannot overtake it (`Node::set_disappearing`).
        // Best-effort, as before: the change is already made locally, and a contact with no relay
        // route has it held for them.
        let _ = self.send_for_caller(sends);
        Ok(())
    }

    /// Tell the core the app moved to/from the background. Backgrounded, the poller slows
    /// down to conserve battery/data; foregrounded, it resumes snappy polling and does an
    /// immediate relay catch-up so queued offline mail appears right away.
    pub fn set_background(&self, background: bool) {
        BACKGROUND.store(background, std::sync::atomic::Ordering::Relaxed);
        // The held-queue retry cap is longer in the background (`optional-relay.md` §4).
        self.lock().me.set_background(background);
        if !background {
            RELAY_POLL_NOW.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// A fresh random 32-byte at-rest key (base64) for the persisted state file. Generated once
/// per device, stored in the OS secure store on the Dart side, and passed back to
/// [`new_tor`](NightdropCore::new_tor) on later launches to restore the saved state.
pub fn random_store_key() -> String {
    use base64::Engine as _;
    use zeroize::Zeroize as _;
    let mut key = [0u8; 32];
    rand::Rng::fill(&mut rand::thread_rng(), &mut key);
    let encoded = base64::engine::general_purpose::STANDARD.encode(key);
    key.zeroize(); // don't leave the raw key on the stack after it's been handed off as base64
    encoded
}

/// Whether this store's key is protected by a passphrase rather than sitting in the platform
/// keystore. `dir` is the same directory the state blob lives in.
pub fn store_is_locked(dir: String) -> bool {
    crate::storage::lock::is_locked(&dir)
}

/// Put the store key behind `passphrase`. The caller **must** then delete its keystore copy of
/// `key_b64`; leaving it there defeats the entire purpose, since the key would still be readable
/// without the passphrase.
///
/// A short PIN cannot be made safe here: an attacker holding the lock file tries every 4-6 digit
/// value offline regardless of the derivation cost. Only a passphrase with real entropy protects
/// an imaged device, and the UI must say so rather than implying otherwise.
pub fn set_store_passphrase(dir: String, key_b64: String, passphrase: String) -> Result<()> {
    let key = decode_store_key(&key_b64)?;
    crate::storage::lock::set_passphrase(&dir, &key, &passphrase)
}

/// What a secret presented at the lock screen turned out to be.
pub struct StoreUnlock {
    /// The **duress** secret (#3) was presented: the caller must wipe the identity, and `key_b64`
    /// is empty. Never true and non-empty at once — the duress secret yields no key, ever.
    pub duress: bool,
    /// The store key, base64, when this was the normal secret.
    pub key_b64: String,
}

/// Seconds before the lock screen may try another secret (0 = now). Wrong attempts are counted on
/// disk, beside the lock file, and from the fifth in a row each one starts a growing wait that holds
/// across app restarts (`storage::lock::wait_secs`). The screen shows it instead of "wrong PIN".
pub fn store_unlock_wait_secs(dir: String) -> u64 {
    crate::storage::lock::wait_secs(&dir)
}

/// Recover the store key from `secret`, base64-encoded for the Dart side to hand straight back to a
/// core constructor. Errors on a wrong secret without saying which part was wrong.
///
/// A **duress** secret (#3) returns `duress: true` instead of a key; the caller must then wipe (see
/// `docs/design/duress-wipe.md`). Both slots are always derived, so the two outcomes are
/// indistinguishable by timing to anyone watching the user unlock.
pub fn unlock_store_key(dir: String, secret: String) -> Result<StoreUnlock> {
    use base64::Engine as _;
    use zeroize::Zeroize as _;
    match crate::storage::lock::unlock(&dir, &secret)? {
        crate::storage::lock::Opened::Normal(mut key) => {
            let encoded = base64::engine::general_purpose::STANDARD.encode(key);
            key.zeroize();
            Ok(StoreUnlock {
                duress: false,
                key_b64: encoded,
            })
        }
        crate::storage::lock::Opened::Duress => Ok(StoreUnlock {
            duress: true,
            key_b64: String::new(),
        }),
    }
}

/// Arm (or replace) the **duress** secret (#3) — the second secret that wipes instead of opening.
/// Requires the normal secret, so an adversary who coerced one unlock cannot re-arm or disarm it.
///
/// The lock file is written so that an armed duress slot is **indistinguishable** from an unarmed
/// one, and the UI must never display which it is: showing it would mean persisting it, which is
/// the tell the design removes. Warn the user at this moment and nowhere else.
pub fn set_duress_secret(dir: String, passphrase: String, duress: String) -> Result<()> {
    crate::storage::lock::set_duress(&dir, &passphrase, &duress)
}

/// Disarm duress. Requires the normal secret. Succeeds whether or not anything was armed, so a
/// caller who has not proven they know the state cannot infer it from the outcome.
pub fn clear_duress_secret(dir: String, passphrase: String) -> Result<()> {
    crate::storage::lock::clear_duress(&dir, &passphrase)
}

/// Bridge validation, delegated to arti's own parser so the editor and the bootstrap can never
/// disagree about what a valid line is.
#[cfg(feature = "tor")]
use crate::transport::tor::check_bridge_line;

/// Without the Tor feature there is no parser to ask, so nothing is rejected. The shipped app is
/// always built with `tor`; this exists so the crate still compiles for the in-process demo and the
/// non-Tor tests, which never write bridges.
#[cfg(not(feature = "tor"))]
fn check_bridge_line(_line: &str) -> std::result::Result<(), String> {
    Ok(())
}

/// One rejected bridge line, with the parser's reason — shown back to the user rather than
/// silently dropped (`docs/design/android-bridges.md` §2).
pub struct RejectedBridge {
    pub line: String,
    pub reason: String,
}

/// Outcome of saving bridges: how many were accepted, and every line that wasn't.
pub struct BridgeSaveResult {
    pub accepted: u32,
    pub rejected: Vec<RejectedBridge>,
}

/// The bridge lines currently configured, as the user last saved them. Empty when none are set.
///
/// Bridges let the client reach Tor where the **public relay list** is IP-blocked. They are local
/// config and never leave the device — which bridges you use is exactly what a censor wants to
/// learn. See `docs/bridges.md`.
pub fn read_bridges(dir: String) -> String {
    std::fs::read_to_string(format!("{dir}/bridges.txt")).unwrap_or_default()
}

/// Save bridge lines, validating each with the **same parse the Tor bootstrap uses**, so the editor
/// cannot accept something that would be silently dropped at startup.
///
/// Only accepted lines are written; rejects come back with the parser's reason. Takes effect when
/// the Tor client is next built, so the caller must restart the core (or say that it will apply on
/// restart) rather than implying it is live.
///
/// This exists because on **Android** the Tor state directory is app-private: a user behind a
/// national firewall has no way to place `bridges.txt` there by hand, which is the platform that
/// needs it most.
pub fn write_bridges(dir: String, text: String) -> Result<BridgeSaveResult> {
    let mut kept: Vec<String> = Vec::new();
    let mut rejected: Vec<RejectedBridge> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        // Blank lines and comments are carried through untouched: a user's own "# from
        // bridges.torproject.org, 2026-08" note is worth keeping.
        if line.is_empty() || line.starts_with('#') {
            kept.push(raw.to_string());
            continue;
        }
        match check_bridge_line(line) {
            Ok(()) => kept.push(line.to_string()),
            Err(reason) => rejected.push(RejectedBridge {
                line: line.to_string(),
                reason,
            }),
        }
    }
    let accepted = kept
        .iter()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .count() as u32;
    let path = format!("{dir}/bridges.txt");
    if accepted == 0 && kept.iter().all(|l| l.trim().is_empty()) {
        // Cleared: remove the file rather than leaving an empty one, so bootstrap takes the
        // "no bridges" path exactly as it did before any were ever set.
        let _ = std::fs::remove_file(&path);
    } else {
        std::fs::create_dir_all(&dir).ok();
        std::fs::write(&path, format!("{}\n", kept.join("\n")))?;
    }
    Ok(BridgeSaveResult { accepted, rejected })
}

/// Bridge lines fetched from the Tor Project (see [`fetch_bridges`]).
pub struct FetchedBridges {
    /// The country the Tor Project answered for: the one asked for, or the one it detected.
    pub country: Option<String>,
    /// WebTunnel bridge lines, best first, each already accepted by [`check_bridge`].
    pub lines: Vec<String>,
    /// True when no recommendation existed for the country and these are generic defaults.
    pub from_defaults: bool,
}

/// Fetch WebTunnel bridges from the Tor Project's bridge service (moat), for `country` (two-letter
/// lowercase code) or, when `None`, for wherever this device appears to be.
///
/// **This does not go through Tor, on purpose**: it exists for when Tor cannot connect. The request
/// is domain-fronted (meek) through a CDN, so the network sees a connection to a CDN, while the CDN
/// and the Tor Project see this device's IP address (the Tor Project uses it to pick the country).
/// It carries nothing about the user, and contacts no Night Drop server. Call it only after the
/// user has agreed to exactly that (`docs/design/android-bridges.md` §7a.1). Blocking; may take a
/// minute on a bad network. Nothing is saved: the caller shows the lines for the user to save.
pub fn fetch_bridges(country: Option<String>) -> Result<FetchedBridges> {
    #[cfg(feature = "tor")]
    {
        let f = moat::fetch_bridges(country.as_deref())?;
        let total = f.lines.len();
        // The same parse the Tor bootstrap uses, so nothing reaches the editor that saving would
        // then reject.
        let lines: Vec<String> = f
            .lines
            .into_iter()
            .filter(|l| check_bridge_line(l).is_ok())
            .collect();
        crate::diag!(
            "bridges: fetched {} usable of {total} from the Tor Project ({})",
            lines.len(),
            if f.from_defaults {
                "defaults"
            } else {
                "country recommendation"
            }
        );
        if lines.is_empty() {
            anyhow::bail!("the Tor Project sent no bridge this build can use");
        }
        Ok(FetchedBridges {
            country: f.country,
            lines,
            from_defaults: f.from_defaults,
        })
    }
    #[cfg(not(feature = "tor"))]
    {
        let _ = country;
        anyhow::bail!("this build has no Tor support, so it cannot use bridges")
    }
}

/// Validate a bridge line without saving, for live feedback while typing.
pub fn check_bridge(line: String) -> Option<String> {
    check_bridge_line(&line).err()
}

/// Turn **cover traffic** (#4) on or off. Setup starts it on for a new identity that uses a relay
/// (security settings start on; the user can lower them), and it can be turned off: it costs the
/// user battery and bandwidth continuously, and costs whoever runs the relay — usually a
/// volunteer — the load of carrying dummy mail.
///
/// What it buys: the relay's per-mailbox timing profile stops being a clean read of when you are
/// active. What it does **not** buy, and the UI must say so: this is chaff, not constant-rate
/// transmission. Real messages still post *in addition* to the cover, so a patient observer can
/// still see aggregate volume rise when you are genuinely busy. It raises the cost of traffic
/// analysis; it does not end it. See `docs/design/cover-traffic.md` §4.
pub fn set_cover_traffic(enabled: bool) {
    COVER_TRAFFIC.store(enabled, Ordering::Relaxed);
}

/// A brand-new identity on `transport`, starting with `relays` when the setup page chose a list
/// (`optional-relay.md` §7): in place before its poller first runs. `None` = the default, the
/// Night Drop relay.
fn fresh_identity(transport: Box<dyn Transport>, relays: Option<Vec<RelayListEntry>>) -> Node {
    let mut node = Node::with_identity(LocalIdentity::generate(), transport);
    if let Some(entries) = relays {
        node.start_with_relay_list(relay_entries(entries));
    }
    node
}

/// The core's form of a list from the app: blank onions dropped.
fn relay_entries(entries: Vec<RelayListEntry>) -> Vec<crate::node::RelayEntry> {
    entries
        .into_iter()
        .filter_map(|e| {
            if e.nightdrop {
                Some(crate::node::RelayEntry::NightDrop)
            } else {
                let onion = e.onion.trim().to_string();
                (!onion.is_empty()).then_some(crate::node::RelayEntry::Onion(onion))
            }
        })
        .collect()
}

/// Whether cover traffic is currently on.
pub fn cover_traffic_enabled() -> bool {
    COVER_TRAFFIC.load(Ordering::Relaxed)
}

/// Whether a wipe code is armed. Needs the **store key**, which is precisely what makes this safe
/// to expose: the unlocked app can tell the user where they stand, while someone holding only an
/// image of the device still cannot — reading it requires the key the lock protects.
///
/// Offering no readout at all was worse. A user who cannot see whether their wipe code is armed can
/// believe they have one when they don't, and find out while being coerced.
pub fn duress_is_armed(dir: String, key_b64: String) -> bool {
    let Ok(key) = decode_store_key(&key_b64) else {
        return false;
    };
    crate::storage::lock::duress_armed(&dir, &key)
}

/// Whether `secret` is the **normal** secret — so a settings flow can reject a wrong one up front
/// rather than after the user has filled in everything that follows. A duress secret answers
/// `false` and wipes nothing: its contract is the lock screen.
pub fn store_secret_is_correct(dir: String, secret: String) -> bool {
    crate::storage::lock::is_normal_secret(&dir, &secret)
}

/// Delete the lock file without any secret — **only** for the duress wipe, where the store it
/// protects is destroyed in the same breath. Leaving it behind would show a lock screen for a store
/// that no longer exists.
pub fn destroy_store_lock(dir: String) -> Result<()> {
    crate::storage::lock::destroy(&dir)
}

/// Drop the passphrase lock, returning the store key so the caller can restore its keystore copy.
/// Without that the store would be unopenable — the lock file was the only way in.
pub fn clear_store_passphrase(dir: String, passphrase: String) -> Result<String> {
    use base64::Engine as _;
    use zeroize::Zeroize as _;
    let mut key = crate::storage::lock::clear(&dir, &passphrase)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(key);
    key.zeroize();
    Ok(encoded)
}

/// Where the onion identity lives now: sealed under the store key, beside the state file, instead
/// of unencrypted in arti's keystore (`docs/design/onion-key-at-rest.md`).
// Not gated on the `tor` feature, unlike its caller: sealing is plain `storage` work with no arti
// in it, and keeping it buildable without Tor is what lets the tests below cover the start-up
// decision — the part that had a device-visible bug — in the default test run.
#[cfg_attr(not(feature = "tor"), allow(dead_code))]
const ONION_KEY_FILE: &str = "onion-key.sealed";

/// Read the saved onion identity, or `None` on a first run.
///
/// An unreadable file is **not** treated as absent: returning `None` there would let the caller
/// start with a fresh identity and silently change our address, stranding every contact. That case
/// is an error, and callers must fail on it.
#[cfg_attr(not(feature = "tor"), allow(dead_code))]
fn read_onion_key(dir: &str, key: &crate::storage::StoreKey) -> Result<Option<[u8; 64]>> {
    let path = format!("{dir}/{ONION_KEY_FILE}");
    let Ok(blob) = std::fs::read(&path) else {
        return Ok(None); // genuinely absent — first run
    };
    let plain = crate::storage::open(key, &blob)
        .map_err(|_| anyhow::anyhow!("onion identity is unreadable"))?;
    let bytes: [u8; 64] = plain
        .try_into()
        .map_err(|_| anyhow::anyhow!("onion identity is the wrong length"))?;
    Ok(Some(bytes))
}

/// Which onion identity a start-up should use: the saved one when an identity is being restored,
/// and none at all when a new one is being created.
///
/// The `restoring` distinction is the whole point. A new identity gets a new address, so a sealed
/// key left on disk belongs to an identity being abandoned; it will not unseal under the new store
/// key, and [`read_onion_key`] fails hard on that by design. Consulting it there turned a stale
/// file into an unrecoverable app: the failure landed on "set up a new identity", the one path out
/// of the load-error screen. The caller overwrites the file once the fresh identity has its own key.
#[cfg_attr(not(feature = "tor"), allow(dead_code))]
fn onion_key_for_start(
    dir: &str,
    key: &crate::storage::StoreKey,
    restoring: bool,
) -> Result<Option<[u8; 64]>> {
    if !restoring {
        return Ok(None);
    }
    read_onion_key(dir, key)
}

/// Remove arti's **on-disk** keystore unless it is still the rightful source of our identity.
///
/// It may speak for us in exactly one case: we are restoring an identity and have no sealed key of
/// our own yet — the migration run for an install from before `onion-key-at-rest.md`. Then arti
/// reads the identity from there and the caller seals it immediately afterwards. (A restore of a
/// backup from 0.1.15 or earlier also writes keystore files to disk; it seals before any start.)
///
/// Every other case it is leftovers, and leaving it is not merely untidy:
///
/// * **Restoring, with a sealed key** — it holds a superseded copy of the identity plus one
///   directory *named after each contact's onion address*, which is a recoverable contact list.
/// * **Creating a new identity** — arti would find that keystore and launch on the OLD identity,
///   so a "new" identity would come up on the previous `.onion`, be reachable by everyone who knew
///   it, and be trivially linkable to the identity the user believed they had left. The caller then
///   seals that old key as if it were the new one, making it permanent. Reachable two ways: a
///   pre-`onion-key-at-rest` install whose user picks "set up a new identity" before the migration
///   ever runs (the load-error screen is exactly where they land), and any wipe that fails to
///   delete `arti-state` — which has been observed on Android. Anonymous identities are the
///   product; one that silently inherits its predecessor's address is not one.
///
/// Best-effort: the keys are superseded either way, so a failure to remove is logged, not fatal.
#[cfg_attr(not(feature = "tor"), allow(dead_code))]
fn drop_superseded_keystore(state_dir: &str, have_sealed_key: bool, restoring: bool) {
    if !restoring {
        // The previous identity's authorized clients (one file per contact) would make the new
        // onion restricted to THEIR keys: everyone else, including the new identity's first
        // contact, could not even fetch its descriptor. A new identity starts as a public onion.
        // Public keys only, and a restore of that identity re-learns them from its contacts.
        let auth = std::path::Path::new(state_dir).join("client-auth");
        if auth.exists() {
            match std::fs::remove_dir_all(&auth) {
                Ok(()) => crate::diag!(
                    "keys: removed the previous identity's authorized clients before creating a \
                     new one"
                ),
                Err(e) => crate::diag!("keys: could not remove the old client-auth ({e})"),
            }
        }
    }
    if restoring && !have_sealed_key {
        return; // the migration / post-restore run: arti must read the identity from disk
    }
    let keystore = std::path::Path::new(state_dir).join("arti-state/keystore");
    if !keystore.exists() {
        return;
    }
    match std::fs::remove_dir_all(&keystore) {
        Ok(()) if restoring => crate::diag!(
            "keys: removed the on-disk keystore — identity and contact keys now live only in the \
             sealed store"
        ),
        Ok(()) => crate::diag!(
            "keys: removed a leftover on-disk keystore before creating a new identity — it would \
             have been adopted as ours, putting the new identity on the old address"
        ),
        // Not fatal: the keys in it are superseded either way, and failing the launch over a
        // leftover directory would be worse than leaving it.
        Err(e) => crate::diag!("keys: could not remove the on-disk keystore ({e})"),
    }
}

/// Seal the onion identity beside the state file, after any bootstrap that did not start from a
/// sealed key (a first run, a migration run, or a restore).
///
/// Only the Tor path seals an onion identity (and the tests that pin its rules). Gated so the
/// default `cargo build`/`make clippy` — which is how the repo's own gate runs — doesn't carry a
/// standing dead-code warning, under which a *new* warning goes unnoticed.
#[cfg(any(feature = "tor", test))]
fn write_onion_key(dir: &str, key: &crate::storage::StoreKey, bytes: &[u8; 64]) -> Result<()> {
    let sealed = crate::storage::seal(key, bytes)?;
    std::fs::create_dir_all(dir).ok();
    let path = format!("{dir}/{ONION_KEY_FILE}");
    // Atomic and durable: a torn or empty file here would lose the identity, and with it the address.
    crate::storage::write_atomic(std::path::Path::new(&path), &sealed)
}

/// Decode the base64 onion identity a backup carries. Malformed means a damaged backup: fail
/// rather than start on a fresh address as if none had been there.
#[cfg_attr(not(feature = "tor"), allow(dead_code))]
fn decode_onion_identity(b64: &str) -> Result<[u8; 64]> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .ok()
        .and_then(|v| <[u8; 64]>::try_from(v.as_slice()).ok())
        .ok_or_else(|| anyhow::anyhow!("the backup's onion identity is damaged"))
}

/// Where attachments live: a `nightdrop-media` directory beside the state file.
fn media_store_dir(state_path: &str) -> String {
    std::path::Path::new(state_path)
        .parent()
        .map(|p| p.join("nightdrop-media"))
        .unwrap_or_else(|| std::path::PathBuf::from("nightdrop-media"))
        .to_string_lossy()
        .into_owned()
}

/// Read the running service's onion identity back out of arti and seal it beside the state file,
/// so the next start launches on the same address (`docs/design/onion-key-at-rest.md`). Called
/// after every bootstrap that did not start from a sealed key; a service without an identity key
/// is a failure, never something to carry on from.
#[cfg(feature = "tor")]
fn seal_onion_identity(
    transport: &crate::transport::tor::TorTransport,
    dir: &str,
    key: &crate::storage::StoreKey,
) -> Result<()> {
    let material = transport
        .onion_key_material()
        .ok_or_else(|| anyhow::anyhow!("onion service started without an identity key"))?;
    write_onion_key(dir, key, &material)
}

/// Decode a base64 32-byte at-rest key.
fn decode_store_key(b64: &str) -> Result<crate::storage::StoreKey> {
    use base64::Engine as _;
    use zeroize::Zeroize as _;
    let mut bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| anyhow::anyhow!("bad store key: {e}"))?;
    let key = bytes
        .as_slice()
        .try_into()
        .map_err(|_| anyhow::anyhow!("store key must be 32 bytes"));
    bytes.zeroize(); // wipe the intermediate copy of the key material
    key
}

/// The body of [`NightdropCore::shutdown`], on the core's parts rather than the core itself, so
/// [`retire_previous_tor_core`] can run it on a core whose owner has already let go of it.
fn shutdown_core(inner: &Arc<Mutex<Inner>>, poller: Option<&Arc<StopSignal>>) {
    if let Some(poller) = poller {
        poller.stop();
    }
    // Close the transport early if we can — that flips the Tor transport's closing flag, which cuts
    // short a relay dial the poller may be sitting in.
    //
    // **Try**, never block: the poller holds the core lock across a tick, and a tick contains peer
    // dials and relay round-trips, so on a device whose circuits time out the lock can be held for
    // minutes. Blocking here would leave "Reset Tor connection" doing nothing at all.
    let closed_early = try_close_transport(inner, LOCK_TRY_TIMEOUT);
    if let Some(poller) = poller {
        if !poller.wait_for_exit(POLLER_EXIT_TIMEOUT) {
            crate::diag!(
                "shutdown: the poller was still running {}s after being stopped — it is \
                 probably inside a relay round-trip; whatever it holds (on Tor, arti's state \
                 lock) is released late, so a core rebuilt now may come up read-only",
                POLLER_EXIT_TIMEOUT.as_secs()
            );
        }
    }
    // Once the poller is gone the lock is uncontended, so this is where a close that lost the
    // race above still happens. Bounded too: if the poller never exited, the lock may still be
    // held, and hanging here would be the same bug in a different place.
    if !closed_early && !try_close_transport(inner, LOCK_TRY_TIMEOUT) {
        crate::diag!(
            "shutdown: could not take the core lock to close the transport — it is still held \
             by work that has not finished; the transport closes when that work drops it"
        );
    }
}

/// Close the transport — and write any save still waiting on its debounce — if the core lock can
/// be taken within `bound`. `false` = it could not.
///
/// Deliberately never blocks: see [`NightdropCore::shutdown`] for what blocking here cost.
fn try_close_transport(inner: &Mutex<Inner>, bound: Duration) -> bool {
    let deadline = std::time::Instant::now() + bound;
    loop {
        match inner.try_lock() {
            Ok(mut g) => {
                g.me.close_transport();
                g.flush_pending();
                return true;
            }
            // Poisoned: some thread panicked holding it. Recover rather than give up — the
            // whole point of §1.5.3 is that a panic must not brick the core.
            Err(std::sync::TryLockError::Poisoned(e)) => {
                let mut g = e.into_inner();
                g.me.close_transport();
                g.flush_pending();
                return true;
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
}

/// The Tor core most recently started in this process, held **weakly** so this never keeps one
/// alive. See [`retire_previous_tor_core`].
#[cfg(any(feature = "tor", test))]
static LIVE_TOR_CORE: Mutex<Option<LiveCore>> = Mutex::new(None);

/// A running core's parts, as [`shutdown_core`] takes them.
#[cfg(any(feature = "tor", test))]
type LiveCore = (
    std::sync::Weak<Mutex<Inner>>,
    Arc<StopSignal>,
    Option<crate::transport::AbortHandle>,
);

/// Shut down, and wait for, any Tor core an earlier UI left running in this process, before a new
/// one bootstraps over the same state directory.
///
/// On Android the process outlives its UI: swiping the app away destroys the Flutter engine while
/// the process lives on, so the next launch has no reference to the old core and cannot call
/// `shutdown()` on it. Its poller keeps arti's state lock until it finishes a tick, and a launch in
/// that window fails with "State already locked", which the app reads as an unreadable state file.
#[cfg(any(feature = "tor", test))]
fn retire_previous_tor_core() {
    let previous = LIVE_TOR_CORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some((inner, poller, abort)) = previous {
        // Gone already: its poller exited and the last handle dropped, so the lock is free.
        if let Some(inner) = inner.upgrade() {
            // Raised first, and without the core lock: the old poller may be *holding* that lock
            // inside a peer dial, which is exactly what made the plain shutdown below time out on
            // the S25. Abandoning the dial lets its tick end, so the poller can see the stop.
            poller.stop();
            if let Some(abort) = &abort {
                abort();
            }
            crate::diag!(
                "launch: an earlier core is still running in this process — shutting it down first"
            );
            shutdown_core(&inner, Some(&poller));
        }
    }
}

/// Record a freshly started Tor core for [`retire_previous_tor_core`].
#[cfg(any(feature = "tor", test))]
fn register_tor_core(inner: &Arc<Mutex<Inner>>, poller: &Arc<StopSignal>) {
    let abort = inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .me
        .transport_abort_handle();
    *LIVE_TOR_CORE.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((Arc::downgrade(inner), Arc::clone(poller), abort));
}

/// Record a finished outbox round under the lock, and tell the UI about any chat it changed.
fn apply_outbox_round(inner: &Mutex<Inner>, finished: Vec<crate::node::Finished>) {
    let affected = {
        let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
        let affected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            g.me.apply_outbound(finished)
        }))
        .unwrap_or_default();
        // A retry that landed shortened a persisted queue; one that recorded receipts changed a
        // chat. Debounced like the rest of the background churn (§1.5.4).
        g.save_soon();
        affected
    };
    if !affected.is_empty() {
        emit_chats("message", affected);
    }
}

/// Background poll loop (real mode): pump the transport often (cheap, local), hit the relay on a
/// timed cadence (expensive: one Tor round-trip per poll).
///
/// The thread holds an [`ExitGuard`] for its whole life, so [`NightdropCore::shutdown`] can wait
/// for it to *finish* rather than merely ask it to (see that method: arti's state lock).
fn spawn_poller(inner: Arc<Mutex<Inner>>, stop: Arc<StopSignal>) {
    thread::spawn(move || {
        let _exit = ExitGuard::new(Arc::clone(&stop));
        // Fire immediately on startup so offline mail is fetched as the app opens.
        let mut last_relay: Option<std::time::Instant> = None;
        // The relay drain in flight, on its own thread. A drain is many sequential Tor requests
        // (one per polling fragment, `mailbox.rs`) and a cold round can take minutes on a phone;
        // run inline, every message composed meanwhile would wait for it. Off this thread, sends
        // keep going every tick.
        let mut drain_job: Option<thread::JoinHandle<RelayHarvest>> = None;
        // Answering a joiner's short-code opener (§5b): its own job on the pairing cadence, off the
        // lock, independent of the drain — a drain round of isolated fragment circuits can outlast
        // a joiner's whole wait (`Node::invite_service_plan`).
        let mut invite_job: Option<thread::JoinHandle<crate::node::InviteServiceOutcome>> = None;
        let mut last_invite_service: Option<std::time::Instant> = None;
        // The relay list fetched from our onion site (`directory::SITE_PATH`, §3.1 — relay
        // rotation without an app update): daily, and on its own thread for the same reason as the
        // drain — an onion fetch can take minutes and must not hold the core lock.
        let mut directory_job: Option<thread::JoinHandle<crate::node::DirectoryFetchResult>> = None;
        let mut next_cover: Option<std::time::Instant> = None;
        let mut cover_delay = next_cover_delay();
        // Control frames and relay retries the core sealed under the lock (`Node::outbox`):
        // announcements, chat-delete and screenshot notices, relay retries, cover traffic. Each is
        // a peer dial and/or relay posts, so a round runs on its own thread, and only one at a
        // time: whatever is queued meanwhile waits for the next round.
        let mut outbox_job: Option<thread::JoinHandle<Vec<crate::node::Finished>>> = None;
        let mut receipt_retries = crate::node::ReceiptRetries::default();
        while !stop.stopped() {
            // Foreground: pump often for snappy delivery. Backgrounded: poll far less often
            // to cut battery/CPU and avoid chatty background work (the warm Tor stream still
            // pushes anything that arrives; we just check for it less frequently). Sleeping on the
            // stop signal (rather than `thread::sleep`) means a shutdown doesn't have to wait out
            // the current interval — at no extra cost while idle.
            let background = BACKGROUND.load(Ordering::Relaxed);
            if !stop.sleep(Duration::from_millis(if background { 2000 } else { 80 })) {
                break;
            }
            // While hosting a short-code invite, poll the rendezvous briskly so we answer a
            // joiner's handshake promptly (pairing is a short, attended flow), overriding the
            // usual battery-sparing cadence in both foreground and background.
            let pairing = {
                let g = inner.lock().unwrap_or_else(|e| e.into_inner());
                g.me.has_pending_invites()
            };
            let interval = if pairing {
                RELAY_POLL_PAIRING
            } else if background {
                RELAY_POLL_BACKGROUND
            } else {
                RELAY_POLL_FOREGROUND
            };
            // Due only when no drain is in flight; `&&` keeps a poll-now request queued meanwhile.
            let relay_due = drain_job.is_none()
                && (RELAY_POLL_NOW.swap(false, Ordering::Relaxed)
                    || last_relay.is_none_or(|t| t.elapsed() >= interval));
            // §1.5.2: run the blocking relay reads OFF the lock. Snapshot the relay clients under a
            // brief lock, drain the mailboxes lock-free (seconds over Tor), then re-acquire only to
            // apply the results — so UI calls (send/contacts/messages) aren't stalled behind an
            // in-flight relay poll.
            // A finished drain is applied this tick, with the relay-cadence chores (`relay_applied`),
            // as the inline drain used to be.
            let mut relay_applied = false;
            let mut harvest = None;
            if drain_job.as_ref().is_some_and(|j| j.is_finished()) {
                harvest = drain_job.take().and_then(|j| j.join().ok());
                relay_applied = true;
            }
            if relay_due {
                let plan = {
                    let g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.me.relay_drain_plan()
                };
                match plan {
                    Some(plan) => {
                        drain_job = Some(thread::spawn(move || drain_relay_mailboxes(&plan)));
                    }
                    None => relay_applied = true, // no relay: still run the chores on cadence
                }
            }
            if invite_job.as_ref().is_some_and(|j| j.is_finished()) {
                if let Some(outcome) = invite_job.take().and_then(|j| j.join().ok()) {
                    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.me.apply_invite_service(outcome);
                }
            }
            if pairing
                && invite_job.is_none()
                && last_invite_service.is_none_or(|t| t.elapsed() >= RELAY_POLL_PAIRING)
            {
                last_invite_service = Some(std::time::Instant::now());
                let plan = {
                    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.me.invite_service_plan()
                };
                if let Some(plan) = plan {
                    invite_job = Some(thread::spawn(move || crate::node::service_invites(&plan)));
                }
            }
            if directory_job.as_ref().is_some_and(|j| j.is_finished()) {
                if let Some(fetched) = directory_job.take().and_then(|j| j.join().ok()) {
                    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        g.me.finish_directory_fetch(
                            fetched,
                            now_secs(),
                            &crate::directory::DIRECTORY_ROOTS,
                        );
                    }));
                }
            }
            if relay_due && directory_job.is_none() {
                let plan = {
                    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    let now = now_secs();
                    g.me.directory_fetch_due(now)
                        .then(|| g.me.begin_directory_fetch(now))
                };
                if let Some(plan) = plan {
                    directory_job =
                        Some(thread::spawn(move || crate::node::fetch_directory(&plan)));
                }
            }
            // Same three phases for OUTBOUND messages, for the same reason: a send is a peer dial
            // (up to PEER_DIAL_TIMEOUT) plus, on failure, a relay post per target (up to
            // RELAY_DIAL_TIMEOUT each). Under the core lock that stalls every UI read and the
            // teardown itself, so the app could not be reset when it was most broken.
            let mut sent = {
                let plan = {
                    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.me.plan_pending_sends()
                };
                plan.map(|plan| crate::node::execute_sends(&plan))
            };
            // Apply even if a stop landed during the drain: a relay `take` is destructive, so the
            // blobs in hand exist nowhere else and dropping them here would lose messages. The
            // loop exits at the top instead, and `shutdown` waits for that.
            //
            // Recover from poisoning, and run the apply inside `catch_unwind` (§1.5.3): a panic in
            // one tick (e.g. a malformed frame) must not kill the background poller for good — and,
            // because the unwind is caught before the guard drops, it also can't *poison* the mutex.
            let (receipts, open_chats) = {
                let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = g.apply_tick(relay_applied, harvest.take(), sent.take());
                    // Flush any debounced background write whose window has elapsed (§1.5.4).
                    g.maybe_flush();
                }));
                (g.me.take_receipt_sends(), g.me.open_contact_ids())
            };
            // Delivery receipts and relay acks for what that tick received, sent only now: the
            // "message" event is already out, so the notification does not wait on them, and the
            // lock is free. A receipt is a peer dial and, when that fails, a relay post — tens of
            // seconds on a phone in Doze. On this thread rather than a spawned one, so nothing
            // outlives the poller holding the transport (see the teardown below). One that fails
            // every route is kept and retried on later ticks (`ReceiptRetries`): it is the only
            // thing that turns the sender's "Held for delivery" into "Delivered".
            receipt_retries.only_for(&open_chats);
            receipt_retries.run(receipts, std::time::Instant::now());
            if relay_applied {
                last_relay = Some(std::time::Instant::now());
            }
            // Cover traffic (#4) runs on its own randomised clock, deliberately NOT tied to the
            // relay poll: posting cover exactly when we drain would pair every dummy with a take,
            // which is a pattern in itself.
            if COVER_TRAFFIC.load(Ordering::Relaxed) {
                if next_cover.is_none_or(|t: std::time::Instant| t.elapsed() >= cover_delay) {
                    {
                        let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            g.me.send_cover_traffic();
                        }));
                    }
                    next_cover = Some(std::time::Instant::now());
                    cover_delay = next_cover_delay();
                }
            } else {
                next_cover = None; // turning it off resets the clock; on again re-samples
            }
            if outbox_job.as_ref().is_some_and(|j| j.is_finished()) {
                if let Some(finished) = outbox_job.take().and_then(|j| j.join().ok()) {
                    apply_outbox_round(&inner, finished);
                }
            }
            if outbox_job.is_none() {
                let sends = {
                    let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                    g.me.take_outbox()
                };
                if !sends.is_empty() {
                    outbox_job = Some(thread::spawn(move || crate::node::run_outbox(sends)));
                }
            }
        }
        // A drain still in flight must be applied, not dropped: a relay `take` is destructive, so
        // the blobs it holds exist nowhere else. Joining waits for it; its requests abandon as the
        // transport closes, so this does not outlast the shutdown's own bound.
        if let Some(job) = drain_job.take() {
            if let Ok(harvest) = job.join() {
                let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = g.apply_tick(true, Some(harvest), None);
                    g.maybe_flush();
                }));
            }
        }
        // A relay-list fetch holds a transport handle; let it end (the closing transport abandons
        // it) so nothing outlives the poller. Its result is not needed.
        if let Some(job) = directory_job.take() {
            let _ = job.join();
        }
        // An outbox round holds the transport too, and its outcomes matter: a chat-delete notice
        // that landed must leave `pending_control`, and one that did not must stay in it. Then
        // whatever never went out is recorded as failed, so every retry is back where the save
        // finds it (`shutdown_core` writes it once the poller is gone).
        if let Some(finished) = outbox_job.take().and_then(|j| j.join().ok()) {
            apply_outbox_round(&inner, finished);
        }
        {
            let mut g = inner.lock().unwrap_or_else(|e| e.into_inner());
            let unsent: Vec<_> =
                g.me.take_outbox()
                    .into_iter()
                    .map(crate::node::Outbound::abandon)
                    .collect();
            if !unsent.is_empty() {
                g.me.apply_outbound(unsent);
                g.save_soon();
            }
        }
        // Drop our handle on the core — and through it the transport, if we are the last holder —
        // *before* the exit guard fires. `wait_for_exit` promises the caller that this thread is
        // holding nothing, and a closure's captures otherwise outlive its body.
        drop(inner);
    });
}

/// Our relay set for an invite payload's `rs=` parameter: URL-safe base64 of its JSON.
pub(crate) fn encode_relay_set(set: &crate::node::RelaySet) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(set).unwrap_or_default())
}

/// The inviter's relay set from an invite payload's `rs=` parameter, which only a short-code
/// response carries (`optional-relay.md` §3 rule 3). `None` when absent or unreadable.
pub(crate) fn parse_invite_relay_set(payload: &str) -> Option<crate::node::RelaySet> {
    use base64::Engine as _;
    let (_, query) = payload.split_once("://pair?")?;
    let value = query.split('&').find_map(|kv| kv.strip_prefix("rs="))?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(value)
        .ok()?;
    serde_json::from_slice(&bytes)
        .ok()
        .map(crate::node::sanitize_peer_set)
}

/// One query parameter of an invite payload.
fn invite_param<'a>(payload: &'a str, key: &str) -> Option<&'a str> {
    let (_, query) = payload.split_once("://pair?")?;
    query.split('&').find_map(|kv| {
        kv.split_once('=')
            .filter(|(k, _)| *k == key)
            .map(|(_, v)| v)
    })
}

/// Everything an invite payload carries besides the address and bundle: the inviter's relay set
/// (`rs=`) and pairing pass (`ck=`). Absent or unreadable parts are `None`.
pub(crate) fn parse_invite_extras(payload: &str) -> crate::node::InviteExtras {
    crate::node::InviteExtras {
        relays: parse_invite_relay_set(payload),
        pass: invite_param(payload, "ck").and_then(crate::node::decode_secret),
    }
}

/// The `nightdrop://pair?addr=…&ik=…&otk=…[&pq=…]` link a QR, a shared link and a short-code
/// response all start from. `pq` is the bundle's ML-KEM key for a hybrid session start.
pub(crate) fn pair_link(address: &str, bundle: &PreKeyBundle) -> String {
    let mut link = format!(
        "nightdrop://pair?addr={address}&ik={}&otk={}",
        bundle.identity_key, bundle.one_time_key
    );
    if let Some(pq) = &bundle.pq_key {
        link.push_str(&format!("&pq={pq}"));
    }
    link
}

/// The QR and shared-link form of [`pair_link`]: the hash of the ML-KEM key (`pqh=`) in place of
/// the 1,184-byte key, so the code stays small enough to scan phone to phone
/// (`docs/design/post-quantum.md` §4.3). The joiner fetches the key and checks it against the hash.
pub(crate) fn qr_link(address: &str, bundle: &PreKeyBundle) -> String {
    let mut link = pair_link(
        address,
        &PreKeyBundle {
            pq_key: None,
            ..bundle.clone()
        },
    );
    if let Some(hash) = bundle.pq_key.as_deref().and_then(crate::pqkem::key_hash) {
        link.push_str(&format!("&pqh={hash}"));
    }
    link
}

/// How long a QR join waits for the inviter's ML-KEM key: the answer is a dial back to our onion,
/// ~15 s on a warm Tor, longer on a cold one.
#[cfg(not(test))]
const PQ_KEY_WAIT: Duration = Duration::from_secs(150);
#[cfg(test)]
const PQ_KEY_WAIT: Duration = Duration::from_secs(3);
/// How soon a key request whose dial failed is sent again: a short pause, so a dial that fails at
/// once (no network) does not spin.
#[cfg(not(test))]
const PQ_KEY_RETRY: Duration = Duration::from_secs(2);
#[cfg(test)]
const PQ_KEY_RETRY: Duration = Duration::from_millis(50);
/// How often that request is repeated while waiting, in case one dial went nowhere.
#[cfg(not(test))]
const PQ_KEY_RESEND: Duration = Duration::from_secs(30);
#[cfg(test)]
const PQ_KEY_RESEND: Duration = Duration::from_millis(1_500);

/// Parse `nightdrop://pair?addr=...&ik=...&otk=...` into (address, pre-key bundle).
pub(crate) fn parse_invite(payload: &str) -> Result<(String, PreKeyBundle)> {
    let query = payload
        .split_once("://pair?")
        .map(|(_, q)| q)
        .ok_or_else(|| anyhow::anyhow!("not a Night Drop invite"))?;
    let (mut addr, mut ik, mut otk, mut pq) = (None, None, None, None);
    for kv in query.split('&') {
        if let Some((k, v)) = kv.split_once('=') {
            match k {
                "addr" => addr = Some(v.to_string()),
                "ik" => ik = Some(v.to_string()),
                "otk" => otk = Some(v.to_string()),
                // Validated where it is used: `open_outbound` refuses a malformed key before
                // anything is sent.
                "pq" => pq = Some(v.to_string()),
                _ => {}
            }
        }
    }
    let addr = addr.ok_or_else(|| anyhow::anyhow!("invite missing addr"))?;
    // Kept and dialed: bounded like every peer address (node/limits.rs).
    if !crate::node::sane_address(&addr) {
        anyhow::bail!("not a Night Drop invite");
    }
    Ok((
        addr,
        PreKeyBundle {
            identity_key: ik.ok_or_else(|| anyhow::anyhow!("invite missing ik"))?,
            one_time_key: otk.ok_or_else(|| anyhow::anyhow!("invite missing otk"))?,
            pq_key: pq,
        },
    ))
}

/// The short-code word list: 64 words, four distinct per code (15.2M codes, ~24 bits; three online
/// guesses per invite ≈ 1 in 5 million). Plain, easy to say and spell, no silent letters or
/// regional spellings, and **no two share their first three letters**, so a typo cannot land on
/// another valid word (pinned by `short_code_words_are_distinct_by_prefix`). Only the inviter's
/// generator reads this list: a joiner types what it is shown, so changing it breaks nothing.
const WORDS: &[&str] = &[
    "cedar", "lantern", "river", "ember", "willow", "cobalt", "harbor", "thistle", "quartz",
    "meadow", "cinder", "aurora", "marble", "nimbus", "raven", "saffron", "amber", "anchor",
    "apple", "arrow", "badger", "basil", "beacon", "birch", "bramble", "canyon", "castle",
    "clover", "comet", "coral", "delta", "dune", "eagle", "falcon", "fern", "forest", "garnet",
    "granite", "hazel", "heron", "ivory", "jasper", "kettle", "lagoon", "lemon", "lotus", "maple",
    "oak", "ocean", "olive", "orchid", "otter", "pebble", "pine", "plum", "silver", "spruce",
    "summit", "tiger", "topaz", "tulip", "violet", "walnut", "zebra",
];

/// A placeholder `slot-words` code returned with a QR invite (§5a). Nothing is staged for it, so
/// it is not a working short code: only the in-process demo shows it. Real builds call
/// [`create_short_code_invite`](NightdropCore::create_short_code_invite) right after, whose staged
/// code is the one displayed and the one an approval echoes back (it replaces this one as
/// `last_invite_code`).
fn random_short_code() -> String {
    let mut rng = rand::thread_rng();
    let slot = rng.gen_range(1..=99);
    let words: Vec<&str> = WORDS.choose_multiple(&mut rng, 3).cloned().collect();
    format!("{slot}-{}", words.join("-"))
}

/// A non-secret rendezvous slot (unguessable handle).
fn random_slot() -> String {
    const CHARS: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";
    let mut rng = rand::thread_rng();
    (0..6)
        .map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char)
        .collect()
}

/// The shared secret words for a short code: four distinct words from [`WORDS`] (~24 bits). They
/// feed SPAKE2 and never leave the device; SPAKE2 rules out offline guessing, and the inviter's
/// cap on distinct openers (`node::MAX_OPENERS_PER_INVITE`) bounds online guessing
/// (`ARCHITECTURE.md` §5b).
fn random_secret_words() -> String {
    let mut rng = rand::thread_rng();
    let words: Vec<&str> = WORDS.choose_multiple(&mut rng, 4).cloned().collect();
    words.join("-")
}

#[cfg(test)]
mod tests {
    /// "Fetch bridges" end to end through the core, over the real network: the Tor Project's
    /// answer for China, filtered by the same check saving uses. Needs a WebTunnel-capable build:
    /// `cargo test -p nightdrop --features webtunnel fetch_bridges_live -- --ignored`.
    #[cfg(feature = "webtunnel")]
    #[test]
    #[ignore]
    fn fetch_bridges_live() {
        let f = super::fetch_bridges(Some("cn".into())).unwrap();
        assert!(!f.lines.is_empty());
        for l in &f.lines {
            assert_eq!(super::check_bridge(l.clone()), None, "{l}");
        }
        println!(
            "{} line(s) for {:?}, defaults: {}",
            f.lines.len(),
            f.country,
            f.from_defaults
        );
    }

    use super::*;

    /// The background cadence is what the mailbox design is costed at; a faster one multiplies
    /// every fragment's request.
    #[test]
    fn background_relay_polling_runs_at_the_designed_cadence() {
        const { assert!(RELAY_POLL_BACKGROUND.as_secs() == 300) };
        const { assert!(RELAY_POLL_FOREGROUND.as_secs() < RELAY_POLL_BACKGROUND.as_secs()) };
    }

    /// A memory transport that reports itself asynchronous, as Tor does, so messages go through the
    /// poller's deferred send path instead of being delivered inline.
    struct AsyncMemory(crate::transport::MemoryTransport);

    impl Transport for AsyncMemory {
        fn address(&self) -> crate::transport::Address {
            self.0.address()
        }
        fn send(&self, peer: &str, frame: &[u8]) -> Result<()> {
            self.0.send(peer, frame)
        }
        fn try_recv(&self) -> Option<(crate::transport::Address, Vec<u8>)> {
            self.0.try_recv()
        }
        fn is_synchronous(&self) -> bool {
            false
        }
        fn published(&self) -> bool {
            self.0.published()
        }
    }

    /// A drain is many sequential Tor requests; with the drain inline, every message composed
    /// meanwhile waited for it.
    #[test]
    fn a_message_goes_out_while_a_relay_drain_is_stuck() {
        let (block, entered) = (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
        );
        let dialer: crate::relay_client::RelayDialer = {
            let (block, entered) = (Arc::clone(&block), Arc::clone(&entered));
            Arc::new(move |_request: &str| -> Result<String> {
                if block.load(Ordering::Relaxed) {
                    entered.store(true, Ordering::Relaxed);
                    while block.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(5));
                    }
                }
                anyhow::bail!("relay unreachable")
            })
        };
        let net = MemoryNetwork::new();
        let a = NightdropCore::new_with_transport(
            Box::new(AsyncMemory(net.endpoint("a.onion"))),
            Some(RelayClient::with_dialer(dialer)),
            true,
        );
        let b = NightdropCore::new_with_transport(Box::new(net.endpoint("b.onion")), None, false);
        let invite = a.create_invite().unwrap();
        join_polled(&a, &b, &invite.qr_payload, false).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let a_contact = loop {
            a.poll_once().unwrap();
            if let Some(r) = a.incoming_requests().first() {
                break r.id.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "pairing request never arrived"
            );
            thread::sleep(Duration::from_millis(20));
        };
        a.authorize(&a_contact, true).unwrap();
        b.poll_once().unwrap();

        // Wedge the next drain inside a relay round-trip.
        block.store(true, Ordering::Relaxed);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !entered.load(Ordering::Relaxed) {
            RELAY_POLL_NOW.store(true, Ordering::Relaxed);
            assert!(
                std::time::Instant::now() < deadline,
                "the poller never started a drain"
            );
            thread::sleep(Duration::from_millis(20));
        }

        a.send_message(&a_contact, "while draining").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let arrived = loop {
            b.poll_once().unwrap();
            let got = b
                .contacts()
                .iter()
                .flat_map(|c| b.messages(&c.id))
                .any(|m| m.text == "while draining");
            if got || std::time::Instant::now() > deadline {
                break got;
            }
            thread::sleep(Duration::from_millis(20));
        };
        assert!(block.load(Ordering::Relaxed), "the drain was still stuck");
        block.store(false, Ordering::Relaxed);
        a.shutdown();
        assert!(
            arrived,
            "the message waited for the drain instead of going out"
        );
    }

    /// `shutdown` must not return until the background poller has actually exited. Stopping it and
    /// returning — which is what this did — leaves the poller holding whatever it snapshotted, and
    /// on Tor that includes arti's exclusive state lock: the replacement client then comes up
    /// read-only and cannot persist the guards a heal just picked, so the heal repeats forever.
    #[test]
    fn shutdown_does_not_return_until_the_poller_has_exited() {
        let net = MemoryNetwork::new();
        let core = NightdropCore::new_with_transport(Box::new(net.endpoint("me")), None, true);
        let poller = core
            .poller
            .clone()
            .expect("a background poller was requested");

        assert!(!poller.exited(), "the poller runs until it is shut down");
        core.shutdown();
        assert!(
            poller.exited(),
            "shutdown returned with the poller still alive"
        );
    }

    /// The whole delivery lifecycle through the real poll cycle, not by calling the pieces.
    ///
    /// The unit tests drive `sweep_unconfirmed` directly; this proves it is actually wired into
    /// `apply_tick`, which is the only thing that makes any of it run on a device. Also checks the
    /// honest intermediate: a message is *not* confirmed the moment the dial works.
    #[test]
    fn the_poll_cycle_confirms_a_message_or_falls_back_to_the_relay() {
        let relay_addr = RelayServer::spawn("127.0.0.1:0").unwrap().to_string();
        let relay = RelayClient::new(relay_addr);
        let net = MemoryNetwork::new();
        let a = NightdropCore::new_with_transport(
            Box::new(net.endpoint("a.onion")),
            Some(relay.clone()),
            false,
        );
        let b = NightdropCore::new_with_transport(
            Box::new(net.endpoint("b.onion")),
            Some(relay.clone()),
            false,
        );

        let invite = a.create_invite().unwrap();
        let b_contact = join_polled(&a, &b, &invite.qr_payload, true).unwrap().id;
        a.poll_once().unwrap();
        let a_contact = a.incoming_requests()[0].id.clone();
        a.authorize(&a_contact, true).unwrap();
        b.poll_once().unwrap();

        // A message whose dial succeeds is NOT confirmed by that alone.
        a.send_message(&a_contact, "confirm me").unwrap();
        let sent_id = a.messages(&a_contact).last().unwrap().msg_id.clone();
        let status = |c: &NightdropCore, id: &str| {
            c.messages(&a_contact)
                .into_iter()
                .find(|m| m.msg_id == id)
                .unwrap()
                .delivery
        };
        assert_eq!(
            status(&a, &sent_id),
            "sent",
            "a successful dial is not a confirmation"
        );

        // B polls: it receipts what it took, and A's next poll settles the message.
        b.poll_once().unwrap();
        a.poll_once().unwrap();
        assert_eq!(
            status(&a, &sent_id),
            "delivered",
            "the receipt B sent on its poll is what confirms it"
        );

        // Now the case the fallback exists for: the dial works, but B never processes it — the
        // shape of a core torn down with the frame still buffered.
        a.send_message(&a_contact, "did this survive?").unwrap();
        let lost_id = a.messages(&a_contact).last().unwrap().msg_id.clone();
        assert_eq!(status(&a, &lost_id), "sent");

        // Age it past the receipt window and run an ordinary poll cycle — nothing bespoke.
        a.lock()
            .me
            .backdate_unconfirmed(crate::node::RECEIPT_TIMEOUT.as_secs() + 1);
        a.poll_once().unwrap();
        assert_eq!(
            status(&a, &lost_id),
            "queued",
            "the poll cycle must put a relay copy behind an unconfirmed message — if this fails, \
             sweep_unconfirmed is not wired into apply_tick and none of it runs on a device"
        );

        // B collects it from the relay and it settles, having never been processed directly.
        b.poll_once().unwrap();
        assert!(
            b.messages(&b_contact)
                .iter()
                .any(|m| !m.from_me && m.text == "did this survive?"),
            "the relay copy is what actually delivers it"
        );
        a.poll_once().unwrap();
        assert_eq!(status(&a, &lost_id), "delivered");
    }

    /// A slow send must not hold the core lock. This is the property the plan/execute/apply split
    /// exists for, so it is asserted directly rather than inferred from where the code sits: a dial
    /// that hangs under the lock freezes UI reads and the teardown itself.
    #[test]
    fn a_slow_send_does_not_hold_the_core_lock() {
        // A transport whose send blocks until released, standing in for a dial into a black hole.
        struct BlockingTransport {
            inner: crate::transport::MemoryTransport,
            /// Only blocks once armed, so pairing and approval (which send control frames on this
            /// same transport) still complete normally.
            armed: Arc<AtomicBool>,
            entered: Arc<AtomicBool>,
            release: Arc<AtomicBool>,
        }
        impl Transport for BlockingTransport {
            fn address(&self) -> String {
                self.inner.address()
            }
            fn send(&self, peer: &str, frame: &[u8]) -> Result<()> {
                if !self.armed.load(Ordering::Relaxed) {
                    return self.inner.send(peer, frame);
                }
                self.entered.store(true, Ordering::Relaxed);
                while !self.release.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(5));
                }
                anyhow::bail!("never got there")
            }
            fn try_recv(&self) -> Option<(String, Vec<u8>)> {
                self.inner.try_recv()
            }
        }

        let net = MemoryNetwork::new();
        let armed = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let core = NightdropCore::new_with_transport(
            Box::new(BlockingTransport {
                inner: net.endpoint("me.onion"),
                armed: Arc::clone(&armed),
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
            }),
            None,
            false,
        );

        // Pair with a peer so there is somewhere to send.
        let invite = core.create_invite().unwrap();
        let mut peer = crate::node::Node::new(Box::new(net.endpoint("peer.onion")));
        let (addr, bundle) = parse_invite(&invite.qr_payload).unwrap();
        peer.connect_with_bundle(&addr, &bundle).unwrap();
        core.poll_once().unwrap();
        let contact = core.incoming_requests()[0].id.clone();
        core.authorize(&contact, true).unwrap();

        // From here on, dialling hangs. Queue a send and drive a tick on another thread.
        armed.store(true, Ordering::Relaxed);
        core.send_message(&contact, "into the void").unwrap();
        let driver = {
            let inner = Arc::clone(&core.inner);
            thread::spawn(move || {
                let plan = {
                    let mut g = inner.lock().unwrap();
                    g.me.plan_pending_sends()
                };
                plan.map(|p| crate::node::execute_sends(&p))
            })
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !entered.load(Ordering::Relaxed) {
            assert!(std::time::Instant::now() < deadline, "send never started");
            thread::sleep(Duration::from_millis(5));
        }

        // THE ASSERTION: the send is mid-dial, and the lock is free.
        assert!(
            core.inner.try_lock().is_ok(),
            "a send in flight is holding the core lock — every other caller, including the \
             teardown, is stuck behind it"
        );

        release.store(true, Ordering::Relaxed);
        let outcomes = driver.join().unwrap().expect("a send was planned");
        core.lock().me.apply_send_outcomes(outcomes);
    }

    /// Approving a request dials the peer (and posts to the relay if that fails). It used to do so
    /// inside `Node::authorize`, under the core lock, so a dead peer froze every other call for
    /// the length of the dial. The approval is still reported to the caller, but sent off the lock.
    #[test]
    fn an_approval_dial_does_not_hold_the_core_lock() {
        struct BlockingTransport {
            inner: crate::transport::MemoryTransport,
            armed: Arc<AtomicBool>,
            entered: Arc<AtomicBool>,
            release: Arc<AtomicBool>,
        }
        impl Transport for BlockingTransport {
            fn address(&self) -> String {
                self.inner.address()
            }
            fn send(&self, peer: &str, frame: &[u8]) -> Result<()> {
                if !self.armed.load(Ordering::Relaxed) {
                    return self.inner.send(peer, frame);
                }
                self.entered.store(true, Ordering::Relaxed);
                while !self.release.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(5));
                }
                anyhow::bail!("never got there")
            }
            fn try_recv(&self) -> Option<(String, Vec<u8>)> {
                self.inner.try_recv()
            }
        }

        let net = MemoryNetwork::new();
        let armed = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let core = Arc::new(NightdropCore::new_with_transport(
            Box::new(BlockingTransport {
                inner: net.endpoint("me.onion"),
                armed: Arc::clone(&armed),
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
            }),
            None,
            false,
        ));
        let invite = core.create_invite().unwrap();
        let mut peer = crate::node::Node::new(Box::new(net.endpoint("peer.onion")));
        let (addr, bundle) = parse_invite(&invite.qr_payload).unwrap();
        peer.connect_with_bundle(&addr, &bundle).unwrap();
        core.poll_once().unwrap();
        let contact = core.incoming_requests()[0].id.clone();

        armed.store(true, Ordering::Relaxed);
        let approving = {
            let core = Arc::clone(&core);
            thread::spawn(move || core.authorize(&contact, true))
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !entered.load(Ordering::Relaxed) {
            assert!(
                std::time::Instant::now() < deadline,
                "the approval never dialled"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            core.inner.try_lock().is_ok(),
            "the approval is mid-dial and holding the core lock"
        );
        release.store(true, Ordering::Relaxed);
        assert!(
            approving.join().unwrap().is_ok(),
            "with no relay route an approval that reached no one is held for them, not an error"
        );
        assert_eq!(
            core.lock().me.held_count(),
            1,
            "held, to go out when they are next reachable (`optional-relay.md` §4)"
        );
        assert_eq!(
            core.contacts().len(),
            1,
            "the chat is approved locally all the same"
        );
    }

    /// A received message must be surfaced before its delivery receipt goes out. The receipt is a
    /// dial back to the sender and, when that fails, a relay post; sent before the emit, the
    /// notification waited for all of it.
    #[test]
    fn a_received_message_is_surfaced_before_its_receipt_is_sent() {
        // Same black-hole dial as above: `send` blocks until released once armed.
        struct BlockingTransport {
            inner: crate::transport::MemoryTransport,
            armed: Arc<AtomicBool>,
            entered: Arc<AtomicBool>,
            release: Arc<AtomicBool>,
        }
        impl Transport for BlockingTransport {
            fn address(&self) -> String {
                self.inner.address()
            }
            fn send(&self, peer: &str, frame: &[u8]) -> Result<()> {
                if !self.armed.load(Ordering::Relaxed) {
                    return self.inner.send(peer, frame);
                }
                self.entered.store(true, Ordering::Relaxed);
                while !self.release.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(5));
                }
                anyhow::bail!("never got there")
            }
            fn try_recv(&self) -> Option<(String, Vec<u8>)> {
                self.inner.try_recv()
            }
        }

        let net = MemoryNetwork::new();
        let armed = Arc::new(AtomicBool::new(false));
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let core = NightdropCore::new_with_transport(
            Box::new(BlockingTransport {
                inner: net.endpoint("me.onion"),
                armed: Arc::clone(&armed),
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
            }),
            None,
            false,
        );
        let invite = core.create_invite().unwrap();
        let mut peer = crate::node::Node::new(Box::new(net.endpoint("peer.onion")));
        let (addr, bundle) = parse_invite(&invite.qr_payload).unwrap();
        peer.connect_with_bundle(&addr, &bundle).unwrap();
        core.poll_once().unwrap();
        let contact = core.incoming_requests()[0].id.clone();
        core.authorize(&contact, true).unwrap();
        peer.pump().unwrap(); // the peer learns it was approved

        // From here on, our dial back to the peer hangs. The peer's own send is in-memory, so the
        // message is already waiting in our inbox.
        armed.store(true, Ordering::Relaxed);
        let me = core.lock().me.identity_key();
        peer.send(&me, "arrived").unwrap();

        // One poller tick, exactly as the loop runs it: apply under the lock, send receipts after.
        let driver = {
            let inner = Arc::clone(&core.inner);
            thread::spawn(move || {
                let receipts = {
                    let mut g = inner.lock().unwrap();
                    g.apply_tick(false, None, None).unwrap();
                    g.me.take_receipt_sends()
                };
                let queued = receipts.len();
                for s in receipts {
                    s.execute();
                }
                queued
            })
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !entered.load(Ordering::Relaxed) {
            assert!(
                std::time::Instant::now() < deadline,
                "the receipt was never sent"
            );
            thread::sleep(Duration::from_millis(5));
        }

        // THE ASSERTIONS: the receipt is mid-dial, the lock is free, and the message is already in
        // the chat — so the "message" event, and with it the notification, did not wait.
        let guard = core.inner.try_lock();
        assert!(
            guard.is_ok(),
            "the receipt is being sent with the core lock held"
        );
        drop(guard);
        assert!(
            core.messages(&contact)
                .iter()
                .any(|m| !m.from_me && m.text == "arrived"),
            "the message was not surfaced until its receipt had been sent"
        );

        release.store(true, Ordering::Relaxed);
        assert_eq!(
            driver.join().unwrap(),
            1,
            "exactly one receipt, sent after the tick"
        );
    }

    /// `shutdown` must not block on the core lock, however long someone else holds it. The poller
    /// holds that lock for a whole tick, including peer dials and relay round-trips; blocked there,
    /// "Reset Tor connection" would do nothing at all and report no error.
    #[test]
    fn shutdown_does_not_block_on_a_held_core_lock() {
        let net = MemoryNetwork::new();
        let core = NightdropCore::new_with_transport(Box::new(net.endpoint("me")), None, false);

        // Hold the core lock the way a poller tick does, for far longer than shutdown may wait.
        let inner = Arc::clone(&core.inner);
        let release = Arc::new(AtomicBool::new(false));
        let holder = {
            let release = Arc::clone(&release);
            thread::spawn(move || {
                let _guard = inner.lock().unwrap();
                while !release.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(10));
                }
            })
        };
        // Make sure the holder really has it before shutting down.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while core.inner.try_lock().is_ok() {
            assert!(
                std::time::Instant::now() < deadline,
                "holder never took the lock"
            );
            thread::sleep(Duration::from_millis(5));
        }

        let started = std::time::Instant::now();
        core.shutdown();
        let waited = started.elapsed();
        release.store(true, Ordering::Relaxed);
        holder.join().unwrap();

        assert!(
            waited < Duration::from_secs(4),
            "shutdown blocked for {waited:?} on a lock someone else was holding — that is the hang \
             that made a menu action do nothing at all"
        );
    }

    /// A core with no poller thread must not make `shutdown` wait for one. It used to hold a stop
    /// signal either way, so a `background: false` core sat out the entire timeout waiting for an
    /// exit nobody would ever signal, then blamed the poller for it.
    #[test]
    fn shutdown_returns_at_once_when_there_is_no_poller_thread() {
        let net = MemoryNetwork::new();
        let core = NightdropCore::new_with_transport(Box::new(net.endpoint("me")), None, false);

        let started = std::time::Instant::now();
        core.shutdown();
        assert!(
            started.elapsed() < POLLER_EXIT_TIMEOUT / 4,
            "shutdown waited {:?} for a poller that was never started",
            started.elapsed()
        );
    }

    /// The case that actually bit: the poller is *inside* a relay round-trip (off the core lock,
    /// §1.5.2, holding a RelayClient clone — on Tor, an `Arc<TorClient>` + the runtime) when the
    /// teardown starts. Waiting has to cover that, not just an idle poller between ticks.
    #[test]
    fn shutdown_waits_out_a_relay_poll_that_is_already_in_flight() {
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let dialer: crate::relay_client::RelayDialer = {
            let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
            // Stands in for a Tor relay round-trip: blocks until let go, like a dial that hasn't
            // timed out yet.
            Arc::new(move |_request: &str| -> Result<String> {
                entered.store(true, Ordering::Relaxed);
                while !release.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_millis(5));
                }
                anyhow::bail!("relay unreachable")
            })
        };
        let net = MemoryNetwork::new();
        let core = NightdropCore::new_with_transport(
            Box::new(net.endpoint("me")),
            Some(RelayClient::with_dialer(dialer)),
            true,
        );
        let poller = core
            .poller
            .clone()
            .expect("a background poller was requested");

        // Wait for the poller to be inside the "round-trip" before tearing anything down.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !entered.load(Ordering::Relaxed) {
            assert!(std::time::Instant::now() < deadline, "poller never polled");
            thread::sleep(Duration::from_millis(5));
        }

        let held = Duration::from_millis(200);
        let releaser = {
            let release = Arc::clone(&release);
            thread::spawn(move || {
                thread::sleep(held);
                release.store(true, Ordering::Relaxed);
            })
        };
        let started = std::time::Instant::now();
        core.shutdown();

        let waited = started.elapsed();
        assert!(
            waited >= held / 2,
            "shutdown returned while the poller was still in a relay round-trip"
        );
        // And it got there by *observing* the exit, not by timing out: on a memory transport there
        // is no arti teardown to pay for, so anything near POLLER_EXIT_TIMEOUT means the wait
        // expired and the guarantee is hollow. (The Tor-level equivalent is in `tor_smoke`.)
        assert!(
            waited < POLLER_EXIT_TIMEOUT / 2,
            "shutdown took {waited:?} — it hit its own timeout rather than seeing the poller exit"
        );
        assert!(poller.exited(), "the poller outlived shutdown");
        releaser.join().unwrap();
    }

    // A wipe that leaves `onion-key.sealed` behind: the next identity has a new store key, so the
    // file will not unseal, and reading it unconditionally at start-up fails *every* path —
    // including "set up a new identity", the only way off the load-error screen.
    //
    // The restore path must still fail loudly (silently minting a new address strands every
    // contact), so this pins both halves.
    #[test]
    fn a_stale_onion_key_blocks_a_restore_but_never_a_new_identity() {
        let dir = std::env::temp_dir().join(format!("nd-onion-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.to_str().unwrap();
        let key: crate::storage::StoreKey = [7u8; 32];
        let other: crate::storage::StoreKey = [9u8; 32];

        write_onion_key(path, &key, &[42u8; 64]).unwrap();

        // Restoring, and the key matches: the identity comes back, so the address is kept.
        assert_eq!(
            onion_key_for_start(path, &key, true).unwrap(),
            Some([42u8; 64])
        );
        // Restoring, but the file will not unseal: fail, rather than start on a new address.
        assert!(onion_key_for_start(path, &other, true).is_err());
        // Creating a new identity: the leftover file is simply not consulted. This is the one
        // that was broken — it returned the error above, and nothing could get past it.
        assert_eq!(onion_key_for_start(path, &other, false).unwrap(), None);

        // And the new identity's own key overwrites it, so the leftover does not linger.
        write_onion_key(path, &other, &[1u8; 64]).unwrap();
        assert_eq!(
            onion_key_for_start(path, &other, true).unwrap(),
            Some([1u8; 64])
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    /// arti's on-disk keystore must survive only the one run that still needs it, and in
    /// particular must never be inherited by a NEW identity — which would launch it on the old
    /// `.onion`, reachable by everyone who knew the address the user was walking away from.
    #[test]
    fn a_leftover_arti_keystore_is_never_inherited_by_a_new_identity() {
        let dir = std::env::temp_dir().join(format!("nd-keystore-{}", rand::random::<u64>()));
        let keystore = dir.join("arti-state/keystore");
        let identity = keystore.join("hss/nightdrop/ks_hs_id.ed25519_expanded_private");
        let plant = || {
            std::fs::create_dir_all(identity.parent().unwrap()).unwrap();
            std::fs::write(&identity, b"the previous identity").unwrap();
            assert!(keystore.exists());
        };
        let path = dir.to_str().unwrap();

        // Restoring, no sealed key yet: the migration run (and the run after a backup restore).
        // This is the ONE case arti is still allowed to read it.
        plant();
        drop_superseded_keystore(path, false, true);
        assert!(
            keystore.exists(),
            "the migration run needs the on-disk keystore — removing it here mints a new address \
             and strands every contact"
        );

        // Restoring, identity already sealed: leftovers, including a directory per contact named
        // after their onion address.
        drop_superseded_keystore(path, true, true);
        assert!(!keystore.exists(), "a superseded keystore must not linger");

        // Creating a new identity, with a keystore left behind by a failed wipe or an install that
        // never migrated. This is the case that used to silently reuse the old address.
        plant();
        drop_superseded_keystore(path, false, false);
        assert!(
            !keystore.exists(),
            "a new identity must not inherit the previous one's onion — that is the linkage the \
             whole design exists to prevent"
        );

        // Nothing there at all: no panic, no error.
        drop_superseded_keystore(path, false, false);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Regression (2026-11-17, Windows 11 VM): "Set up a new identity" over an unreadable store left
    /// the previous identity's `client-auth/` behind, and the new onion launched with "restricted
    /// discovery ON (4 authorized client(s))" — its predecessor's contacts. A restricted onion
    /// refuses everyone else, so a Direct-only first contact by QR could not reach it. A new
    /// identity starts with none; a restore keeps them (same identity, same contacts).
    #[test]
    fn a_new_identity_does_not_inherit_the_previous_ones_authorized_clients() {
        let dir = std::env::temp_dir().join(format!("nd-clientauth-{}", rand::random::<u64>()));
        let auth = dir.join("client-auth");
        let plant = || {
            std::fs::create_dir_all(&auth).unwrap();
            std::fs::write(auth.join("old-contact.auth"), b"descriptor:x25519:AAAA").unwrap();
        };
        let path = dir.to_str().unwrap();

        plant();
        drop_superseded_keystore(path, false, true);
        drop_superseded_keystore(path, true, true);
        assert_eq!(
            crate::transport::client_auth::authorized_count(&auth),
            1,
            "a restore is the same identity: its contacts stay authorized"
        );

        drop_superseded_keystore(path, false, false);
        assert_eq!(
            crate::transport::client_auth::authorized_count(&auth),
            0,
            "a new identity must start as a public onion, not restricted to someone else's contacts"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn store_key_round_trips_and_rejects_bad_input() {
        // The zeroization hardening must not change behavior: a generated key still decodes back to
        // its 32 bytes, and malformed input is still rejected.
        let b64 = random_store_key();
        let key = decode_store_key(&b64).expect("a freshly generated key decodes");
        assert_eq!(key.len(), 32);
        assert_eq!(
            decode_store_key(&b64).unwrap(),
            key,
            "decode is deterministic"
        );
        assert!(decode_store_key("not base64!!").is_err());
        // Valid base64 but the wrong length (16 bytes) must be rejected.
        use base64::Engine as _;
        let short = base64::engine::general_purpose::STANDARD.encode([0u8; 16]);
        assert!(decode_store_key(&short).is_err());
    }

    #[test]
    fn a_poisoned_lock_is_recovered_not_fatal() {
        let core = NightdropCore::new();
        core.open_chat(None).unwrap();
        assert_eq!(core.contacts().len(), 1);

        // Poison the inner mutex: a thread panics while holding the guard (join swallows it).
        let inner = Arc::clone(&core.inner);
        let joined = std::thread::spawn(move || {
            let _g = inner.lock().unwrap();
            panic!("boom while holding the core lock");
        })
        .join();
        assert!(joined.is_err(), "the helper thread panicked as intended");
        assert!(core.inner.lock().is_err(), "the mutex is now poisoned");

        // Despite the poison, the core keeps working: reads and mutations both recover the guard.
        assert_eq!(core.contacts().len(), 1);
        core.open_chat(None).unwrap();
        assert_eq!(core.contacts().len(), 2);
        core.send_message(&core.contacts()[0].id, "still alive")
            .unwrap();
    }

    #[test]
    fn background_saves_coalesce_while_user_saves_write_immediately() {
        // §1.5.4: user-initiated saves write now; high-frequency background churn is debounced.
        let dir = std::env::temp_dir().join(format!("nightdrop-154-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state").to_string_lossy().into_owned();
        let key: crate::storage::StoreKey = [3u8; 32];
        let net = MemoryNetwork::new();
        let me = Node::with_identity(LocalIdentity::generate(), Box::new(net.endpoint("me")));
        let mut inner = Inner {
            me,
            demo: None,
            pending_backup: None,
            persist: Some(Persist::new(path.clone(), key)),
        };

        // A synchronous save writes immediately and clears any pending flag.
        inner.save();
        assert!(
            std::path::Path::new(&path).exists(),
            "user save must be immediate"
        );
        let written_at = inner.persist.as_ref().unwrap().last_write;
        assert!(!inner.persist.as_ref().unwrap().pending);

        // A background save inside the window coalesces: no new write, just a pending marker.
        inner.save_soon();
        assert_eq!(
            inner.persist.as_ref().unwrap().last_write,
            written_at,
            "background save within the window must not rewrite"
        );
        assert!(
            inner.persist.as_ref().unwrap().pending,
            "the coalesced change is marked pending"
        );

        // maybe_flush before the window elapses is a no-op...
        inner.maybe_flush();
        assert!(inner.persist.as_ref().unwrap().pending);
        // ...but once the window has passed, the pending change is flushed.
        inner.persist.as_mut().unwrap().last_write =
            std::time::Instant::now() - PERSIST_DEBOUNCE - Duration::from_secs(1);
        inner.maybe_flush();
        assert!(
            !inner.persist.as_ref().unwrap().pending,
            "pending change flushed after the debounce window"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A save still inside its debounce window when the core is shut down must be written, not
    /// dropped: there is no poller left to flush it later, and Exit ends the process right after.
    #[test]
    fn shutdown_writes_a_save_still_waiting_on_its_debounce() {
        let dir = std::env::temp_dir().join(format!("nightdrop-flush-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state").to_string_lossy().into_owned();
        let net = MemoryNetwork::new();
        let me = Node::with_identity(LocalIdentity::generate(), Box::new(net.endpoint("me")));
        let inner = Arc::new(Mutex::new(Inner {
            me,
            demo: None,
            pending_backup: None,
            persist: Some(Persist::new(path.clone(), [4u8; 32])),
        }));
        {
            let mut g = inner.lock().unwrap();
            g.save();
            g.save_soon(); // inside the window: marked pending, not written
            assert!(g.persist.as_ref().unwrap().pending);
        }

        shutdown_core(&inner, None);

        assert!(
            !inner.lock().unwrap().persist.as_ref().unwrap().pending,
            "the pending save was written during shutdown"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slow_relay_poll_does_not_block_ui_calls() {
        use std::time::{Duration, Instant};
        // A relay whose round-trip is deliberately slow (stands in for a laggy Tor circuit): the
        // dialer sleeps, then returns a valid empty-mailbox `Take` response.
        let slow = RelayClient::with_dialer(Arc::new(|_line: &str| {
            std::thread::sleep(Duration::from_millis(1500));
            Ok(r#"{"v":1,"resp":{"ok":true}}"#.to_string())
        }));
        let net = MemoryNetwork::new();
        // Background poller ON: it fires a relay poll immediately on startup.
        let core =
            NightdropCore::new_with_transport(Box::new(net.endpoint("me.onion")), Some(slow), true);

        // Give the poller time to enter the (slow, lock-free) relay drain.
        std::thread::sleep(Duration::from_millis(300));
        // A UI call must return promptly even with that 1.5s relay poll in flight. Before §1.5.2
        // the poller held the core lock across `take`, so this would block ~1.2s.
        let start = Instant::now();
        let _ = core.contacts();
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "UI call blocked {elapsed:?} on an in-flight relay poll (lock held across Tor I/O?)"
        );
    }

    #[test]
    fn loopback_chat_round_trips_through_real_encryption() {
        let core = NightdropCore::new();
        assert!(core.contacts().is_empty());

        let contact = core.open_chat(None).unwrap();
        assert_eq!(contact.their_name, "Anon");
        assert_eq!(core.contacts().len(), 1);

        let history = core.send_message(&contact.id, "hello").unwrap();
        assert_eq!(history.len(), 2);
        assert!(history[0].from_me && history[0].text == "hello");
        assert!(!history[1].from_me && history[1].text == "(echo) hello");

        let history = core.send_message(&contact.id, "again").unwrap();
        assert_eq!(history.len(), 4);
        assert_eq!(history[3].text, "(echo) again");
    }

    #[test]
    fn invite_creates_a_request_that_must_be_authorized() {
        let core = NightdropCore::new();
        // Creating an invite simulates a peer joining -> a pending request appears.
        let _invite = core.create_invite().unwrap();
        assert_eq!(core.incoming_requests().len(), 1);
        assert!(core.contacts().is_empty(), "not a contact until approved");

        let request_id = core.incoming_requests()[0].id.clone();
        core.authorize(&request_id, true).unwrap();
        assert!(core.incoming_requests().is_empty());
        assert_eq!(core.contacts().len(), 1);

        // After approval, messaging works (and the demo peer echoes).
        let history = core.send_message(&request_id, "hi").unwrap();
        assert_eq!(history.last().unwrap().text, "(echo) hi");
    }

    #[test]
    fn declining_an_invite_request_leaves_no_contact() {
        let core = NightdropCore::new();
        core.create_invite().unwrap();
        let request_id = core.incoming_requests()[0].id.clone();
        core.authorize(&request_id, false).unwrap();
        assert!(core.incoming_requests().is_empty());
        assert!(core.contacts().is_empty());
    }

    #[test]
    fn the_relay_list_round_trips_and_reports_what_it_allows() {
        let net = MemoryNetwork::new();
        let relay = RelayClient::new(RelayServer::spawn("127.0.0.1:0").unwrap().to_string());
        let core = NightdropCore::new_with_transport(
            Box::new(net.endpoint("me.onion")),
            Some(relay),
            false,
        );
        let nightdrop = RelayListEntry {
            nightdrop: true,
            onion: String::new(),
        };
        let onion = |o: &str| RelayListEntry {
            nightdrop: false,
            onion: o.to_string(),
        };
        assert_eq!(core.relay_list(), vec![nightdrop.clone()], "a new identity");
        let f = core.relay_features();
        assert!(!f.direct_only && f.short_codes && f.server_backup && f.cover_traffic);
        assert_eq!(f.max_relays, 4);

        core.set_relay_list(vec![onion("mine.onion"), onion(" mine.onion ")])
            .unwrap();
        assert_eq!(core.relay_list(), vec![onion("mine.onion")]);
        let f = core.relay_features();
        assert!(
            f.short_codes && !f.server_backup,
            "no Night Drop, no server backup"
        );

        assert!(core
            .set_relay_list((0..5).map(|i| onion(&format!("{i}.onion"))).collect())
            .is_err());
        // Repeats are not entries, wherever they are in the list.
        let repeats = ["a", "b", "a", "c", "d"].map(|o| onion(&format!("{o}.onion")));
        core.set_relay_list(repeats.to_vec()).unwrap();
        assert_eq!(core.relay_list().len(), 4);
        core.set_relay_list(Vec::new()).unwrap();
        let f = core.relay_features();
        assert!(f.direct_only && !f.short_codes && !f.server_backup && !f.cover_traffic);
    }

    #[test]
    fn a_new_identity_starts_with_the_relay_choice_made_at_setup() {
        let net = MemoryNetwork::new();
        let me = fresh_identity(Box::new(net.endpoint("me")), Some(Vec::new()));
        assert!(me.direct_only(), "direct only, from the first poll");
        assert!(
            me.relays_draining_is_empty(),
            "nothing to drain for a new identity"
        );
        let default = fresh_identity(Box::new(net.endpoint("default")), None);
        assert_eq!(
            default.relay_list(),
            vec![crate::node::RelayEntry::NightDrop]
        );
    }

    #[test]
    fn per_chat_name_and_remote_storage_toggle() {
        let core = NightdropCore::new();
        let contact = core.open_chat(None).unwrap();

        core.set_my_name(&contact.id, "Spectre").unwrap();
        core.set_remote_storage(&contact.id, true).unwrap();
        let c = core.contacts().into_iter().next().unwrap();
        assert_eq!(c.my_name, "Spectre");
        assert!(c.remote_storage);

        core.set_my_name(&contact.id, "   ").unwrap();
        let c = core.contacts().into_iter().next().unwrap();
        assert_eq!(c.my_name, "Anon");
    }

    #[test]
    fn live_flow_two_real_cores_over_an_injected_transport() {
        let net = MemoryNetwork::new();
        let relay_addr = RelayServer::spawn("127.0.0.1:0").unwrap();
        let relay = RelayClient::new(relay_addr.to_string());

        // Two real cores (no demo peers, no background thread — we drive poll_once()).
        let a = NightdropCore::new_with_transport(
            Box::new(net.endpoint("a.onion")),
            Some(relay.clone()),
            false,
        );
        let b = NightdropCore::new_with_transport(
            Box::new(net.endpoint("b.onion")),
            Some(relay.clone()),
            false,
        );

        // A invites; B joins by scanning the QR payload.
        let invite = a.create_invite().unwrap();
        assert!(
            a.incoming_requests().is_empty(),
            "no demo peer in real mode"
        );
        let b_contact = join_polled(&a, &b, &invite.qr_payload, true).unwrap().id;
        // The recipient must approve first (they always require authorization, §5), so the joiner
        // shows a "waiting for approval" notice right after connecting — even on the QR/invite-link
        // path, not just short codes.
        assert!(
            b.messages(&b_contact)
                .iter()
                .any(|m| m.system && m.kind == "await_approval"),
            "joiner sees the awaiting-approval notice after connecting via QR"
        );

        // Sending before approval is refused outright. Otherwise the message would sit in the
        // sender's history looking delivered while the peer's core drops it as unauthorized.
        let refused = b
            .send_message(&b_contact, "too early")
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("accept the chat"),
            "send before approval is refused, got: {refused}"
        );
        assert!(
            !b.messages(&b_contact).iter().any(|m| m.text == "too early"),
            "a refused send leaves nothing behind in the chat"
        );

        // A polls and sees the pending request; approves it.
        a.poll_once().unwrap();
        assert_eq!(a.incoming_requests().len(), 1);
        let a_contact = a.incoming_requests()[0].id.clone();
        a.authorize(&a_contact, true).unwrap();

        // B receives the approval signal, which clears the waiting notice.
        b.poll_once().unwrap();
        assert!(
            !b.messages(&b_contact)
                .iter()
                .any(|m| m.system && m.kind == "await_approval"),
            "the approval signal clears the joiner's waiting notice"
        );

        // B -> A, delivered by A's poll loop.
        b.send_message(&b_contact, "live hello").unwrap();
        a.poll_once().unwrap();
        assert!(a
            .messages(&a_contact)
            .iter()
            .any(|m| !m.from_me && m.text == "live hello"));

        // A -> B.
        a.send_message(&a_contact, "live reply").unwrap();
        b.poll_once().unwrap();
        assert!(b
            .messages(&b_contact)
            .iter()
            .any(|m| !m.from_me && m.text == "live reply"));

        // Offline delivery: B drops off the network; A's send falls back to the relay; B
        // picks it up from its mailbox on the next poll.
        net.disconnect("b.onion");
        a.send_message(&a_contact, "while you were gone").unwrap();
        b.poll_once().unwrap();
        assert_eq!(
            b.messages(&b_contact).last().unwrap().text,
            "while you were gone"
        );
    }

    /// A launch must wait out the core a destroyed UI left running in the same process, not race
    /// it for the state lock. Android keeps the process when the app is swiped away; the next
    /// launch is a fresh engine that cannot reach the old core, whose drop only *asks* its poller
    /// to stop. Here the old poller is held mid-tick (the core lock is taken on another thread,
    /// standing in for a slow Tor dial), so an unwaited launch would find it still running.
    #[test]
    fn a_launch_retires_the_core_an_earlier_ui_left_running() {
        use std::time::{Duration, Instant};

        let relay_addr = RelayServer::spawn("127.0.0.1:0").unwrap().to_string();
        let old = NightdropCore::new_networked("127.0.0.1:0".into(), relay_addr).unwrap();
        register_tor_core(&old.inner, old.poller.as_ref().unwrap());
        let poller = Arc::clone(old.poller.as_ref().unwrap());

        // A tick in progress: the poller cannot finish until this lets go.
        let inner = Arc::clone(&old.inner);
        let tick = thread::spawn(move || {
            let _held = inner.lock().unwrap();
            thread::sleep(Duration::from_millis(1500));
        });
        thread::sleep(Duration::from_millis(100));

        // The engine goes away: Dart's finalizer drops the core, which only asks the poller to stop.
        drop(old);
        assert!(
            !poller.wait_for_exit(Duration::ZERO),
            "the old poller is still running — this is the window a new launch used to hit"
        );

        let started = Instant::now();
        retire_previous_tor_core();
        assert!(
            poller.wait_for_exit(Duration::ZERO),
            "the new launch must not proceed until the old poller has exited"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(1000),
            "it waited for the tick"
        );
        tick.join().unwrap();

        // Nothing is registered any more, so a second launch has nothing to wait for.
        let again = Instant::now();
        retire_previous_tor_core();
        assert!(again.elapsed() < Duration::from_millis(100));
    }

    #[test]
    fn two_networked_clients_pair_and_chat_over_tcp() {
        use std::time::{Duration, Instant};

        let relay_addr = RelayServer::spawn("127.0.0.1:0").unwrap().to_string();

        // Two independent clients on their own TCP listeners + a shared relay (background
        // pollers deliver inbound asynchronously, just like the running app).
        let a = NightdropCore::new_networked("127.0.0.1:0".into(), relay_addr.clone()).unwrap();
        let b = NightdropCore::new_networked("127.0.0.1:0".into(), relay_addr.clone()).unwrap();

        // A makes a short code; B joins by fetching the rendezvous blob and dialing A.
        let code = a.create_short_code_invite().unwrap();
        let b_contact = b.join_via_short_code(&code).unwrap().id;

        // A's poller sees the request; approve it.
        let a_contact = wait_for(Duration::from_secs(5), || {
            a.incoming_requests().first().map(|c| c.id.clone())
        })
        .expect("A receives the pairing request over TCP");
        a.authorize(&a_contact, true).unwrap();

        // Wait until B has actually received the approval: sending before that is refused, since
        // the message would only be dropped by A as unauthorized.
        wait_for(Duration::from_secs(5), || {
            (!b.messages(&b_contact)
                .iter()
                .any(|m| m.system && m.kind == "await_approval"))
            .then_some(())
        })
        .expect("B learns it was approved");

        // B -> A over real TCP sockets.
        b.send_message(&b_contact, "hello from B").unwrap();
        let ok = wait_for(Duration::from_secs(5), || {
            a.messages(&a_contact)
                .iter()
                .any(|m| !m.from_me && m.text == "hello from B")
                .then_some(())
        });
        assert!(ok.is_some(), "A received B's message over TCP");

        // A -> B.
        a.send_message(&a_contact, "hi back from A").unwrap();
        let ok = wait_for(Duration::from_secs(5), || {
            b.messages(&b_contact)
                .iter()
                .any(|m| !m.from_me && m.text == "hi back from A")
                .then_some(())
        });
        assert!(ok.is_some(), "B received A's reply over TCP");

        // Helper: poll a closure until it yields Some or the deadline passes.
        fn wait_for<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if let Some(v) = f() {
                    return Some(v);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            None
        }
    }

    #[test]
    fn short_code_rendezvous_pairing_over_two_cores() {
        use std::time::Duration;

        let net = MemoryNetwork::new();
        let relay = RelayClient::new(RelayServer::spawn("127.0.0.1:0").unwrap().to_string());
        let a = NightdropCore::new_with_transport(
            Box::new(net.endpoint("a")),
            Some(relay.clone()),
            false,
        );
        let b = NightdropCore::new_with_transport(
            Box::new(net.endpoint("b")),
            Some(relay.clone()),
            false,
        );

        // Drive the joiner's interactive SPAKE2 (which blocks on relay round-trips) on a thread
        // while manually pumping the inviter so it answers the opener — these cores have no
        // background poller. Returns the joiner's result.
        let join = |b: &NightdropCore, a: &NightdropCore, code: &str| -> Result<Contact> {
            std::thread::scope(|s| {
                let joiner = s.spawn(|| b.join_via_short_code(code));
                while !joiner.is_finished() {
                    a.poll_once().unwrap(); // services the pending invite (answers SPAKE2)
                    std::thread::sleep(Duration::from_millis(20));
                }
                joiner.join().unwrap()
            })
        };

        // A publishes a short code; B joins via the interactive SPAKE2 handshake.
        let code = a.create_short_code_invite().unwrap();
        // As a phone keyboard delivers it: first letter capitalised, a stray space either side.
        let mut typed: Vec<char> = code.chars().collect();
        typed[0] = typed[0].to_ascii_uppercase();
        let typed = format!(
            " {}\n",
            typed.into_iter().collect::<String>().replace("-c", "-C")
        );
        let b_contact = join(&b, &a, &typed).unwrap().id;

        a.poll_once().unwrap();
        let a_contact = a.incoming_requests()[0].id.clone();
        a.authorize(&a_contact, true).unwrap();

        // B must hear the approval before it may send (see the guard in Node::send).
        b.poll_once().unwrap();
        b.send_message(&b_contact, "short code works").unwrap();
        a.poll_once().unwrap();
        assert!(a
            .messages(&a_contact)
            .iter()
            .any(|m| m.text == "short code works"));

        // A wrong secret derives a different SPAKE2 key, so opening the sealed payload fails —
        // and, crucially, the relay never saw anything it could dictionary-attack offline.
        let code2 = a.create_short_code_invite().unwrap();
        let slot2 = code2.split_once('-').unwrap().0;
        assert!(join(&b, &a, &format!("{slot2}-wrong-secret-words-x")).is_err());
    }

    #[test]
    fn short_code_words_are_distinct_by_prefix() {
        // 64 words, so four distinct ones give 15.2M codes (three guesses ≈ 1 in 5M); no two
        // share their first three letters, so a typo cannot land on another valid word.
        assert_eq!(WORDS.len(), 64);
        let mut prefixes: Vec<&str> = WORDS.iter().map(|w| &w[..3]).collect();
        prefixes.sort();
        prefixes.dedup();
        assert_eq!(
            prefixes.len(),
            WORDS.len(),
            "two words share a 3-letter prefix"
        );
        for w in WORDS {
            assert!((3..=7).contains(&w.len()), "{w}");
            assert!(w.bytes().all(|b| b.is_ascii_lowercase()), "{w}");
        }
    }

    #[test]
    fn a_short_code_secret_is_four_distinct_words_from_the_whole_list() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..2000 {
            let secret = random_secret_words();
            let words: Vec<&str> = secret.split('-').collect();
            assert_eq!(words.len(), 4, "{secret}");
            let distinct: std::collections::HashSet<_> = words.iter().collect();
            assert_eq!(distinct.len(), 4, "{secret}");
            for w in words {
                assert!(WORDS.contains(&w), "{w}");
                seen.insert(w.to_string());
            }
        }
        assert_eq!(seen.len(), WORDS.len(), "every word is drawn");
    }

    #[test]
    fn short_code_has_slot_and_words() {
        let code = random_short_code();
        let parts: Vec<&str> = code.split('-').collect();
        assert_eq!(parts.len(), 4, "slot + 3 words: {code}");
        assert!(parts[0].parse::<u32>().is_ok());
    }

    #[cfg(feature = "tor")]
    #[test]
    fn bridges_are_validated_with_the_same_parser_the_bootstrap_uses() {
        // Android's Tor state dir is app-private, so a user behind a firewall cannot drop bridges.txt
        // in by hand — the editor is the only way in. It must therefore reject exactly what the
        // bootstrap would reject, or a user copying bridges over a censored link gets "saved" for a
        // line that silently does nothing. See docs/design/android-bridges.md.
        let dir = std::env::temp_dir().join(format!("nd-bridges-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.to_string_lossy().into_owned();

        let text = "# from bridges.torproject.org\n\
                38.229.33.83:80 0BAC39417268B96B9F514E7F63FA6FBA1A788955\n\
                this is not a bridge\n";
        let out = write_bridges(dir.clone(), text.to_string()).unwrap();
        assert_eq!(out.accepted, 1);
        assert_eq!(out.rejected.len(), 1);
        assert_eq!(out.rejected[0].line, "this is not a bridge");
        assert!(
            !out.rejected[0].reason.is_empty(),
            "the user must be told why"
        );

        // The comment survives — a user's own note about where the bridges came from is worth keeping.
        let saved = read_bridges(dir.clone());
        assert!(saved.contains("# from bridges.torproject.org"));
        assert!(saved.contains("38.229.33.83:80"));
        assert!(
            !saved.contains("this is not a bridge"),
            "rejects are not written"
        );

        // Clearing removes the file, so bootstrap takes the same "no bridges" path as a fresh install
        // rather than reading an empty one.
        write_bridges(dir.clone(), String::new()).unwrap();
        assert!(read_bridges(dir.clone()).is_empty());
        assert!(!std::path::Path::new(&format!("{dir}/bridges.txt")).exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn cover_traffic_intervals_are_random_and_floored() {
        // #4: a fixed cadence is its own fingerprint — an observer subtracts every post on a
        // 30-minute boundary and reads what's left — so intervals are drawn from an exponential
        // distribution. Assert they actually vary, and that the floor holds against its long tail
        // (which would otherwise burst, costing the user battery and the relay operator bandwidth).
        let draws: Vec<Duration> = (0..200).map(|_| next_cover_delay()).collect();
        let unique: std::collections::HashSet<u64> =
            draws.iter().map(|d| d.as_millis() as u64).collect();
        assert!(unique.len() > 100, "intervals must not be a fixed period");
        assert!(
            draws.iter().all(|d| *d >= COVER_MIN),
            "no draw may fall below the floor"
        );
        // Sanity on the shape: an exponential around COVER_MEAN should not have every draw pinned
        // at the floor, or the randomness is doing nothing.
        assert!(
            draws.iter().any(|d| *d > COVER_MEAN),
            "the distribution should reach past its mean"
        );
    }

    #[test]
    fn server_backup_opt_in_returns_a_one_time_password_and_exact_expiry() {
        let relay_addr = RelayServer::spawn("127.0.0.1:0").unwrap().to_string();
        let a = NightdropCore::new_networked("127.0.0.1:0".into(), relay_addr).unwrap();

        let info = a.create_server_backup(24, true).unwrap();
        assert!(
            !info.password.is_empty(),
            "a recovery password is returned once"
        );
        assert!(info.expires_at_secs > now_secs(), "expiry is in the future");
        assert!(
            info.expires_at_secs <= now_secs() + 24 * 3600 + 5,
            "24h backup expires ~24h out"
        );

        // The TTL is clamped to the 36h cap even if a longer window is requested.
        let capped = a.create_server_backup(999, true).unwrap();
        assert!(
            capped.expires_at_secs <= now_secs() + 36 * 3600 + 5,
            "clamped to 36h"
        );

        // Two backups mint independent one-time passwords (never reused/persisted).
        assert_ne!(info.password, capped.password);
    }

    #[test]
    fn server_backup_requires_a_relay() {
        // With no relay attached, server backup is unavailable (nowhere to store the blob).
        let net = MemoryNetwork::new();
        let a = NightdropCore::new_with_transport(Box::new(net.endpoint("a")), None, false);
        assert!(a.create_server_backup(24, true).is_err());
    }

    /// Join `b` from `link` while both cores poll, as their pollers would: the QR join waits for
    /// the inviter's ML-KEM key, which arrives through `b`'s own inbound processing.
    fn join_polled(
        a: &NightdropCore,
        b: &NightdropCore,
        link: &str,
        a_polls: bool,
    ) -> Result<Contact> {
        let done = AtomicBool::new(false);
        thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    if a_polls {
                        let _ = a.poll_once();
                    }
                    let _ = b.poll_once();
                    thread::sleep(Duration::from_millis(10));
                }
            });
            let joined = b.connect_via_qr(link);
            done.store(true, Ordering::Relaxed);
            joined
        })
    }

    fn two_cores() -> (MemoryNetwork, NightdropCore, NightdropCore) {
        let net = MemoryNetwork::new();
        let a = NightdropCore::new_with_transport(Box::new(net.endpoint("a.onion")), None, true);
        let b = NightdropCore::new_with_transport(Box::new(net.endpoint("b.onion")), None, false);
        (net, a, b)
    }

    /// A QR carries the hash of the ML-KEM key, not the key, so it stays scannable
    /// (`docs/design/post-quantum.md` §4.3); a short-code response still carries the key itself.
    #[test]
    fn a_qr_invite_carries_the_key_hash_and_stays_small() {
        let (_net, a, _b) = two_cores();
        let link = a.create_invite().unwrap().qr_payload;
        assert!(link.contains("&pqh="), "{link}");
        assert!(!link.contains("&pq="), "{link}");
        assert!(link.len() < 400, "{} chars: {link}", link.len());
    }

    /// A shared link wrapped across lines by a mail or chat app still pairs — over a hybrid session,
    /// with the key fetched from the inviter and checked against the link's hash.
    #[test]
    fn a_wrapped_invite_link_still_pairs() {
        let (_net, a, b) = two_cores();
        let link = a.create_invite().unwrap().qr_payload;
        let wrapped: String = link
            .as_bytes()
            .chunks(76)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect::<Vec<_>>()
            .join("\r\n ");
        let contact = join_polled(&a, &b, &format!("  {wrapped}\n"), true).unwrap();
        a.poll_once().unwrap();
        assert_eq!(a.incoming_requests().len(), 1);
        let notice = |c: &NightdropCore, id: &str| {
            c.messages(id).iter().any(|m| m.kind == "classical_pairing")
        };
        assert!(!notice(&b, &contact.id), "hybrid: no older-app notice");
    }

    /// A key that does not match the QR's hash stops the join before anything is spent; the same
    /// invite still pairs from its real link.
    #[test]
    fn a_key_that_does_not_match_the_qr_stops_the_join() {
        let (_net, a, b) = two_cores();
        let link = a.create_invite().unwrap().qr_payload;
        let other = crate::pqkem::key_hash(&crate::pqkem::public_from_seed(&[7u8; 64])).unwrap();
        let (head, _) = link.split_once("&pqh=").unwrap();
        let rest = link.split_once("&pqh=").unwrap().1;
        let tail = rest
            .split_once('&')
            .map(|(_, t)| format!("&{t}"))
            .unwrap_or_default();
        let forged = format!("{head}&pqh={other}{tail}");
        let err = join_polled(&a, &b, &forged, true).unwrap_err();
        assert!(format!("{err:#}").contains("doesn't match"), "{err:#}");
        assert!(b.contacts().is_empty());
        a.poll_once().unwrap();
        assert!(a.incoming_requests().is_empty());
        join_polled(&a, &b, &link, true).unwrap();
        a.poll_once().unwrap();
        assert_eq!(a.incoming_requests().len(), 1);
    }

    /// The same QR scanned again while its join is still fetching the key (the user left the screen
    /// and scanned again), and once more after it joined: one chat, one request, and every scan
    /// returns that chat. Each used to start its own fetch; the first took the key and the others
    /// waited out the deadline, showing "Couldn't reach" for a pairing that had worked (S10,
    /// 2026-12-06).
    #[test]
    fn scanning_the_same_qr_again_joins_once() {
        let (_net, a, b) = two_cores();
        let link = a.create_invite().unwrap().qr_payload;
        let (answer, done) = (AtomicBool::new(false), AtomicBool::new(false));
        let (first, second) = thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    if answer.load(Ordering::Relaxed) {
                        let _ = a.poll_once();
                    }
                    let _ = b.poll_once();
                    thread::sleep(Duration::from_millis(10));
                }
            });
            let first = s.spawn(|| b.connect_via_qr(&link));
            thread::sleep(Duration::from_millis(100));
            let second = s.spawn(|| b.connect_via_qr(&link));
            thread::sleep(Duration::from_millis(100)); // both are waiting for the key now
            answer.store(true, Ordering::Relaxed);
            let joined = (first.join().unwrap(), second.join().unwrap());
            done.store(true, Ordering::Relaxed);
            joined
        });
        let (first, second) = (first.unwrap(), second.unwrap());
        assert_eq!(second.id, first.id);
        assert_eq!(
            b.connect_via_qr(&link).unwrap().id,
            first.id,
            "a later rescan"
        );
        assert_eq!(b.contacts().len(), 1);
        a.poll_once().unwrap();
        assert_eq!(a.incoming_requests().len(), 1);
    }

    /// Asynchronous like Tor, and its first `fails` dials fail, as a Tor dial to an onion that
    /// cannot be reached yet does.
    struct FlakyDial {
        inner: crate::transport::MemoryTransport,
        fails: std::sync::atomic::AtomicUsize,
    }

    impl Transport for FlakyDial {
        fn address(&self) -> crate::transport::Address {
            self.inner.address()
        }
        fn send(&self, peer: &str, frame: &[u8]) -> Result<()> {
            let left = self.fails.load(Ordering::SeqCst);
            if left > 0 {
                self.fails.store(left - 1, Ordering::SeqCst);
                anyhow::bail!("peer dial timed out");
            }
            self.inner.send(peer, frame)
        }
        fn try_recv(&self) -> Option<(crate::transport::Address, Vec<u8>)> {
            self.inner.try_recv()
        }
        fn is_synchronous(&self) -> bool {
            false
        }
    }

    /// A key request whose dial failed is sent again soon, not at the next [`PQ_KEY_RESEND`] slot:
    /// a failed Tor dial takes 15 s, so waiting out a 30 s slot after it added ~15 s idle per miss
    /// (S10, 2026-12-06: two misses, 71 s from scan to Hello).
    #[test]
    fn a_failed_key_request_dial_is_retried_soon() {
        let net = MemoryNetwork::new();
        let a = NightdropCore::new_with_transport(Box::new(net.endpoint("a.onion")), None, true);
        let flaky = FlakyDial {
            inner: net.endpoint("b.onion"),
            fails: std::sync::atomic::AtomicUsize::new(4),
        };
        let b = NightdropCore::new_with_transport(Box::new(flaky), None, false);
        let link = a.create_invite().unwrap().qr_payload;
        let started = std::time::Instant::now();
        join_polled(&a, &b, &link, true).unwrap();
        // Four misses a PQ_KEY_RESEND (1.5 s here) apart would take 6 s, past PQ_KEY_WAIT; retried
        // soon, they cost one 250 ms wait each.
        assert!(
            started.elapsed() < Duration::from_millis(1_500),
            "{:?}",
            started.elapsed()
        );
    }

    /// No answer from the inviter: the join gives up with a clear error and creates nothing.
    #[test]
    fn a_qr_join_with_no_answer_gives_up_cleanly() {
        let net = MemoryNetwork::new();
        // No poller: nothing ever answers.
        let a = NightdropCore::new_with_transport(Box::new(net.endpoint("a.onion")), None, false);
        let b = NightdropCore::new_with_transport(Box::new(net.endpoint("b.onion")), None, false);
        let link = a.create_invite().unwrap().qr_payload;
        let err = join_polled(&a, &b, &link, false).unwrap_err();
        assert!(format!("{err:#}").contains("Couldn't reach"), "{err:#}");
        assert!(b.contacts().is_empty());
    }

    /// An invite with no ML-KEM key (an older inviter) pairs classically, and both sides are told
    /// why the chat lacks post-quantum protection.
    #[test]
    fn a_classical_pairing_tells_both_sides() {
        let (_net, a, b) = two_cores();
        let link = a.create_invite().unwrap().qr_payload;
        let (head, rest) = link.split_once("&pqh=").unwrap();
        let tail = rest
            .split_once('&')
            .map(|(_, t)| format!("&{t}"))
            .unwrap_or_default();
        let old = format!("{head}{tail}");
        let contact = b.connect_via_qr(&old).unwrap();
        a.poll_once().unwrap();
        let req = a.incoming_requests();
        assert_eq!(req.len(), 1);
        let notice = |c: &NightdropCore, id: &str| {
            c.messages(id).iter().any(|m| m.kind == "classical_pairing")
        };
        assert!(notice(&b, &contact.id), "joiner told");
        assert!(notice(&a, &req[0].id), "inviter told");
    }
}
