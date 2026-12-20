//! Embedded Tor transport via [arti](https://gitlab.torproject.org/tpo/core/arti)
//! (`ARCHITECTURE.md` §6), behind the `tor` feature. It implements the synchronous
//! [`Transport`] trait by running an async arti client + onion service on a background
//! tokio runtime and bridging inbound frames over a channel — async stays isolated here.
//!
//! * **Address**: our `.onion` (the onion service hides the *caller*, so peers learn our
//!   reply address from the `Hello` frame, not from the transport).
//! * **Inbound**: launch an onion service; for each rendezvous stream, read one
//!   length-prefixed frame and hand it to the core.
//! * **Outbound**: dial the peer's `.onion` and write one length-prefixed frame.
//!
//! NOTE: bootstrapping a real Tor circuit needs the network and takes time, so this path
//! is not exercised by the unit tests; it is compiled under `--features tor`.

use std::collections::HashMap;
use std::str::FromStr;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use arti_client::config::pt::TransportConfigBuilder;
use arti_client::config::{BridgeConfigBuilder, PtTransportName, TorClientConfigBuilder};
use arti_client::{DataStream, TorClient, TorClientConfig};
use futures::{AsyncReadExt, AsyncWriteExt, StreamExt};
use safelog::DisplayRedacted as _;
use tokio::runtime::Runtime;
use tor_cell::relaycell::msg::Connected;
use tor_config_path::CfgPath;
use tor_hscrypto::pk::HsId;
use tor_hsservice::config::restricted_discovery::DirectoryKeyProviderBuilder;
use tor_hsservice::config::{OnionServiceConfig, OnionServiceConfigBuilder, TokenBucketConfig};
use tor_hsservice::{handle_rend_requests, HsNickname, RunningOnionService};
use tor_keymgr::KeystoreSelector;
use tor_llcrypto::pk::ed25519;
use tor_rtcompat::PreferredRuntime;

use crate::lifecycle::{ExitGuard, StopSignal};
// The virtual port a relay's onion is dialed on lives with the protocol, so the core's transport
// and the relay binary's own self-dial watchdog cannot drift apart on it.
use crate::relay_client::RELAY_PORT;
use crate::transport::inbound::InboundBudget;
use crate::transport::{client_auth, Address, Transport};
use crate::Result;

/// Install a tracing subscriber that forwards arti's own logs to the diagnostics channel
/// (`nd-tor` on Android / stderr on desktop). Guarded by a `Once` and only ever called when
/// diagnostics are enabled, so a normal release never installs it and stays silent. Filters to the
/// bootstrap-relevant targets (guards, circuits, directory download, channels) and both
/// onion-service sides (`tor_hsservice` publishing ours, `tor_hsclient` dialling a peer's) at debug.
fn install_arti_tracing() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        use tracing_subscriber::fmt;
        use tracing_subscriber::EnvFilter;
        let filter = EnvFilter::try_new(
            "info,arti_client=debug,tor_guardmgr=debug,tor_circmgr=debug,tor_dirmgr=debug,\
             tor_chanmgr=debug,tor_netdir=info,tor_proto=info,tor_hsservice=debug,\
             tor_hsclient=debug",
        )
        .unwrap_or_else(|_| EnvFilter::new("info"));
        let _ = fmt()
            .with_env_filter(filter)
            .with_ansi(false)
            .with_target(true)
            .with_writer(ArtiDiagWriter::default)
            .try_init();
    });
}

/// Per-`connect()` chatter with no diagnostic value, dropped before it reaches the log.
///
/// Every relay request opens a fresh stream and arti logs both of these each time, so while a
/// short-code invite is outstanding (rendezvous polling every 2 s) they bury everything else.
/// Filtered by message rather than by lowering `arti_client`/`tor_dirmgr` to `info`, because their
/// debug output is what explains a stuck bootstrap.
const ARTI_NOISE: [&str; 2] = [
    "Attempted to bootstrap twice; ignoring",
    "It appears we have the lock on our state files",
];

/// A `std::io::Write` that turns each completed line from the tracing formatter into one
/// [`crate::diag::emit_tor`] call. A fresh instance is made per event (usually one line ending in
/// `\n`; an error with a backtrace spans several), so the rate limiter is asked once, on the
/// event's first line, and its answer covers the rest.
#[derive(Default)]
struct ArtiDiagWriter {
    buf: Vec<u8>,
    admitted: Option<bool>,
}
impl ArtiDiagWriter {
    fn emit(&mut self, line: &str) {
        if ARTI_NOISE.iter().any(|n| line.contains(n)) {
            return;
        }
        let admitted = *self
            .admitted
            .get_or_insert_with(|| crate::diag::admit_tor_event(line));
        if admitted {
            crate::diag::emit_tor(line);
        }
    }
}
impl std::io::Write for ArtiDiagWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        while let Some(nl) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=nl).collect();
            let line = String::from_utf8_lossy(&line);
            self.emit(line.trim_end());
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            self.emit(String::from_utf8_lossy(&rest).trim_end());
        }
        Ok(())
    }
}

/// The virtual port our onion service exposes (peers dial `<onion>:NIGHTDROP_PORT`).
const NIGHTDROP_PORT: u16 = 9001;

/// Upper bound on the initial Tor bootstrap. Tor normally connects in well under a minute, but on a
/// blocked/censored or dead network `create_bootstrapped` would otherwise wait indefinitely, leaving
/// the app on a spinner with no way out. On timeout we return a clear error so the UI can offer a
/// retry (and the user can configure bridges — see `docs/bridges.md`). Generous, to avoid failing a
/// merely-slow first run.
const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(120);

/// Close a kept-warm outbound stream once it's been idle this long (privacy: don't hold a
/// continuously-observable connection longer than needed; per-peer, so contacts stay
/// circuit-isolated by arti's per-`.onion` routing).
const IDLE_TIMEOUT: Duration = Duration::from_secs(90);

/// Close an **inbound** stream that has carried no frame for this long. Senders close a warm stream
/// after [`IDLE_TIMEOUT`] plus up to one [`IDLE_SWEEP`] (two minutes at most), so a real peer
/// never meets this; it exists so a silent stream cannot sit on our onion for good.
const INBOUND_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Streams one circuit may hold open to our onion at once. arti's default is 65,535; a contact uses
/// one warm stream, plus a few while a send overlaps a reconnect. The relay's limit, for the same
/// reason.
const INBOUND_STREAMS_PER_CIRCUIT: u32 = 16;

/// Introduction requests each of a device's introduction points passes on: per second, and the
/// burst. Enforced by the intro points themselves (the `DOS_PARAMS` extension), so a flood of
/// connection attempts at a device's onion is dropped in the Tor network instead of waking the
/// phone for each one. A request is one new connection from a contact or an inviter, which happens
/// a few times a minute at most; the burst covers every contact reconnecting at once.
const INBOUND_INTRO_RATE: u32 = 5;
const INBOUND_INTRO_BURST: u32 = 100;

/// How often the reaper looks for streams that have gone idle. Interruptible (it sleeps on the
/// transport's [`StopSignal`]), so this only sets how *late* a stream is closed, never how long a
/// teardown waits.
const IDLE_SWEEP: Duration = Duration::from_secs(30);

/// How long [`TorTransport`]'s drop waits for the idle reaper to let go of the tokio runtime.
/// The reaper wakes from the stop signal immediately, so reaching this bound means it is stuck
/// closing a stream; we log and move on rather than block a logout or a wipe.
const REAPER_EXIT_TIMEOUT: Duration = Duration::from_secs(1);

/// How often an in-flight relay request re-checks whether the transport is closing. Only ticks
/// while a request is actually outstanding, and 100ms is far below every timeout it races.
const CLOSE_CHECK_INTERVAL: Duration = Duration::from_millis(100);

/// Cap a single **direct peer** dial. `send` runs while the core lock is held, so an unbounded
/// dial to an offline peer would freeze every other UI call (and the poller) for as long as arti
/// keeps retrying — up to minutes with a high `HS_CONNECT_ATTEMPTS`. An online peer connects well
/// within this; a slow/offline one fails fast so `send` falls back to the relay (or defers the
/// retry to the poller) instead of blocking. The message is never lost — only delivery is deferred.
const PEER_DIAL_TIMEOUT: Duration = Duration::from_secs(15);

/// Cap a single **relay** connect. Bounds a hung dial without defeating persistence: the callers
/// that need to punch through a flaky path (pairing's `run_join_handshake`, the relay-retry
/// poller) loop over their own schedule, each iteration a fresh, individually-bounded attempt.
const RELAY_DIAL_TIMEOUT: Duration = Duration::from_secs(30);

/// Cap how long a **connected** relay exchange — or a peer send — may go without moving a byte.
/// Without it, a circuit that stalls after the connect hangs the calling thread for good, and that
/// thread is the poller, which then drains, sends and retries nothing for the rest of the run. A
/// stall bound, not a total one, so a legitimately large blob (up to the relay's 150 MB) still
/// completes.
const RELAY_STALL_TIMEOUT: Duration = Duration::from_secs(60);

/// Write `bytes`, failing if any chunk makes no progress within `stall`.
async fn write_all_stalling<W: futures::AsyncWrite + Unpin>(
    w: &mut W,
    bytes: &[u8],
    stall: Duration,
) -> Result<()> {
    for chunk in bytes.chunks(64 * 1024) {
        tokio::time::timeout(stall, w.write_all(chunk))
            .await
            .map_err(|_| anyhow::anyhow!("relay request stalled while sending"))??;
    }
    tokio::time::timeout(stall, w.flush())
        .await
        .map_err(|_| anyhow::anyhow!("relay request stalled while sending"))??;
    Ok(())
}

/// Read one `\n`-terminated line, failing if no byte arrives within `stall` or if it grows past
/// `max` bytes. EOF before the newline returns what arrived, as `read_line` did.
async fn read_line_stalling<R: futures::AsyncRead + Unpin>(
    r: &mut R,
    stall: Duration,
    max: usize,
) -> Result<String> {
    let mut line = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let n = tokio::time::timeout(stall, r.read(&mut chunk))
            .await
            .map_err(|_| anyhow::anyhow!("relay response stalled"))??;
        if n == 0 {
            break;
        }
        let (take, done) = match chunk[..n].iter().position(|&b| b == b'\n') {
            Some(end) => (end + 1, true),
            None => (n, false),
        };
        anyhow::ensure!(
            line.len() + take <= max,
            "relay response longer than {max} bytes; dropped"
        );
        line.extend_from_slice(&chunk[..take]);
        if done {
            break;
        }
    }
    String::from_utf8(line).map_err(|_| anyhow::anyhow!("relay response was not UTF-8"))
}

/// Outbound streams we hold open per peer to avoid re-dialing the onion for every frame.
type OutStreams = Arc<Mutex<HashMap<Address, (DataStream, Instant)>>>;

/// Refuse anything but a valid v3 onion address (checksum and version included).
///
/// Peer and relay addresses arrive from outside — a scanned invite, the address a joiner states in
/// its Hello, a contact's Address or RelaySet frame — and arti dials whatever it is given, routing
/// a plain hostname or IP through an exit node. A crafted invite or contact could therefore make
/// this app send pairing frames (our identity key and onion in their clear routing fields) or relay
/// requests over clearnet TCP, readable by the exit operator. Only onions are ever meant to be
/// dialed, so nothing else is. The address is not echoed: diagnostics never name one.
fn require_onion(addr: &str) -> Result<()> {
    HsId::from_str(addr).map(|_| ()).map_err(|_| {
        anyhow::anyhow!("refusing to dial a peer or relay that is not an onion address")
    })
}

/// A [`Transport`] backed by an embedded Tor client + onion service.
pub struct TorTransport {
    onion: Address,
    runtime: Arc<Runtime>,
    client: Arc<TorClient<PreferredRuntime>>,
    inbound: Mutex<Receiver<(Address, Vec<u8>)>>,
    /// Bytes of inbound frames read and not yet taken by the core (`transport::inbound`).
    inbound_budget: InboundBudget,
    /// Warm outbound streams, one per peer `.onion` (reused across frames, idle-closed).
    out_streams: OutStreams,
    /// Raised when this transport is dropped. Stops the idle reaper *and* cancels any relay
    /// request in flight on a dialer we handed out — see [`Self::make_relay_dialer`].
    closing: Arc<StopSignal>,
    /// Directory of authorized-client keys backing onion client authorization (restricted
    /// discovery, #22). The node writes/removes `<nickname>.auth` files here as contacts are
    /// added/deleted (see [`client_auth`]); arti watches it. `None` = client auth not in use.
    auth_dir: Option<String>,
    // Keep the running service alive for the lifetime of the transport.
    _service: Arc<RunningOnionService>,
    /// The service nickname, kept so [`onion_key_material`](Self::onion_key_material) can name the
    /// identity key in the keystore after launch.
    nickname: HsNickname,
    /// Last onion-service state seen by [`published`](Transport::published), so only transitions
    /// are logged rather than one line per poll.
    last_state: Mutex<String>,
    /// Whether the service has ever been fully reachable this run — see
    /// [`published`](Transport::published) for why that answer is monotonic.
    ever_published: std::sync::atomic::AtomicBool,
    /// One arti isolation token per caller-chosen group (`relay_dialer_isolated`). Streams with the
    /// same token may share circuits; different tokens never do. Bounded: cleared past
    /// [`MAX_ISOLATION_GROUPS`], which only costs fresh circuits.
    isolation: Mutex<HashMap<u64, arti_client::IsolationToken>>,
}

/// Enough for a day's polling fragments on every epoch, plus one posting group per contact, with
/// room to spare; beyond it the map is cleared rather than grown.
const MAX_ISOLATION_GROUPS: usize = 512;

impl Drop for TorTransport {
    fn drop(&mut self) {
        // Stop the idle reaper and wait for it, bounded. The reaper holds an `Arc<Runtime>`, and
        // arti's own background tasks live on that runtime holding the state manager that owns the
        // exclusive on-disk lock — so a reaper still asleep keeps that lock held after the
        // transport is otherwise gone. It used to sleep a flat 30s between sweeps, which is a
        // 30-second window in which a rebuilt client (guard heal, restore) comes up read-only.
        self.closing.stop();
        if !self.closing.wait_for_exit(REAPER_EXIT_TIMEOUT) {
            crate::diag!(
                "tor: the idle-stream reaper is still running {}s after the transport was \
                 dropped — arti's state lock is released late, so a client rebuilt right now may \
                 come up read-only",
                REAPER_EXIT_TIMEOUT.as_secs()
            );
        }
    }
}

impl TorTransport {
    /// Bootstrap Tor, launch our onion service, and start accepting inbound frames.
    /// Blocking; can take a while on first run (descriptor publication).
    ///
    /// `state_dir`, when set, is a writable base directory for arti's state + cache. It is
    /// **required on Android** (the default `${ARTI_LOCAL_DATA}` does not resolve in the app
    /// sandbox); on desktop, pass `None` to use arti's standard per-user locations.
    /// `onion_key` is the 64-byte expanded ed25519 secret for our onion identity, held in our own
    /// sealed store rather than arti's keystore (`docs/design/onion-key-at-rest.md`). `Some` on
    /// every run after the first: it is inserted into the in-memory keystore **before** the service
    /// launches, so the address survives restarts. `None` means "first run" and lets arti generate
    /// one, which the caller then reads back with [`onion_key_material`](Self::onion_key_material)
    /// and persists.
    ///
    /// Passing `None` when a key *does* exist would mint a **new identity** — a new address, every
    /// contact stranded with no notice. The caller must never do that on a failed read; it must
    /// fail instead. See §4 of the design note.
    pub fn bootstrap(
        nickname: &str,
        state_dir: Option<&str>,
        client_auth_dir: Option<&str>,
        onion_key: Option<[u8; 64]>,
    ) -> Result<Self> {
        // First, so a panic anywhere in Tor's start-up still leaves an `nd-panic` line in logcat.
        crate::diag::install_panic_hook();
        // rustls 0.23 needs a process-default crypto provider before any TLS config is
        // built; install ring once (ignore the error if another call already did).
        let _ = rustls::crypto::ring::default_provider().install_default();
        // When diagnostics are on, route arti's own tracing (guard/circuit/dir-download/bootstrap)
        // to the diag channel so a stuck bootstrap in the field shows *why*. No-op in a release.
        if crate::diag::enabled() {
            install_arti_tracing();
        }
        let on_disk_keystore = keystore_is_on_disk(state_dir, nickname, onion_key.is_some());
        if on_disk_keystore {
            crate::diag!(
                "tor: reading the onion identity from the on-disk keystore once, to move it into \
                 the sealed store; later runs keep the keystore in memory"
            );
        }
        if !on_disk_keystore {
            forget_stale_ipts(state_dir, nickname);
        }
        // The runtime must exist before the config: the WebTunnel transport (if built in) runs an
        // async SOCKS listener that the config then points arti at.
        let runtime = Arc::new(Runtime::new().context("tokio runtime")?);
        let webtunnel_proxy = spawn_webtunnel_proxy(&runtime, state_dir)?;
        let config = tor_config(state_dir, on_disk_keystore, webtunnel_proxy)?;
        let nickname_owned: HsNickname = nickname.parse().context("onion service nickname")?;
        let auth_dir = client_auth_dir.map(str::to_string);
        let auth_dir_for_svc = auth_dir.clone();
        let inbound_budget = InboundBudget::default();
        let (onion, client, service, inbound_rx) = runtime.block_on(async {
            // Bound the bootstrap so a blocked/dead network fails cleanly instead of hanging the
            // app forever (the UI then offers a retry; bridges can help — docs/bridges.md).
            let client =
                tokio::time::timeout(BOOTSTRAP_TIMEOUT, TorClient::create_bootstrapped(config))
                    .await
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "Tor didn't connect within {}s — check your connection and try again",
                            BOOTSTRAP_TIMEOUT.as_secs()
                        )
                    })?
                    .context("bootstrap Tor")?;

            let nickname: HsNickname = nickname.parse().context("onion service nickname")?;
            // Restore our identity into the in-memory keystore before the service starts. arti
            // would otherwise generate a fresh one and we would come up on a different address.
            if let Some(bytes) = onion_key {
                let expanded = ed25519::ExpandedKeypair::from_secret_key_bytes(bytes)
                    .ok_or_else(|| anyhow::anyhow!("stored onion key is malformed"))?;
                let spec = tor_hsservice::HsIdKeypairSpecifier::new(nickname.clone());
                client
                    .keymgr()
                    .context("keystore unavailable")?
                    .insert(
                        tor_hscrypto::pk::HsIdKeypair::from(expanded),
                        &spec,
                        KeystoreSelector::Primary,
                        true,
                    )
                    .context("restore onion identity into the keystore")?;
                crate::diag!("tor: restored the saved onion identity into the in-memory keystore");
            } else {
                crate::diag!("tor: no saved onion identity — arti will generate one (first run)");
            }
            // Whether our onion is restricted decides who can reach us at all: a peer we haven't
            // authorized can't even fetch the descriptor, so a brand-new contact's Hello has to
            // come via the relay (#22). Worth knowing when a chat request never arrives (#6).
            let restricted = auth_dir_for_svc
                .as_deref()
                .map(|d| client_auth::authorized_count(std::path::Path::new(d)))
                .unwrap_or(0);
            crate::diag!(
                "tor: launching onion service — restricted discovery {} ({restricted} authorized \
                 client(s)); while restricted, unauthorized peers must reach us via the relay",
                if restricted > 0 { "ON" } else { "off" }
            );
            let svc_config = onion_service_config(nickname, auth_dir_for_svc.as_deref())?;
            let (service, rend_requests) = client
                .launch_onion_service(svc_config)
                .context("launch onion service")?
                .context("onion service did not start")?;
            let onion = service
                .onion_address()
                .context("onion service has no address yet")?
                .display_unredacted()
                .to_string();

            // Accept rendezvous streams; a kept-warm stream carries MANY length-prefixed
            // frames, so read in a loop until the peer closes it.
            let (tx, rx) = channel::<(Address, Vec<u8>)>();
            let mut streams = handle_rend_requests(rend_requests);
            let readers = inbound_budget.clone();
            tokio::spawn(async move {
                while let Some(request) = streams.next().await {
                    let tx = tx.clone();
                    let budget = readers.clone();
                    tokio::spawn(async move {
                        if let Ok(mut stream) = request.accept(Connected::new_empty()).await {
                            // The caller is anonymous at the transport layer; routing uses
                            // the frame's own ids / advertised reply address.
                            while let Ok(frame) = read_frame(
                                &mut stream,
                                &budget,
                                INBOUND_IDLE_TIMEOUT,
                                RELAY_STALL_TIMEOUT,
                            )
                            .await
                            {
                                let len = frame.len();
                                if tx.send((Address::new(), frame)).is_err() {
                                    budget.release(len); // the transport is gone
                                    break;
                                }
                            }
                        }
                    });
                }
            });

            Ok::<_, anyhow::Error>((onion, client, service, rx))
        })?;

        let out_streams: OutStreams = Arc::new(Mutex::new(HashMap::new()));
        let closing = StopSignal::new();
        spawn_idle_reaper(
            Arc::clone(&runtime),
            Arc::clone(&out_streams),
            Arc::clone(&closing),
        );

        Ok(Self {
            onion,
            runtime,
            client,
            inbound: Mutex::new(inbound_rx),
            inbound_budget,
            out_streams,
            closing,
            auth_dir,
            _service: service,
            nickname: nickname_owned,
            last_state: Mutex::new(String::from("<start>")),
            ever_published: std::sync::atomic::AtomicBool::new(false),
            isolation: Mutex::new(HashMap::new()),
        })
    }

    /// Generate (and store, in arti's keymgr) *our* client descriptor-encryption keypair for
    /// connecting to peer `peer_onion`'s restricted onion, returning the **public** key string
    /// (`descriptor:x25519:…`) to hand the peer during pairing so they can authorize us (#22).
    /// arti uses the stored keypair automatically on future connects to that onion.
    pub fn make_service_discovery_key(&self, peer_onion: &str) -> Result<(String, [u8; 32])> {
        let hsid = HsId::from_str(peer_onion).context("parse peer onion address")?;
        // Generated here rather than by `generate_service_discovery_key`, because arti will only
        // hand back the *public* half afterwards — and we need the secret to persist. Minting it
        // ourselves is the only way to keep a copy.
        let mut bytes = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
        let secret = tor_hscrypto::pk::HsClientDescEncSecretKey::from(
            tor_llcrypto::pk::curve25519::StaticSecret::from(bytes),
        );
        let public = self
            .client
            .insert_service_discovery_key(KeystoreSelector::Primary, hsid, secret)
            .context("install client service-discovery key")?;
        Ok((public.to_string(), bytes))
    }

    /// The 64-byte expanded ed25519 secret for our onion identity, read back out of the in-memory
    /// keystore so the caller can seal it into our own store
    /// (`docs/design/onion-key-at-rest.md`).
    ///
    /// Called once, after a first-run bootstrap that let arti generate the identity. Returns `None`
    /// only if the keystore has no such key, which would mean the service launched without one —
    /// the caller must treat that as a failure rather than carrying on, or the next start mints a
    /// different address.
    pub fn onion_key_material(&self) -> Option<[u8; 64]> {
        let spec = tor_hsservice::HsIdKeypairSpecifier::new(self.nickname.clone());
        let keypair: tor_hscrypto::pk::HsIdKeypair =
            self.client.keymgr().ok()?.get(&spec).ok()??;
        let expanded: &ed25519::ExpandedKeypair = keypair.as_ref();
        Some(expanded.to_secret_key_bytes())
    }

    /// A [`RelayDialer`](crate::relay_client::RelayDialer) that round-trips one newline-JSON relay
    /// request to `relay_onion` over this Tor client. Build it **before** the transport is moved
    /// into the node (it captures clones of the arti client + runtime), then hand it to
    /// `RelayClient::with_dialer`. This is how the relay is reached over Tor (§11.2).
    ///
    /// The request is raced against this transport's `closing` signal, so a dial in flight when the
    /// transport is dropped gives up within [`CLOSE_CHECK_INTERVAL`] instead of holding the arti
    /// client for the rest of its [`RELAY_DIAL_TIMEOUT`]. That matters because the background
    /// poller runs these off the core lock: without the cancellation, a teardown during a relay
    /// poll leaves the poller — and therefore arti's on-disk state lock — alive for up to 30s, and
    /// a core rebuilt in that window comes up read-only (see [`NightdropCore::shutdown`]).
    ///
    /// [`NightdropCore::shutdown`]: crate::api::NightdropCore::shutdown
    pub fn make_relay_dialer(&self, relay_onion: String) -> crate::relay_client::RelayDialer {
        self.relay_dialer_with(relay_onion, None)
    }

    /// [`make_relay_dialer`](Self::make_relay_dialer) on the circuits of one isolation group.
    fn relay_dialer_with(
        &self,
        relay_onion: String,
        isolation: Option<arti_client::IsolationToken>,
    ) -> crate::relay_client::RelayDialer {
        let mut prefs = arti_client::StreamPrefs::new();
        if let Some(token) = isolation {
            prefs.set_isolation(token);
        }
        let client = Arc::clone(&self.client);
        let runtime = Arc::clone(&self.runtime);
        let closing = Arc::clone(&self.closing);
        Arc::new(move |request_line: &str| -> Result<String> {
            require_onion(&relay_onion)?;
            let req = if request_line.ends_with('\n') {
                request_line.to_string()
            } else {
                format!("{request_line}\n")
            };
            runtime.block_on(async {
                let exchange = async {
                    // One retry, only for a circuit that died under the stream being opened
                    // (`circuit_closed_under_stream`): nothing has been sent yet, and arti builds
                    // or picks another circuit for the second attempt. Both share the one timeout.
                    let connect = async {
                        let target = (relay_onion.as_str(), RELAY_PORT);
                        match client.connect_with_prefs(target, &prefs).await {
                            Err(e) if circuit_closed_under_stream(&e) => {
                                crate::diag!(
                                    "relay: circuit closed while opening a stream — retrying once"
                                );
                                client.connect_with_prefs(target, &prefs).await
                            }
                            other => other,
                        }
                    };
                    let mut stream = tokio::time::timeout(RELAY_DIAL_TIMEOUT, connect)
                        .await
                        .map_err(|_| anyhow::anyhow!("relay dial timed out"))?
                        .with_context(|| format!("relay connect {relay_onion}"))?;
                    write_all_stalling(&mut stream, req.as_bytes(), RELAY_STALL_TIMEOUT).await?;
                    read_line_stalling(
                        &mut stream,
                        RELAY_STALL_TIMEOUT,
                        crate::relay_client::MAX_RESPONSE_LINE_BYTES,
                    )
                    .await
                };
                // `futures::select` rather than `tokio::select!` so this needs no new dependency
                // (tokio's `macros` feature); the two futures are pinned locally and neither is
                // resumed after the race, so dropping the loser is the cancellation.
                let exchange = std::pin::pin!(exchange);
                let closed = std::pin::pin!(transport_closed(&closing));
                match futures::future::select(exchange, closed).await {
                    futures::future::Either::Left((result, _)) => result,
                    futures::future::Either::Right(((), _)) => Err(anyhow::anyhow!(
                        "relay request abandoned: the transport is closing"
                    )),
                }
            })
        })
    }
}

/// Whether `e` is a circuit torn down underneath a stream that was still opening.
///
/// arti reports that as `Stream not connected` with kind `BadApiUsage` ("bad API usage (bug)"),
/// but it is the network: a guard dropping its connection, or a hop or the rendezvous point
/// tearing the circuit down, before CONNECTED arrived (`docs/arti-stream-not-connected.md`). It
/// is matched on both the kind and the message, so a genuine API misuse — the other things arti
/// files under `BadApiUsage` — still fails at once instead of being retried.
fn circuit_closed_under_stream(e: &arti_client::Error) -> bool {
    use arti_client::HasKind;
    let mut report = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(s) = source {
        report.push_str(": ");
        report.push_str(&s.to_string());
        source = s.source();
    }
    is_circuit_closed_under_stream(e.kind(), &report)
}

fn is_circuit_closed_under_stream(kind: arti_client::ErrorKind, report: &str) -> bool {
    kind == arti_client::ErrorKind::BadApiUsage && report.contains("Stream not connected")
}

/// Completes once the transport that owns `closing` has been dropped. Polled rather than awaited
/// on a channel so it can be raced against any request future without threading a cancellation
/// token through arti; it only runs while a request is outstanding.
async fn transport_closed(closing: &StopSignal) {
    while !closing.stopped() {
        tokio::time::sleep(CLOSE_CHECK_INTERVAL).await;
    }
}

/// Periodically close outbound streams that have been idle past [`IDLE_TIMEOUT`].
///
/// Sleeps on `closing` rather than the clock so that dropping the transport ends this thread at
/// once: it holds the tokio runtime the arti client runs on, and [`Drop for TorTransport`] waits
/// for it before returning.
///
/// [`Drop for TorTransport`]: TorTransport
fn spawn_idle_reaper(runtime: Arc<Runtime>, streams: OutStreams, closing: Arc<StopSignal>) {
    std::thread::spawn(move || {
        let _exit = ExitGuard::new(Arc::clone(&closing));
        while closing.sleep(IDLE_SWEEP) {
            let stale: Vec<DataStream> = {
                let mut map = streams.lock().unwrap();
                let now = Instant::now();
                let keys: Vec<Address> = map
                    .iter()
                    .filter(|(_, (_, last))| now.duration_since(*last) > IDLE_TIMEOUT)
                    .map(|(k, _)| k.clone())
                    .collect();
                keys.into_iter()
                    .filter_map(|k| map.remove(&k).map(|(s, _)| s))
                    .collect()
            };
            for mut s in stale {
                let _ = runtime.block_on(async { s.close().await });
            }
        }
        // Release the runtime — and with it arti's tasks and its state lock — *before* the exit
        // guard fires, since the guard's promise to `wait_for_exit` is "this thread holds nothing
        // any more". A closure's captures outlive its body, so this has to be explicit.
        drop(streams);
        drop(runtime);
    });
}

impl Transport for TorTransport {
    fn address(&self) -> Address {
        self.onion.clone()
    }

    fn onion_identity(&self) -> Option<[u8; 64]> {
        self.onion_key_material()
    }

    /// True once the onion descriptor is published and the service is reachable (arti reports
    /// `Running`/`DegradedReachable`). False during the ~1–3 min republish window after launch.
    ///
    /// **Monotonic within a run.** A published descriptor stays valid on the HSDirs for hours, so
    /// once we have seen the service reachable, a later dip in arti's aggregate state does not mean
    /// peers can no longer find us — it usually means an introduction point is being replaced.
    /// Un-publishing on every such dip would tell the user "others can't pair with you yet" about a
    /// service that serves fine.
    ///
    /// The state is logged on every **change** (a handful of lines per session), because this
    /// boolean has read wrong for minutes on a fully published service before.
    fn published(&self) -> bool {
        let state = self._service.status().state();
        let ready = state.is_fully_reachable()
            || self
                .ever_published
                .load(std::sync::atomic::Ordering::Relaxed);
        if state.is_fully_reachable() {
            self.ever_published
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if crate::diag::enabled() {
            let seen = format!("{state:?}");
            let mut last = self.last_state.lock().unwrap_or_else(|e| e.into_inner());
            if *last != seen {
                crate::diag!(
                    "tor: onion service state {} -> {seen} (ready={ready})",
                    *last
                );
                *last = seen;
            }
        }
        ready
    }

    /// Reach any relay `.onion` over this Tor client — lets the node fan out to a recipient's
    /// chosen relay set (#17).
    fn relay_dialer(&self, addr: &str) -> Option<crate::relay_client::RelayDialer> {
        Some(self.make_relay_dialer(addr.to_string()))
    }

    fn relay_dialer_isolated(
        &self,
        addr: &str,
        group: u64,
    ) -> Option<crate::relay_client::RelayDialer> {
        let token = {
            let mut map = self.isolation.lock().unwrap_or_else(|e| e.into_inner());
            if map.len() >= MAX_ISOLATION_GROUPS && !map.contains_key(&group) {
                map.clear();
            }
            *map.entry(group)
                .or_insert_with(arti_client::IsolationToken::new)
        };
        Some(self.relay_dialer_with(addr.to_string(), Some(token)))
    }

    /// Fetch a small static file from an onion over Tor (the update check, `crate::update`).
    ///
    /// Isolated from every other stream we open: this request is not associated with our identity,
    /// our peers, or our relay traffic, and arti must not reuse a circuit across that boundary.
    fn onion_get_capped(
        &self,
        onion: &str,
        port: u16,
        path: &str,
        max_bytes: usize,
    ) -> Option<Result<Vec<u8>>> {
        let client = Arc::clone(&self.client);
        let runtime = Arc::clone(&self.runtime);
        // A manifest is a few bytes and a build is tens of megabytes; one timeout cannot serve
        // both. Derived from the cap the caller asked for so the two cannot drift apart.
        let budget = if max_bytes <= crate::update::MAX_MANIFEST_BYTES {
            crate::update::FETCH_TIMEOUT
        } else {
            crate::update::DOWNLOAD_TIMEOUT
        };
        let request = crate::update::request_line(onion, path);
        let (onion, path) = (onion.to_string(), path.to_string());
        Some(runtime.block_on(async move {
            let fetch = async {
                let mut stream = tokio::time::timeout(
                    budget,
                    client.isolated_client().connect((onion.as_str(), port)),
                )
                .await
                .map_err(|_| anyhow::anyhow!("update fetch timed out dialing {onion}"))?
                .with_context(|| format!("update fetch connect {onion}"))?;
                stream.write_all(request.as_bytes()).await?;
                stream.flush().await?;
                // Bounded read: the server closes the stream after the body (HTTP/1.0 +
                // `Connection: close`), but a hostile or broken one could stream forever, so stop
                // at the cap rather than trusting the peer to end.
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                loop {
                    let n = futures::AsyncReadExt::read(&mut stream, &mut chunk).await?;
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.len() > max_bytes {
                        anyhow::bail!("update fetch of {path} exceeded the size cap");
                    }
                }
                Ok(crate::update::body_of(&buf)?.to_vec())
            };
            tokio::time::timeout(budget, fetch)
                .await
                .map_err(|_| anyhow::anyhow!("update fetch timed out"))?
        }))
    }

    /// Stream a build from an onion straight to `dest` (`crate::update::download`).
    ///
    /// Same isolated circuit as [`onion_get_capped`](Self::onion_get_capped), and the same bounded
    /// read. The difference is where the bytes go: a build is tens of megabytes, and holding that
    /// in a `Vec` for the minutes a Tor transfer takes makes the process a low-memory-killer target
    /// exactly while it is backgrounded.
    ///
    /// The response head is parsed incrementally, because it no longer fits the "read everything,
    /// then split" shape: bytes are accumulated only until the `\r\n\r\n` terminator, after which
    /// everything goes to the file. The cap counts **body** bytes, which is what the caller means
    /// by a size limit.
    fn onion_get_to_file(
        &self,
        req: crate::transport::FileFetch<'_>,
        progress: &dyn Fn(u64, Option<u64>),
    ) -> Option<Result<u64>> {
        let crate::transport::FileFetch {
            onion,
            port,
            path,
            dest,
            max_bytes,
            resume_from,
        } = req;
        use std::io::{Seek as _, Write as _};

        let client = Arc::clone(&self.client);
        let runtime = Arc::clone(&self.runtime);
        let budget = crate::update::DOWNLOAD_TIMEOUT;
        let request = if resume_from > 0 {
            crate::update::range_request_line(onion, path, resume_from)
        } else {
            crate::update::request_line(onion, path)
        };
        let (onion, path) = (onion.to_string(), path.to_string());
        let dest = dest.to_path_buf();
        Some(runtime.block_on(async move {
            let fetch = async {
                let mut stream = tokio::time::timeout(
                    budget,
                    client.isolated_client().connect((onion.as_str(), port)),
                )
                .await
                .map_err(|_| anyhow::anyhow!("update fetch timed out dialing {onion}"))?
                .with_context(|| format!("update fetch connect {onion}"))?;
                stream.write_all(request.as_bytes()).await?;
                stream.flush().await?;

                // Opened read/write rather than truncating: a resume has to keep what is already
                // there, and only a 200 (server ignored the range) may throw it away.
                let mut file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(resume_from == 0)
                    .open(&dest)
                    .with_context(|| format!("open {}", dest.display()))?;
                if resume_from > 0 {
                    file.seek(std::io::SeekFrom::Start(resume_from))?;
                }
                let mut head = crate::update::ResponseHead::default();
                let mut resumed = resume_from;
                let mut written: u64 = 0;
                let mut checked_status = false;
                let mut chunk = [0u8; 16 * 1024];
                loop {
                    let n = futures::AsyncReadExt::read(&mut stream, &mut chunk).await?;
                    if n == 0 {
                        break;
                    }
                    let body = head.push(&chunk[..n])?;
                    if head.complete() && !checked_status {
                        checked_status = true;
                        // 200 to a Range request means the server sent the whole body regardless.
                        // Appending it to the partial would splice two copies together, so the
                        // partial goes.
                        if resumed > 0 && head.status() == 200 {
                            file.set_len(0)?;
                            file.seek(std::io::SeekFrom::Start(0))?;
                            resumed = 0;
                        }
                    }
                    written += body.len() as u64;
                    if resumed + written > max_bytes {
                        anyhow::bail!("update fetch of {path} exceeded the size cap");
                    }
                    file.write_all(body)?;
                    // Reported after the write, so a number that appears in the log is a number of
                    // bytes actually on disk. Resumed bytes count too — a bar that restarted at 0%
                    // on a resume would say the opposite of what happened.
                    progress(
                        resumed + written,
                        head.content_length().map(|len| resumed + len),
                    );
                }
                if !head.complete() {
                    anyhow::bail!("update fetch of {path} ended before its headers did");
                }
                // Durability is not the point — the caller re-hashes what it reads back — but an
                // unflushed tail would make the hash fail for a download that actually succeeded.
                file.flush()?;
                Ok(resumed + written)
            };
            let result = tokio::time::timeout(budget, fetch)
                .await
                .map_err(|_| anyhow::anyhow!("update fetch timed out"))?;
            // The partial is deliberately LEFT on a failure now: it is what the next attempt
            // resumes from. Discarding it is the caller's decision (crate::update::download drops
            // it when the completed file fails its hash), because only the caller knows whether the
            // bytes are still worth anything.
            result
        }))
    }

    /// Mint our client descriptor-encryption key for `peer_onion` (onion client auth, #22).
    fn make_client_key(&self, peer_onion: &str) -> Option<Result<(String, [u8; 32])>> {
        Some(self.make_service_discovery_key(peer_onion))
    }

    fn mint_pass(&self) -> Option<Result<(String, [u8; 32])>> {
        let mut bytes = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut bytes);
        let secret = tor_hscrypto::pk::HsClientDescEncSecretKey::from(
            tor_llcrypto::pk::curve25519::StaticSecret::from(bytes),
        );
        // arti's own formatting (`descriptor:x25519:<BASE32>`), the form its key directory parses.
        let public = tor_hscrypto::pk::HsClientDescEncKey::from(&secret);
        Some(Ok((public.to_string(), bytes)))
    }

    fn insert_client_key(&self, peer_onion: &str, secret: &[u8; 32]) -> Result<()> {
        let hsid = HsId::from_str(peer_onion).context("parse peer onion address")?;
        replace_client_key(&self.client, hsid, secret)
    }

    /// Write a paired contact's client key into our watched authorized-keys directory, so arti
    /// encrypts our onion descriptor to them (#22). No-op when no auth dir was configured.
    fn authorize_client(&self, contact_id: &str, key: &str) -> Result<()> {
        match self.auth_dir.as_deref() {
            Some(dir) => client_auth::authorize(std::path::Path::new(dir), contact_id, key),
            None => Ok(()),
        }
    }

    /// Remove a contact's authorized-key file, revoking their reachability to our onion (#22).
    fn revoke_client(&self, contact_id: &str) -> Result<()> {
        match self.auth_dir.as_deref() {
            Some(dir) => client_auth::revoke(std::path::Path::new(dir), contact_id),
            None => Ok(()),
        }
    }

    fn forget_peer_key(&self, peer_onion: &str) -> Result<()> {
        // Best-effort: an unparseable address or a key that was never generated is not an error
        // worth failing a chat deletion over. What must not happen is the key silently staying.
        let Ok(hsid) = HsId::from_str(peer_onion) else {
            return Ok(());
        };
        let _ = self
            .client
            .remove_service_discovery_key(KeystoreSelector::Primary, hsid);
        Ok(())
    }

    fn abort_handle(&self) -> Option<crate::transport::AbortHandle> {
        let closing = Arc::clone(&self.closing);
        Some(Arc::new(move || closing.stop()))
    }

    fn send(&self, peer: &str, frame: &[u8]) -> Result<()> {
        self.send_on(peer, frame, true)
    }

    /// Dial a new stream even when a warm one is open, so the write rides a stream the peer's
    /// onion service just accepted. The warm stream is dropped: it may be the dead one, and the
    /// fresh stream replaces it for whatever follows.
    fn send_fresh(&self, peer: &str, frame: &[u8]) -> Result<()> {
        self.send_on(peer, frame, false)
    }

    fn try_recv(&self) -> Option<(Address, Vec<u8>)> {
        let (from, frame) = self.inbound.lock().unwrap().try_recv().ok()?;
        self.inbound_budget.release(frame.len());
        Some((from, frame))
    }
}

impl TorTransport {
    /// [`Transport::send`] (`reuse`: write into a warm stream to `peer` if one is open) and
    /// [`Transport::send_fresh`] (always dial).
    fn send_on(&self, peer: &str, frame: &[u8], reuse: bool) -> Result<()> {
        require_onion(peer)?;
        if self.closing.stopped() {
            anyhow::bail!("peer send abandoned: the transport is closing");
        }
        let client = Arc::clone(&self.client);
        let closing = Arc::clone(&self.closing);
        let peer = peer.to_string();
        let frame = frame.to_vec();
        // Reuse a warm stream to this peer if we have one; otherwise dial. On any write
        // error the stream is stale — reconnect once. Keeping a per-peer stream (rather than
        // dial-per-frame) avoids repeated rendezvous setup; arti still isolates different
        // peers on different circuits by `.onion`.
        let mut existing = self
            .out_streams
            .lock()
            .unwrap()
            .remove(&peer)
            .map(|(s, _)| s)
            .filter(|_| reuse);
        let peer2 = peer.clone();
        let stream = self.runtime.block_on(async move {
            let exchange = async {
                if let Some(mut s) = existing.take() {
                    if write_frame(&mut s, &frame).await.is_ok() {
                        return Ok::<DataStream, anyhow::Error>(s);
                    }
                    // stale (peer closed it / circuit gone): drop and reconnect.
                }
                // One retry for a circuit that died under the stream being opened, as for relay
                // requests (`relay_dialer_with`): nothing was sent, and arti builds or picks
                // another circuit. Both attempts share PEER_DIAL_TIMEOUT.
                let connect = async {
                    let target = (peer2.as_str(), NIGHTDROP_PORT);
                    match client.connect(target).await {
                        Err(e) if circuit_closed_under_stream(&e) => {
                            crate::diag!(
                                "peer: circuit closed while opening a stream — retrying once"
                            );
                            client.connect(target).await
                        }
                        other => other,
                    }
                };
                let mut s = tokio::time::timeout(PEER_DIAL_TIMEOUT, connect)
                    .await
                    .map_err(|_| anyhow::anyhow!("peer dial timed out"))?
                    .context("dial peer onion")?;
                write_frame(&mut s, &frame).await?;
                Ok(s)
            };
            // Raced against `closing`, as relay requests are (see `make_relay_dialer`). A send runs
            // under the core lock when the poller retries a control frame, so an unraced dial to an
            // unreachable peer held that lock — and arti's state lock behind it — for the whole
            // PEER_DIAL_TIMEOUT, past any bounded shutdown.
            let exchange = std::pin::pin!(exchange);
            let closed = std::pin::pin!(transport_closed(&closing));
            match futures::future::select(exchange, closed).await {
                futures::future::Either::Left((result, _)) => result,
                futures::future::Either::Right(((), _)) => Err(anyhow::anyhow!(
                    "peer send abandoned: the transport is closing"
                )),
            }
        })?;
        self.out_streams
            .lock()
            .unwrap()
            .insert(peer, (stream, Instant::now()));
        Ok(())
    }
}

/// How many times the client will try to fetch an onion descriptor / build an intro+rendezvous
/// circuit before giving up (arti defaults both to 6). On a slow or lossy path 6 is too few — the
/// relay itself may take dozens of circuit tries just to *publish* — so a client that quits after
/// 6 reports "could not reach any relay" against a perfectly healthy service. Raised well above the
/// default; each attempt is still individually bounded, so the cost of the extra tries is only paid
/// on a path that actually needs them.
const HS_CONNECT_ATTEMPTS: u32 = 32;

/// Apply settings shared by every Tor config we build (see [`HS_CONNECT_ATTEMPTS`]).
fn apply_common_tuning(builder: &mut TorClientConfigBuilder) {
    builder
        .circuit_timing()
        .hs_desc_fetch_attempts(HS_CONNECT_ATTEMPTS)
        .hs_intro_rend_attempts(HS_CONNECT_ATTEMPTS);
    apply_circuit_timeout_floor(builder);
}

/// Apply [`CIRCUIT_TIMEOUT_FLOOR_MS`](super::CIRCUIT_TIMEOUT_FLOOR_MS) to a client config.
fn apply_circuit_timeout_floor(builder: &mut TorClientConfigBuilder) {
    builder
        .override_net_params()
        .insert("cbtmintimeout".to_string(), super::CIRCUIT_TIMEOUT_FLOOR_MS);
}

/// Whether arti's keystore should live **in memory** (the default now) or on disk for one
/// migration run.
///
/// On disk is used exactly once: an install that predates this change has its onion identity in
/// arti's own keystore and nothing else can read it — `get_service_discovery_key` returns only
/// public halves, and the identity file is arti's format. So that run reads it through arti, the
/// caller seals it, and every run afterwards is in-memory.
#[cfg(feature = "tor")]
fn keystore_is_on_disk(state_dir: Option<&str>, nickname: &str, have_saved_key: bool) -> bool {
    if have_saved_key {
        return false; // we hold the identity ourselves — never touch the disk keystore again
    }
    let Some(base) = state_dir else {
        return false;
    };
    std::path::Path::new(base)
        .join("arti-state/keystore/hss")
        .join(nickname)
        .join("ks_hs_id.ed25519_expanded_private")
        .exists()
}

/// Drop arti's record of our previous introduction points when their keys no longer exist.
///
/// `hss/<nickname>/ipts.json` persists on disk, but with the ephemeral keystore the IPT keys it
/// names (`k_hss_ntor`, `k_sid`) live only in memory and are gone by the next launch. arti then
/// hits its own bug assertion on every start —
///
/// ```text
/// ERROR tor_hsservice::ipt_mgr: bug: HS service nightdrop missing previous key
///       ArtiPath("hss/nightdrop/ipts/k_hss_ntor+…"). Regenerating.
/// ```
///
/// — and rebuilds the set from nothing, so every launch spends time at "no good IPTs". Removing the
/// stale record makes the fresh start honest. The address is unaffected — that is the identity key,
/// which we hold sealed; these are per-introduction-point keys, regenerated by design.
fn forget_stale_ipts(state_dir: Option<&str>, nickname: &str) {
    let Some(base) = state_dir else {
        return;
    };
    let dir = std::path::Path::new(base)
        .join("arti-state/hss")
        .join(nickname);
    for name in ["ipts.json", "iptpub.json"] {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// Build the arti client config. With `state_dir` we point arti's state + cache at an
/// explicit writable base (required on Android) and relax fs-mistrust's permission checks,
/// since app-sandbox directories don't match arti's default ownership expectations.
fn tor_config(
    state_dir: Option<&str>,
    on_disk_keystore: bool,
    webtunnel: Option<WtProxy>,
) -> Result<TorClientConfig> {
    match state_dir {
        None => {
            let mut builder = TorClientConfigBuilder::default();
            apply_common_tuning(&mut builder);
            apply_keystore_kind(&mut builder, on_disk_keystore);
            builder.build().context("build Tor config")
        }
        Some(base) => {
            let state = format!("{base}/arti-state");
            let cache = format!("{base}/arti-cache");
            std::fs::create_dir_all(&state).ok();
            std::fs::create_dir_all(&cache).ok();
            let mut builder = TorClientConfigBuilder::from_directories(&state, &cache);
            builder.storage().permissions().dangerously_trust_everyone();
            apply_common_tuning(&mut builder);
            apply_bridges(
                &mut builder,
                base,
                webtunnel.as_ref().map(|p| p.secret.as_str()),
            );
            // Register any pluggable transports (obfs4/snowflake) the user configured, so a bridge
            // line that names such a transport has a binary to run it. Must come with the bridges:
            // arti's config validation rejects a PT bridge that has no matching transport entry.
            apply_transports(&mut builder, base);
            // The in-process WebTunnel transport, pointing at our SOCKS listener (unmanaged, no
            // external binary). Same rule: a `webtunnel` bridge line needs this transport present.
            if let Some(proxy) = &webtunnel {
                register_webtunnel_transport(&mut builder, proxy.addr);
            }
            apply_keystore_kind(&mut builder, on_disk_keystore);
            builder.build().context("build Tor config")
        }
    }
}

/// Validate one bridge line with **the same parse the bootstrap uses**, so the settings editor can
/// never accept a line that would later be dropped on startup. Returns the parse error verbatim:
/// a bridge line is operator-supplied config carrying no secret, and someone copying bridges over a
/// censored link needs to know which line is wrong and why.
pub fn check_bridge_line(line: &str) -> std::result::Result<(), String> {
    let spec = line
        .trim()
        .strip_prefix("Bridge ")
        .unwrap_or(line.trim())
        .trim();
    // A build without the WebTunnel transport must not let the editor save a WebTunnel line: it
    // parses, but would then be skipped at startup, so accepting it would mislead the user.
    #[cfg(not(feature = "webtunnel"))]
    if spec.split_whitespace().next() == Some("webtunnel") {
        return Err("WebTunnel bridges are not supported in this build".into());
    }
    spec.parse::<BridgeConfigBuilder>()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Our client key for `hsid`, replacing any held. arti inserts with overwrite=false and refuses a
/// second key for an onion ("Key already exists"), while every caller means *replace*: the joiner's
/// own key taking over from the invite's pass on acceptance was silently refused, leaving a revoked
/// pass in use until a restart reinstalled the saved key (device logs, 2026-12-06).
fn replace_client_key<R: tor_rtcompat::Runtime>(
    client: &TorClient<R>,
    hsid: HsId,
    secret: &[u8; 32],
) -> Result<()> {
    let secret = tor_hscrypto::pk::HsClientDescEncSecretKey::from(
        tor_llcrypto::pk::curve25519::StaticSecret::from(*secret),
    );
    let _ = client.remove_service_discovery_key(KeystoreSelector::Primary, hsid);
    client
        .insert_service_discovery_key(KeystoreSelector::Primary, hsid, secret)
        .context("restore client key for a peer")?;
    Ok(())
}

/// Keystore in memory unless this is the one-time migration read. In memory, neither our onion
/// identity nor the per-contact client keys ever reach disk — they live in our sealed store and are
/// re-inserted at startup (`docs/design/onion-key-at-rest.md`).
fn apply_keystore_kind(builder: &mut TorClientConfigBuilder, on_disk: bool) {
    use tor_config::ExplicitOrAuto;
    use tor_keymgr::config::ArtiKeystoreKind;
    builder
        .storage()
        .keystore()
        .primary()
        .kind(ExplicitOrAuto::Explicit(if on_disk {
            ArtiKeystoreKind::Native
        } else {
            ArtiKeystoreKind::Ephemeral
        }));
}

/// Load optional Tor **bridges** from `<base>/bridges.txt` and add them to the config. Bridges are
/// unlisted entry relays, so a client can still reach the Tor network where the public relays are
/// IP-blocked — the censorship-resistance path (ARCHITECTURE.md §6). One bridge line per line;
/// blank lines and `#` comments are ignored, and an optional leading `Bridge ` keyword (torrc
/// style) is tolerated. Absent file → no bridges (today's behavior). A malformed line is skipped
/// (logged to stderr, never fatal). Returns how many bridges were added.
///
/// Vanilla (direct) bridge lines — `ADDR:PORT FINGERPRINT [ED25519-ID]` — work as-is. A bridge line
/// that names a pluggable transport — `obfs4 ADDR FINGERPRINT cert=… iat-mode=…`, `snowflake …` —
/// also parses here; it additionally needs a matching entry in `transports.txt` (see
/// [`apply_transports`]) pointing arti at the PT client binary.
fn apply_bridges(
    builder: &mut TorClientConfigBuilder,
    base: &str,
    webtunnel_secret: Option<&str>,
) -> usize {
    let path = format!("{base}/bridges.txt");
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return 0;
    };
    let mut added = 0usize;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let spec = line.strip_prefix("Bridge ").unwrap_or(line).trim();
        let is_webtunnel = spec.split_whitespace().next() == Some("webtunnel");
        // A build without the `webtunnel` feature has no transport for such a line; pushing it
        // would fail the whole config build (arti requires a matching transport), taking Tor down
        // with it. Skip it like any unusable line instead — non-fatal.
        #[cfg(not(feature = "webtunnel"))]
        if is_webtunnel {
            eprintln!(
                "nightdrop: skipping WebTunnel bridge line — this build has no WebTunnel transport"
            );
            continue;
        }
        // A WebTunnel bridge reaches our in-process SOCKS listener, which requires a per-run
        // secret (its loopback port is reachable by any app on Android). Pass it as one more
        // transport arg on the bridge line, so arti forwards it and the listener authorises.
        let spec = match webtunnel_secret {
            Some(secret) if is_webtunnel => {
                std::borrow::Cow::Owned(format!("{spec} listener-secret={secret}"))
            }
            _ => std::borrow::Cow::Borrowed(spec),
        };
        match spec.parse::<BridgeConfigBuilder>() {
            Ok(bridge) => {
                builder.bridges().bridges().push(bridge);
                added += 1;
            }
            // A bridge line is operator-supplied config, not message data, and carries no secret;
            // surface the parse error so a typo is diagnosable instead of silently ignored.
            Err(e) => eprintln!("nightdrop: skipping invalid bridge line: {e}"),
        }
    }
    added
}

/// A running in-process WebTunnel SOCKS proxy: the loopback address arti's unmanaged `webtunnel`
/// transport connects to, and the per-run secret that authorises it (also appended to WebTunnel
/// bridge lines by [`apply_bridges`]).
struct WtProxy {
    addr: std::net::SocketAddr,
    secret: String,
}

/// Register an *unmanaged* `webtunnel` transport that arti reaches at `addr` (our SOCKS listener),
/// so a WebTunnel bridge needs no external PT binary. Uses the standard `webtunnel` transport
/// name; needs no `webtunnel-client` symbols, so it compiles without the `webtunnel` feature.
fn register_webtunnel_transport(builder: &mut TorClientConfigBuilder, addr: std::net::SocketAddr) {
    let mut transport = TransportConfigBuilder::default();
    transport
        .protocols(vec!["webtunnel"
            .parse()
            .expect("webtunnel is a valid PT name")])
        .proxy_addr(addr);
    builder.bridges().transports().push(transport);
}

/// Bind the WebTunnel SOCKS listener on loopback, spawn it on `runtime` for the client's
/// lifetime, and return its address plus the listener secret. `None` without the `webtunnel`
/// feature.
#[cfg(feature = "webtunnel")]
fn spawn_webtunnel_proxy(runtime: &Runtime, state_dir: Option<&str>) -> Result<Option<WtProxy>> {
    use webtunnel_client::socks::{Access, SocksServer};

    let secret = listener_secret(state_dir);
    let access_secret = secret.clone();

    let addr = runtime.block_on(async move {
        let server = SocksServer::bind(
            "127.0.0.1:0".parse().unwrap(),
            Access::Secret(access_secret),
        )
        .await
        .context("bind WebTunnel SOCKS listener")?;
        let addr = server.local_addr().context("WebTunnel SOCKS address")?;
        tokio::spawn(server.serve());
        Ok::<_, anyhow::Error>(addr)
    })?;
    crate::diag!("tor: WebTunnel transport proxy listening on {addr}");
    Ok(Some(WtProxy { addr, secret }))
}

/// The secret our WebTunnel SOCKS listener demands, kept **stable across runs** under `state_dir`.
///
/// It cannot be per-run. `apply_bridges` appends it to the bridge line as `listener-secret=`, and
/// arti persists a bridge's pluggable-transport settings — that secret included — into its own
/// `state/guards.json`, then reuses the stored copy on the next start. A fresh secret would stop
/// matching the moment the core restarts: arti dials our listener with the stale one,
/// `Access::Secret` refuses it, and the bridge is marked down for good (`No usable guards. Rejected
/// 1/1 as down`). A desktop harness that starts the core once never sees this.
///
/// The secret only gates *local* access to the loopback proxy, so persisting it costs nothing: it
/// never leaves the device and lives in app-private storage, mode 0600.
#[cfg(feature = "webtunnel")]
fn listener_secret(state_dir: Option<&str>) -> String {
    use rand::RngCore;

    let fresh = || {
        let mut bytes = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    };

    // No writable state (in-memory core): arti has nowhere to persist a guard entry either, so
    // nothing can go stale and a per-run secret is right.
    let Some(base) = state_dir else {
        return fresh();
    };

    let dir = std::path::Path::new(base).join("arti-state");
    std::fs::create_dir_all(&dir).ok();
    let path = dir.join("webtunnel-listener-secret");

    if let Ok(saved) = std::fs::read_to_string(&path) {
        let saved = saved.trim();
        if !saved.is_empty() {
            return saved.to_string();
        }
    }

    let secret = fresh();
    // Best-effort: if we cannot persist it, a working (if per-run) proxy still beats no proxy —
    // the bridge then survives exactly one core lifetime, which is the old behaviour.
    if std::fs::write(&path, &secret).is_ok() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
    }
    secret
}

#[cfg(not(feature = "webtunnel"))]
fn spawn_webtunnel_proxy(_runtime: &Runtime, _state_dir: Option<&str>) -> Result<Option<WtProxy>> {
    Ok(None)
}

/// Register **pluggable transports** (obfs4/snowflake, ARCHITECTURE.md §6) from
/// `<base>/transports.txt`, so a bridge whose line names such a transport has a client binary that
/// can run it. This is the layer above plain bridges: where an ISP/firewall blocks even bridge IPs
/// by deep-packet-inspecting for the Tor protocol, a PT disguises the traffic. arti manages the
/// binary itself, launching it on demand (never at startup) when a channel actually needs it — so a
/// stale/missing entry can't stall bootstrap unless a bridge truly depends on it.
///
/// Format — one transport per line; blank lines and `#` comments are ignored; an optional leading
/// `Transport ` keyword is tolerated:
///
/// ```text
/// # <protocols>            <path-to-client-binary>
/// obfs4                    /usr/bin/lyrebird
/// snowflake                /usr/bin/snowflake-client
/// obfs4,meek_lite          /usr/bin/lyrebird          # one binary, several protocols
/// ```
///
/// `<protocols>` is one transport name, or several comma-separated (a single binary can provide
/// more than one). The rest of the line is the binary path (may contain spaces). Absent file → no
/// transports (today's behavior). A malformed line is skipped (logged to stderr, never fatal).
/// Returns how many transports were registered.
fn apply_transports(builder: &mut TorClientConfigBuilder, base: &str) -> usize {
    let path = format!("{base}/transports.txt");
    let Ok(contents) = std::fs::read_to_string(&path) else {
        return 0;
    };
    let mut added = 0usize;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("Transport ").unwrap_or(line).trim();
        // Split into "<protocols> <path>" at the first run of whitespace; the path keeps any
        // internal spaces. A line with no path (just a name) is malformed.
        let Some((protos_field, bin)) = line.split_once(char::is_whitespace) else {
            eprintln!("nightdrop: skipping transport line with no binary path: {line}");
            continue;
        };
        let bin = bin.trim();
        // Crate's `Result` alias is single-arg (anyhow); name the std one for the two-arg form.
        let protocols: std::result::Result<Vec<PtTransportName>, _> = protos_field
            .split(',')
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .map(|p| p.parse::<PtTransportName>())
            .collect();
        let protocols = match protocols {
            Ok(ps) if !ps.is_empty() => ps,
            Ok(_) => {
                eprintln!("nightdrop: skipping transport line with no protocol: {line}");
                continue;
            }
            Err(e) => {
                eprintln!("nightdrop: skipping transport line with bad protocol name: {e}");
                continue;
            }
        };
        let mut transport = TransportConfigBuilder::default();
        transport
            .protocols(protocols)
            .path(CfgPath::new_literal(std::path::Path::new(bin)))
            // On demand, not at startup: only spawn the PT binary if a bridge actually needs it,
            // so a missing/renamed binary can't fail Tor bootstrap for users who aren't using it.
            .run_on_startup(false);
        builder.bridges().transports().push(transport);
        added += 1;
    }
    added
}

/// Build the onion-service config, enabling **restricted discovery** (onion client authorization,
/// #22) when `client_auth_dir` is set and already holds ≥1 authorized-client key. An empty/absent
/// dir yields a normal **public** onion (today's behavior); we never enable restriction with an
/// empty authorized set, which would make the service unreachable by everyone. The directory is
/// watched (`watch_configuration`), so keys added/removed after launch take effect without a relaunch.
fn onion_service_config(
    nickname: HsNickname,
    client_auth_dir: Option<&str>,
) -> Result<OnionServiceConfig> {
    let mut builder = OnionServiceConfigBuilder::default();
    builder.nickname(nickname);
    // One more introduction point than arti's default of 3: a device onion that loses an intro
    // point (relay churn while the phone is backgrounded/roaming) stays reachable for pairing and
    // first-contact Hellos instead of going briefly dark. Kept small — each IPT is a maintained
    // circuit, and battery matters on mobile — so this trades a little upkeep for reachability.
    builder.num_intro_points(4);
    builder.max_concurrent_streams_per_circuit(INBOUND_STREAMS_PER_CIRCUIT);
    builder.rate_limit_at_intro(Some(TokenBucketConfig::new(
        INBOUND_INTRO_RATE,
        INBOUND_INTRO_BURST,
    )));
    if let Some(dir) = client_auth_dir {
        if client_auth::authorized_count(std::path::Path::new(dir)) > 0 {
            let mut provider = DirectoryKeyProviderBuilder::default();
            provider
                .path(CfgPath::new_literal(std::path::Path::new(dir)))
                .permissions()
                .dangerously_trust_everyone();
            builder
                .restricted_discovery()
                .enabled(true)
                .watch_configuration(true)
                .key_dirs()
                .access()
                .push(provider);
        }
    }
    builder.build().context("onion service config")
}

/// Write a `u32` big-endian length prefix followed by the frame bytes, then flush — failing if
/// the stream stops accepting bytes for [`RELAY_STALL_TIMEOUT`]. A warm stream whose circuit has
/// died otherwise blocks the write forever, and the poller that called it with it.
async fn write_frame<W: futures::AsyncWrite + Unpin>(w: &mut W, frame: &[u8]) -> Result<()> {
    tokio::time::timeout(
        RELAY_STALL_TIMEOUT,
        w.write_all(&(frame.len() as u32).to_be_bytes()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("peer send stalled"))??;
    write_all_stalling(w, frame, RELAY_STALL_TIMEOUT).await
}

/// Read one length-prefixed frame, reserving its length in `budget` before the body (see
/// [`InboundBudget`]); `try_recv` releases it when the core takes the frame.
///
/// `idle` bounds the wait for the next frame to start ([`INBOUND_IDLE_TIMEOUT`]); `stall` bounds
/// each wait for more of a frame already announced ([`RELAY_STALL_TIMEOUT`], the sender's own write
/// stall). Without them, anyone who can reach our onion could open streams and leave them silent
/// for good.
async fn read_frame<R: AsyncReadExt + Unpin>(
    r: &mut R,
    budget: &InboundBudget,
    idle: Duration,
    stall: Duration,
) -> Result<Vec<u8>> {
    let mut prefix = [0u8; 4];
    tokio::time::timeout(idle, r.read_exact(&mut prefix))
        .await
        .map_err(|_| anyhow::anyhow!("inbound stream idle; closed"))??;
    let len = crate::wire::frame_len(prefix)?;
    budget.reserve(len).await?;
    // Grow as bytes arrive rather than allocating the announced length up front.
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    while buf.len() < len {
        let want = (len - buf.len()).min(chunk.len());
        let read = match tokio::time::timeout(stall, r.read(&mut chunk[..want])).await {
            Ok(Ok(n)) if n > 0 => n,
            Ok(Ok(_)) => {
                budget.release(len);
                anyhow::bail!("connection closed mid-frame");
            }
            Ok(Err(e)) => {
                budget.release(len);
                return Err(e.into());
            }
            Err(_) => {
                budget.release(len);
                anyhow::bail!("inbound frame stalled; closed");
            }
        };
        buf.extend_from_slice(&chunk[..read]);
    }
    Ok(buf)
}

#[cfg(test)]
mod client_key_tests {
    use super::*;

    /// A second key for the same onion replaces the first, on arti's real in-memory keystore.
    #[test]
    fn a_client_key_for_an_onion_replaces_the_one_held() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _guard = rt.enter();
        let dir = std::env::temp_dir().join(format!("nd-client-key-{}", std::process::id()));
        let config = tor_config(Some(dir.to_str().unwrap()), false, None).unwrap();
        let client = TorClient::with_runtime(PreferredRuntime::current().unwrap())
            .config(config)
            .create_unbootstrapped()
            .unwrap();
        let hsid = HsId::from([7u8; 32]);
        let public = |s: [u8; 32]| {
            tor_llcrypto::pk::curve25519::PublicKey::from(
                &tor_llcrypto::pk::curve25519::StaticSecret::from(s),
            )
        };
        for secret in [[1u8; 32], [2u8; 32]] {
            replace_client_key(&client, hsid, &secret).unwrap();
            let held = client
                .get_service_discovery_key(hsid)
                .unwrap()
                .expect("a key is held");
            assert_eq!(held.as_bytes(), public(secret).as_bytes());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod bridge_tests {
    use super::*;

    /// The listener secret must survive a core restart. arti persists it into `guards.json` as part
    /// of the bridge's PT settings and dials us with that stored copy, so a per-run secret is
    /// refused on the second start and the bridge is marked down for good.
    #[cfg(feature = "webtunnel")]
    #[test]
    fn listener_secret_is_stable_across_restarts() {
        let dir = std::env::temp_dir().join(format!(
            "nd-wt-secret-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.to_str().unwrap();

        let first = listener_secret(Some(base));
        let second = listener_secret(Some(base));
        assert_eq!(first, second, "a restart must reuse the persisted secret");
        assert_eq!(first.len(), 32, "128-bit secret, hex encoded");

        // Stored app-private: it gates local access to the loopback proxy.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.join("arti-state/webtunnel-listener-secret"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // A separate state directory is a separate listener, and gets its own secret.
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        assert_ne!(first, listener_secret(Some(other.to_str().unwrap())));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn apply_bridges_reads_valid_lines_and_skips_the_rest() {
        let dir = std::env::temp_dir().join(format!(
            "nd-bridges-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state = dir.join("arti-state");
        let cache = dir.join("arti-cache");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(
            dir.join("bridges.txt"),
            concat!(
                "# my bridges\n",
                "\n",
                "38.229.33.83:80 0BAC39417268B96B9F514E7F63FA6FBA1A788955\n",
                "Bridge 38.229.33.84:443 0BAC39417268B96B9F514E7F63FA6FBA1A788955\n",
                "this is not a bridge line\n",
            ),
        )
        .unwrap();

        let mut builder = TorClientConfigBuilder::from_directories(&state, &cache);
        let added = apply_bridges(&mut builder, dir.to_str().unwrap(), None);
        assert_eq!(
            added, 2,
            "two valid lines added; comment/blank/junk skipped"
        );

        // Absent file → no bridges, no error.
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let mut b2 = TorClientConfigBuilder::from_directories(&state, &cache);
        assert_eq!(apply_bridges(&mut b2, empty.to_str().unwrap(), None), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A real-shaped WebTunnel line: the addr is the distributor's 2001:db8 placeholder, the
    /// url= host is what the client actually resolves.
    const WT_LINE: &str = "webtunnel [2001:db8::1]:443 CD0DFB72DE3124704AEA1BEF3A2CCD62347F6376 \
                           url=https://cover.example/abc ver=0.0.5";

    fn wt_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "nd-wt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[cfg(feature = "webtunnel")]
    #[test]
    fn webtunnel_bridge_is_accepted_and_needs_its_transport() {
        // The settings editor's validator accepts it (no transport needed to parse).
        assert!(
            check_bridge_line(WT_LINE).is_ok(),
            "editor must accept a webtunnel line"
        );

        let dir = wt_dir();
        let state = format!("{}/arti-state", dir.display());
        let cache = format!("{}/arti-cache", dir.display());
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(dir.join("bridges.txt"), format!("{WT_LINE}\n")).unwrap();

        // With the secret and the transport registered, the config builds: our
        // register_webtunnel_transport supplies the transport arti's validation demands.
        let mut ok = TorClientConfigBuilder::from_directories(&state, &cache);
        assert_eq!(
            apply_bridges(&mut ok, dir.to_str().unwrap(), Some("s3cr3t")),
            1
        );
        register_webtunnel_transport(&mut ok, "127.0.0.1:9".parse().unwrap());
        assert!(
            ok.build().is_ok(),
            "webtunnel bridge + its transport must build"
        );

        // Without the transport, the same bridge is rejected at build time — proving the transport
        // is load-bearing, so the wiring genuinely does something.
        let mut missing = TorClientConfigBuilder::from_directories(&state, &cache);
        apply_bridges(&mut missing, dir.to_str().unwrap(), Some("s3cr3t"));
        assert!(
            missing.build().is_err(),
            "webtunnel bridge with no transport must not build"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(not(feature = "webtunnel"))]
    #[test]
    fn webtunnel_bridge_refused_when_unsupported() {
        // A build with no WebTunnel transport must reject the line in the editor and skip it at
        // load, so it can never take Tor bootstrap down.
        assert!(
            check_bridge_line(WT_LINE).is_err(),
            "a build without the webtunnel feature must reject webtunnel lines"
        );
        let dir = wt_dir();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("bridges.txt"), format!("{WT_LINE}\n")).unwrap();
        let mut builder = TorClientConfigBuilder::from_directories(dir.join("s"), dir.join("c"));
        assert_eq!(
            apply_bridges(&mut builder, dir.to_str().unwrap(), None),
            0,
            "webtunnel line must be skipped, not pushed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_transports_reads_valid_lines_and_skips_the_rest() {
        let dir = std::env::temp_dir().join(format!(
            "nd-transports-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let state = dir.join("arti-state");
        let cache = dir.join("arti-cache");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(
            dir.join("transports.txt"),
            concat!(
                "# my pluggable transports\n",
                "\n",
                "obfs4 /usr/bin/lyrebird\n",
                "Transport snowflake /usr/bin/snowflake-client\n",
                "obfs4,meek_lite /usr/bin/lyrebird\n",
                "obfs4-no-path-here\n",  // no binary path → skipped
                ", /usr/bin/whatever\n", // empty protocol list → skipped
            ),
        )
        .unwrap();

        let mut builder = TorClientConfigBuilder::from_directories(&state, &cache);
        let added = apply_transports(&mut builder, dir.to_str().unwrap());
        assert_eq!(
            added, 3,
            "three valid transport lines; comment/blank/no-path/no-protocol skipped"
        );

        // Absent file → no transports, no error.
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let mut b2 = TorClientConfigBuilder::from_directories(&state, &cache);
        assert_eq!(apply_transports(&mut b2, empty.to_str().unwrap()), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod circuit_closed_tests {
    use super::*;
    use arti_client::ErrorKind;

    /// The error chain clients log for this case, minus our own context.
    const SEEN: &str = "Protocol error while launching a data stream: Protocol error while \
                        launching a data stream: Problem building circuit 4.172, while begin \
                        stream: Stream not connected";

    #[test]
    fn a_circuit_closed_under_a_new_stream_is_retried() {
        assert!(is_circuit_closed_under_stream(ErrorKind::BadApiUsage, SEEN));
    }

    #[test]
    fn other_api_misuse_and_other_failures_are_not() {
        // A genuine misuse arti files under the same kind fails at once.
        assert!(!is_circuit_closed_under_stream(
            ErrorKind::BadApiUsage,
            "Invalid stream target address"
        ));
        // The same words under any other kind are not this case.
        assert!(!is_circuit_closed_under_stream(
            ErrorKind::TorNetworkTimeout,
            SEEN
        ));
    }
}

#[cfg(test)]
mod stall_tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    /// A connected stream whose far end has gone quiet: never a byte, never EOF, never an error.
    struct Stalled;

    impl futures::AsyncRead for Stalled {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut [u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Pending
        }
    }

    impl futures::AsyncWrite for Stalled {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Pending
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Pending
        }
        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Pending
        }
    }

    fn rt() -> Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
    }

    // Without this bound the poller hung for good on exactly this.
    #[test]
    fn a_stalled_relay_exchange_fails_instead_of_hanging() {
        let stall = Duration::from_millis(100);
        let read = rt().block_on(read_line_stalling(&mut Stalled, stall, 1024));
        assert!(read.unwrap_err().to_string().contains("stalled"));
        let write = rt().block_on(write_all_stalling(&mut Stalled, b"req\n", stall));
        assert!(write.unwrap_err().to_string().contains("stalled"));
    }

    /// An inbound stream that never starts a frame, or stops partway through one, is closed — and
    /// a stopped frame hands its budget back, or one silent sender could hold every other's room.
    #[test]
    fn a_silent_or_stalled_inbound_stream_is_closed() {
        let quick = Duration::from_millis(100);
        let budget = InboundBudget::default();
        let idle = rt().block_on(read_frame(&mut Stalled, &budget, quick, quick));
        assert!(idle.unwrap_err().to_string().contains("idle"));

        // Announces 1000 bytes, sends 3, then goes quiet.
        struct Trickle(Vec<u8>);
        impl futures::AsyncRead for Trickle {
            fn poll_read(
                mut self: Pin<&mut Self>,
                _: &mut Context<'_>,
                buf: &mut [u8],
            ) -> Poll<std::io::Result<usize>> {
                if self.0.is_empty() {
                    return Poll::Pending;
                }
                let n = buf.len().min(self.0.len());
                buf[..n].copy_from_slice(&self.0[..n]);
                self.0.drain(..n);
                Poll::Ready(Ok(n))
            }
        }
        let mut src = Trickle([&1000u32.to_be_bytes()[..], b"abc"].concat());
        let stalled = rt().block_on(read_frame(&mut src, &budget, quick, quick));
        assert!(stalled.unwrap_err().to_string().contains("stalled"));
        // Only an empty budget admits a full-budget frame.
        let full = crate::transport::inbound::INBOUND_BUDGET_BYTES;
        assert!(
            budget.try_reserve(full),
            "the stalled frame's budget was not released"
        );
        budget.release(full);

        let mut whole = futures::io::Cursor::new([&3u32.to_be_bytes()[..], b"abc"].concat());
        let frame = rt().block_on(read_frame(&mut whole, &budget, quick, quick));
        assert_eq!(frame.unwrap(), b"abc");
    }

    #[test]
    fn our_onion_caps_streams_per_circuit() {
        let cfg = onion_service_config("nd".parse().unwrap(), None).unwrap();
        assert_eq!(
            *cfg.max_concurrent_streams_per_circuit(),
            INBOUND_STREAMS_PER_CIRCUIT
        );
    }

    #[test]
    fn our_onion_asks_its_intro_points_to_rate_limit() {
        let cfg = onion_service_config("nd".parse().unwrap(), None).unwrap();
        assert_eq!(
            cfg.rate_limit_at_intro().as_ref(),
            Some(&TokenBucketConfig::new(
                INBOUND_INTRO_RATE,
                INBOUND_INTRO_BURST
            ))
        );
    }

    #[test]
    fn a_line_arriving_in_pieces_is_read_whole_and_no_further() {
        let mut src = futures::io::Cursor::new(b"{\"ok\":tr".to_vec());
        let got = rt()
            .block_on(read_line_stalling(&mut src, Duration::from_secs(1), 1024))
            .unwrap();
        assert_eq!(
            got, "{\"ok\":tr",
            "EOF before the newline returns what arrived"
        );
        let mut src = futures::io::Cursor::new(b"line one\nline two\n".to_vec());
        let got = rt()
            .block_on(read_line_stalling(&mut src, Duration::from_secs(1), 1024))
            .unwrap();
        assert_eq!(got, "line one\n");
    }

    /// A relay's reply is bounded (`relay_client::MAX_RESPONSE_LINE_BYTES`); one that keeps going
    /// is refused at the cap rather than buffered until the phone runs out of memory.
    #[test]
    fn a_relay_reply_past_the_cap_is_refused() {
        let mut src = futures::io::Cursor::new(vec![b'x'; 5000]);
        let err = rt()
            .block_on(read_line_stalling(&mut src, Duration::from_secs(1), 4096))
            .unwrap_err();
        assert!(err.to_string().contains("longer than"), "{err}");
        let mut src = futures::io::Cursor::new(b"exactly\n".to_vec());
        let got = rt()
            .block_on(read_line_stalling(&mut src, Duration::from_secs(1), 8))
            .unwrap();
        assert_eq!(
            got, "exactly\n",
            "a line that fits, newline included, is read"
        );
    }
}

#[cfg(test)]
mod timeout_floor_tests {
    use super::*;

    // Without it arti's learned timeout ratchets below real build times and disables guard after
    // guard until none are left.
    #[test]
    fn every_client_config_carries_the_circuit_timeout_floor() {
        let mut builder = TorClientConfigBuilder::default();
        apply_common_tuning(&mut builder);
        assert_eq!(
            builder.override_net_params().get("cbtmintimeout"),
            Some(&crate::transport::CIRCUIT_TIMEOUT_FLOOR_MS)
        );
        // A floor below real build times would not stop the spiral.
        const { assert!(crate::transport::CIRCUIT_TIMEOUT_FLOOR_MS >= 1500) };
    }
}

#[cfg(test)]
mod onion_only_tests {
    #[test]
    fn only_v3_onions_are_ever_dialed() {
        // arti dials a plain host through an exit; only onions may be dialled.
        let relay = "bzcqxuxwvtmrmvprsoscnronkjf5wknfuj5ozxiq5fr6qowvnkwrwwad.onion";
        assert!(super::require_onion(relay).is_ok());
        let mut bad_checksum = relay.to_string();
        bad_checksum.replace_range(0..1, "a");
        for bad in [
            "example.com",
            "198.51.100.7",
            "evil.example.onion",
            "bzcqxuxwvtmrmvprsoscnronkjf5wknfuj5ozxiq5fr6qowvnkwrwwad",
            bad_checksum.as_str(),
            "",
        ] {
            assert!(super::require_onion(bad).is_err(), "{bad}");
        }
    }
}
