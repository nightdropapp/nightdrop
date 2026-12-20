# Night Drop — Architecture

A privacy-first 1:1 messenger. No server-side keys, no logs, P2P over an anonymity
network, with messages stored on-device by default. Anonymous identities only.

This document is the design source of truth: when code and doc disagree, reconcile them in the
same change. It began as the plan; sections still marked _(planned)_ describe intended structure,
not existing code. Procedures (releases, publishing, operations) are in `MAINTENANCE.md`.

---

## 1. Goals & Non-Goals

**Goals**
- End-to-end encryption where **only sender and receiver** can read messages.
- **No server-side keys, no logs.** Any server component handles only opaque,
  E2E-encrypted blobs and learns as little metadata as possible.
- **P2P first**; minimal server usage only where strictly necessary.
- **Anonymous identities only** — no phone numbers, emails, or accounts.
- **On-device storage by default**; optional 24h server storage to reduce device
  space, with a **visible in-chat warning to both parties** while it is active.
- Cross-platform: iOS, Android, Windows, Linux, macOS — from one codebase.
- Communication tunneled through **Tor** (pluggable for other anonymity networks).
- Accept donations without accounts: **privacy coins** (Monero, Zcash) and Bitcoin via **silent payments**.

**Non-Goals (v1)**
- Group chats (the design leaves room for MLS later; v1 is strictly 1:1).
- Account recovery via a central service. Identity is device-held (see §7).
- Any feature requiring a persistent, identity-linked server account.

### 1a. Non-negotiable invariants

These define the product. Do not violate them, and flag any change that would:

- **No server-side keys, no logs.** Any server (the relay) handles only opaque, E2E-encrypted blobs
  and must not learn or store keys, plaintext, or persistent identity-linked metadata.
- **Local-first storage.** Messages live on the device by default. Server storage is **opt-in,
  capped at 24h**, and while active **both parties see a persistent in-chat warning** that messages
  are stored remotely.
- **Anonymous identities only.** No phone numbers, emails, or accounts. Identity is a device-held
  keypair.
- **Security-critical code lives in the Rust `core/`**, never in Dart. Key material, ratchet state,
  transport, and at-rest crypto stay in Rust; Dart handles plaintext only at the UI edge.
- **Authorization before first message.** A stranger cannot message a user until authorized: QR =
  pre-authorized pre-key bundle; short code = PAKE secret required (§5).
- **Tor by default**, behind a pluggable `Transport` interface — never hardcode a non-anonymized
  network path. **One approved exception** (decided 2026-10-03): "Get bridges" on the bridges screen
  (the `moat` crate, 0.1.28) fetches WebTunnel bridges from the Tor Project directly, because it
  exists for when Tor is blocked. It runs only after a consent dialog saying it is not through Tor
  and that nothing goes to Night Drop, and it may reach only the CDN fronts and
  `bridges.torproject.org`. **Second approved exception** (decided 2026-10-18): **Nearby**,
  "Also connect on the same Wi-Fi" (`docs/design/nearby.md`): off by default and turned on **per
  chat by both people**, it sends that chat's frames over the local network instead of Tor while
  both are on one network, after a dialog saying what it reveals (each learns the other's local
  address; anyone on the network sees that the devices talk). It may only connect to a private
  address in our own subnet that the contact itself gave us: announced end to end, or (decided
  2026-11-09, so phones that change network with no internet still find each other) in a local
  beacon keyed from the pair secret shared in the encrypted pairing Hello; older beacons use the
  per-toggle token announced end to end
  (`docs/design/nearby.md` §5a). Do not add another direct path without the same explicit
  decision.
- **Backups are user-owned secrets.** The backup password is randomly generated, shown once, never
  persisted, and zeroized when its window closes. The server-stored backup (opt-in, default 24h /
  max 36h) holds an opaque encrypted blob only and never receives the password; losing it means
  losing the backup, by design (§7).
- **Backups bundle the onion identity** (the key that *is* the `.onion`), not just identity and
  sessions. The `.onion` is not derivable from the identity, and each chat stores the *peer's*
  address with nothing refreshing it after pairing — a restore without the key yields a new onion,
  stale peer addresses everywhere, and **both sides restored = permanently "peer offline"**. A
  stable onion is not a privacy leak: v3 descriptors are published under blinded keys, so only
  someone already given it can reach you.
- **Prefer audited crates** (`vodozemac`, `arti`, a vetted PAKE) over hand-rolled crypto; any new
  cryptographic primitive needs explicit justification.
- **v1 is 1:1 only.** No group-chat assumptions (MLS later; `docs/design/group-chat.md`).

---

## 2. Technology Decisions

| Concern | Choice | Rationale |
|---|---|---|
| App framework | **Flutter (Dart)** | One codebase for all 6 targets; lightest for a solo maintainer; UI has no web renderer (no XSS surface). |
| Security core | **Rust**, called from Dart via FFI | All key-handling, ratchet, transport, and storage crypto live here. Memory-safe; audited once; identical on every platform. |
| Anonymity transport | **Tor via `arti`** (Rust Tor), embedded as a library | Works on iOS without a separate daemon; no system Tor dependency. Wrapped behind a pluggable `Transport` interface. |
| E2E protocol | **Signal Double Ratchet** via `vodozemac` | Audited, forward secrecy + post-compromise security; ideal for 1:1. X3DH-style initial agreement, made **hybrid post-quantum** by folding an ML-KEM-768 secret into the root key when the bundle carries an ML-KEM key (`docs/design/post-quantum.md`). |
| Stranger authorization | **PAKE (e.g. SPAKE2)** for short codes | Shared "bouncer" secret is proven, never transmitted; also defeats MITM. |
| Local storage | Encrypted local DB (key in OS keystore) | At-rest protection of message history and identity keys. |
| Donations | Monero, shielded Zcash, Bitcoin silent payments | No custody, just published addresses; Bitcoin for reach, stated as less private. |

The **golden rule:** anything security-critical (keys, ratchet state, plaintext,
transport, at-rest encryption) lives in the Rust core. Dart/Flutter never touches
raw key material or plaintext beyond what it must render.

---

## 3. Component Overview

```
night-drop/
├── app/                 # Flutter application (UI, navigation, platform shells)
├── core/src/            # Rust security core (compiled to a per-platform lib)
│   ├── api.rs           # the FFI surface (flutter_rust_bridge)
│   ├── node.rs, node/   # the protocol engine: pairing, messaging, mailboxes, backup
│   ├── identity/        # keypair generation, anonymous identity
│   ├── crypto/          # vodozemac wrapper: hybrid X3DH + ML-KEM start, Double Ratchet
│   ├── pake/, pqkem.rs  # SPAKE2 bouncer for short codes; ML-KEM hybrid
│   ├── wire/            # versioned, padded frames
│   ├── transport/       # pluggable Transport trait; arti (Tor), LAN, client auth
│   ├── relay_client/    # client side of the relay: rendezvous mailbox + 24h blobs
│   ├── storage/         # encrypted local store + keystore integration
│   ├── directory.rs     # the signed relay directory
│   └── update.rs, diag.rs, lifecycle.rs
├── relay/               # Minimal server (Rust): rendezvous mailbox + store-and-forward
├── webtunnel/, moat/    # in-process WebTunnel client; "Get bridges" client
├── third_party/         # vendored, patched crates
├── website/             # Marketing / features site (static), also the onion update channel
└── ARCHITECTURE.md
```

The Dart↔Rust boundary is a small, explicit FFI surface (`core/src/api.rs`, mirrored by the Dart
seam `app/lib/src/core/nightdrop_core.dart`): high-level calls like `createIdentity`,
`createInvite`, `joinWithShortCode`, `authorize`, `sendMessage`, `setRemoteStorage`. Plaintext
crosses the boundary only at the UI edge.

---

## 4. Identity Model

- An identity is a **long-term keypair** generated on-device. No registration.
- Default display name is **"Anon"** for both parties. Each user may set a
  **per-chat** display name (their own name, scoped to that conversation).
- Identities are **device-held**. Losing the device means losing the identity and
  history unless the optional encrypted backup (§7) is enabled.
- **One identity per install**, deliberately. Compartmentalisation — separate identities for
  separate contexts — is delegated to the operating system: a second copy of the app in an isolated
  profile (Samsung Secure Folder, an Android work profile, or a second user) gets its own storage,
  its own onion and its own contacts, protected by hardware-backed keys we cannot match in-app. An
  in-app switcher could not have offered deniability either, since arti stores the onion secret key
  as a plaintext file outside anything we encrypt, so a second identity is visible to anyone who
  images the device. Tested, with the one real limitation (no background delivery while the profile
  is locked, and mail expiring after 24h): `docs/multiple-identities.md`.

---

## 5. Pairing & Authorization

Two strangers must establish a chat before any message or ratchet keys finalize.
There are two entry paths; **both result in a mutually authorized, E2E session.**

**No relay takes part in first contact (0.2, `docs/design/optional-relay.md` §5).** The joiner's
`Hello` goes to the inviter's onion directly, held and retried until it lands. It gets through an
onion that admits only contacts because the invite carries a **pairing pass**: the inviter mints a
client key, authorizes it on its own onion as `pass:<one-time key>`, and puts the secret in the
QR or short-code response (`ck=`). The pass is single-use (revoked when a `Hello` uses that
one-time key) and lapses after 24 h. Its holder can reach the inviter and nothing more: the
`Hello` still lands as a request. The `Hello` itself (E2E as the pre-key message) carries the
joiner's relay set, its client key for the inviter's onion, and a **reply pass** for its own onion.
The inviter holds both keys unused, and tells the request nothing about itself (version, burn
support, relays), until the user taps **Accept**; Decline leaves it nothing.

### 5a. QR code — pre-authorized
- The QR encodes a **one-time pre-key bundle + capability token** (and the onion
  address / rendezvous pointer).
- Scanning it is an explicit act of authorization, so the session can begin
  encrypting immediately — no extra secret needed.
- Pre-key bundles are one-time use; scanning consumes the token.
- From 0.2 it also carries the inviter's single-use **pairing pass** (`ck=`, above). It does
  not carry the inviter's relay set: the joiner holds its messages until the inviter's first
  `RelaySet`, which goes out on Accept.
- Pairing an open chat again replaces its session, and whatever was not yet delivered is sealed
  for the old one. Each side therefore seals its unconfirmed text messages again
  (`resend_unconfirmed`): the inviter as it adopts the joiner's `Hello`, the joiner once
  `Approved` says the inviter has. Photos, files and burn messages are not resent.
- Every bundle also names a one-time **ML-KEM-768** key: the short-code answer carries it (`pq=`),
  while the QR and shared link carry only its SHA-256 (`pqh=`, to keep the QR small), and the joiner
  fetches the key from the inviter over Tor (`PqKeyRequest` → `PqKey`) and checks it before joining.
  The joiner's `Hello` carries the ciphertext, and the session's root key comes from both the X25519
  handshake and the ML-KEM secret (`docs/design/post-quantum.md` §4.1). A bundle without it, from an
  older build, starts a classical session, and both chats say so.

### 5b. Short code — rendezvous mailbox + PAKE "bouncer"
The short code resolves to the peer via a **minimal, untrusted rendezvous mailbox**
(see §5c) and is gated by a **PAKE secret** that carries all the security. The code is
structured like Magic Wormhole's — a non-secret slot plus secret words:

```
   4-cedar-lantern-river
   ^ ^^^^^^^^^^^^^^^^^^^^
   |   PAKE secret words  → never sent to the server; feed SPAKE2 (the bouncer)
   mailbox slot (nameplate) → the rendezvous lookup key; not secret
```

Flow (**interactive SPAKE2**, `core/src/pake` + `node::run_join_handshake` /
`node::service_invites`):
1. **Inviter** picks a **slot** + secret words, reads out the full `slot-secret-words`
   code out-of-band, and *stages* the invite locally (their onion address + a fresh
   pre-key bundle). Nothing decryptable-by-the-code is posted; the background poller
   simply watches the slot for a joiner.
2. **Joiner** enters the code and posts a **SPAKE2 opener** (keyed on the secret words)
   to the slot's joiner leg. The inviter answers with its own SPAKE2 message plus the
   invite payload **sealed under the SPAKE2 shared key**. Both sides now hold the same
   key **iff** they used the same words.
3. The joiner opens the sealed payload — the AEAD tag is the **key-confirmation** step,
   so a wrong code (or a MITM who lacks it) simply fails to open — then dials the onion
   over Tor. The recipient still shows an explicit authorization prompt before the first
   message. This authorizes the stranger **and** prevents MITM.

Because SPAKE2 is a PAKE, the secret words are never sent and **no offline dictionary
attack** is possible: an observer of the rendezvous traffic cannot test a candidate code
without a fresh online handshake, and the sealed payload is readable only by a party who
completes SPAKE2 with the right words. The rendezvous is therefore **never trusted** — a
guessed or random slot yields only un-attackable protocol messages. **Online** guessing is what
remains: each opener the inviter answers lets its sender test one guess, and the relay operator
sees the slot's mailbox. The secret is four distinct words from sixty-four (~24 bits; sixteen, ~15
bits, until 2026-10-13), so an inviter that
answered every opener could be brute-forced within the code's 10-minute life. An invite therefore
answers at most **three distinct openers** (`MAX_OPENERS_PER_INVITE`; a joiner's re-posts of the
same opener don't count) and is then retired — three guesses in ~15.2 million, about 1 in 5 million
(Magic Wormhole, the same design, accepts one guess in 65,536). The three, rather than one, leave
room for a joiner who gives up and retries the same code, which makes a new opener. The price is that junk
openers can burn a code, which the joiner sees as a timeout and fixes with a fresh code. (The earlier scheme
sealed the payload under an Argon2 key from the words with a fixed salt, which *was*
offline-attackable for low-entropy codes; SPAKE2 replaced it.) The tradeoff is that
pairing is now **interactive**: the inviter must be reachable to answer, which the poller
handles automatically while a code is outstanding.

Because it is interactive, **the outstanding invite is persisted** (`pending_invites`, alongside
`pending_control`), not merely held in memory. Anything that rebuilds the core mid-pairing — the
guard heal, "Reset Tor connection", a restore — otherwise stops answering the rendezvous while the
inviter's screen still shows the code, so the joiner times out with "the inviter never answered"
and blames the wrong side. That was observed on 2026-08-03 between two fresh identities, which is
the worst case: a new identity's first descriptor publish is slow enough that the 150 s heal
reliably fires *during* pairing, so the people most exposed were new users on their first attempt.
The monotonic `Instant` expiry persists as unix seconds; on load, expired invites are dropped and
the remaining time is clamped to the invite's own TTL so a backwards clock jump cannot extend a
code's window. Side benefit: a short code now also survives an ordinary app restart within its TTL.

In both flows the recipient sees an explicit **authorization prompt** before the
first message is delivered.

**Pending state is persisted, and this is load-bearing.** A request awaiting approval is an ordinary
chat in the store, flagged unapproved. It was not flagged at all until 2026-08-02: the field did not
exist and restore assumed approval, so *any restart promoted an unapproved stranger to a contact* —
the invariant above held right up until the app was closed. A missing flag in an older state file
reads as approved, so upgrades don't demote real contacts. Pinned by
`a_pending_request_is_still_pending_after_a_restart`.

### 5b′. Safety-number verification (defense in depth)
PAKE/QR already authenticate the first handshake, but users can additionally confirm no MITM
sat on the pairing channel by comparing a **safety number** — `SHA-256` over the *sorted* pair
of long-term identity keys (domain-separated), rendered as 12×5 digits. Because it's symmetric,
**both devices show the identical number**; a mismatch means different keys on the two ends. A
QR of the raw 32-byte fingerprint enables scan-to-verify. State is a per-contact `verified`
flag (persisted). Since a contact is keyed by its identity key, the key can't silently change
mid-chat — a re-paired contact is a new, `unverified` contact, which is itself the "new identity"
signal. All derivation is in `core/` (`Node::safety_number` / `safety_qr` / `verify_safety_qr`);
Dart only renders the string and toggles the flag. See `docs/design/key-verification.md`.

When one side toggles `verified`, `set_verified` also sends the peer an **authenticated
`Frame::Verified` control frame** (state carried by *which* of `MARK_VERIFIED`/`MARK_UNVERIFIED`
decrypts on the ratchet, so there's no tamperable plaintext flag). The receiver sets a separate
`peer_verified` field and shows an **informational** note ("the other person marked this
verified") — it **never** touches the receiver's own `verified`. This is deliberate: verification
is not transitive, so a compromised peer can't forge a verified badge on the other's screen; each
side must still compare the number itself. `peer_verified` is per-contact, persisted, and reset
on a re-pair (new session) exactly like `verified`.

### 5c. The rendezvous mailbox
- A **stateless meeting point** that allocates ephemeral slots and relays the short-TTL
  **SPAKE2 handshake messages** for each (a joiner leg and an inviter leg per slot),
  deleted on pickup. **No keys, no logs**; it sees only PAKE protocol messages and a
  payload sealed under a key it cannot derive, reached over Tor (no IPs).
- It is **not a separate service** — it is one extra endpoint on the same minimal
  relay box (§6, `relay/`), keeping server footprint to a single component.
- It is used **only for first contact via short code**. The QR path (§5a) embeds the
  onion address directly and never touches the rendezvous. After pairing, peers
  exchange any **updated onion addresses in-band** over the E2E channel (or via the
  §6 relay under an unlinkable derived handle), so the rendezvous is never needed
  again.
- **Codes meet only on relays both people's lists share** (0.2, `optional-relay.md` §5): each side
  posts and looks on its own list. A direct-only device can neither create nor join a code, and
  a join that finds nobody says the two may share no relay and points to the QR. The sealed
  response carries the inviter's relay set (`rs=`) and pairing pass (`ck=`). **Implemented** (#11): on startup the node compares its live onion to the
  last-persisted one and, if it changed (e.g. a rebuilt keystore), sends each contact an
  E2E `Address` frame (`node::announce_address`); the peer updates where it routes replies.

---

## 6. Messaging & Transport

- **Hot path:** onion-to-onion. Each client reaches the peer via Tor (`arti`); when
  both are online, messages flow directly, ratcheted per-message.
- **Bridges (censorship circumvention):** where the public Tor relays are IP-blocked, the
  core loads **vanilla bridge lines** from `bridges.txt` in the Tor state dir and routes
  through them (arti `bridge-client`). Where even bridge IPs are DPI-blocked,
  **obfs4/Snowflake pluggable transports** disguise the traffic: a PT bridge line in
  `bridges.txt` plus a `transports.txt` mapping the transport to its client binary (arti
  `pt-client`, launched on demand). **WebTunnel** needs no binary: since 0.1.22 an in-process
  client (`webtunnel/`, Chrome-identical TLS via BoringSSL) is in every app build, on every
  platform. Bundling the obfs4/Snowflake binaries — especially on mobile — is the remaining
  follow-up. See `docs/bridges.md` and `docs/design/android-bridges.md`.

  **Getting bridges** (0.1.28): the bridge screen can fetch WebTunnel bridges from the Tor
  Project's moat service through the `moat` crate — the **one sanctioned direct, non-Tor network
  path** in the app, because it exists for when Tor is blocked. Domain-fronted (meek via CDN77,
  opening with the same Chrome handshake WebTunnel uses),
  user-initiated after an explicit consent dialog, never automatic; it reaches only the CDN fronts
  and `bridges.torproject.org`, never a Night Drop server, and carries nothing about the user.
  Decided 2026-10-03; details `docs/design/android-bridges.md` §7a.1, user-facing limit in
  `SECURITY.md`.
- **Diagnostics never carry identity.** Two logging channels, deliberately: `devlog!` prints
  identity keys, invite codes, and decrypted names, so it is compiled out of release builds —
  Android's logcat persists them for any `adb`-connected observer. `diag!` (`core/src/diag`) is
  the opt-in field channel that *may* run in a release build, and so records **what happened, not
  who with**: counts, outcomes, and which leg of a protocol ran — never keys, onion addresses,
  codes, slots, or names. It is off unless a build explicitly enables it (`NIGHTDROP_DIAG=1`, via
  `--diag` on the install scripts). Anything identity-linked belongs in `devlog!`. A diagnostic
  build also keeps the same lines in a file on the device, because a phone's logcat holds only
  minutes: `/sdcard/Android/data/app.nightdrop/files/nightdrop-diag.log` (UTC timestamps, 8 MB then
  one `.1` backup; `adb pull` works on a release-signed build). A normal build deletes that file at
  launch, so installing one over a diagnostic build is the purge. One line is written in **every**
  build: a Rust panic logs `nd-panic` (error priority) with the thread name and source location,
  which the binary already contains; the panic message, which can quote an error carrying an
  address, is added only in a diagnostic build and redacted (`diag::install_panic_hook`, from
  2026-11-02). Rust's default hook prints to stderr, which Android discards, so a crash in the
  core used to leave a reporter's logcat with nothing but an abort. arti's own lines (`nd-tor`) are
  rate-limited to 100 events per message shape per minute, with a summary line counting the rest:
  on 2026-09-29 a single hspool retry loop logged 28,000 lines in under a minute and rotated a
  whole day's log away.
- **Each side announces its app version (from 0.1.27).** `Frame::Version` carries the sender's
  Night Drop version (`"0.1.27"`, no build number), E2E-encrypted on the session, at pairing and
  whenever it differs from what that chat confirmed (persisted per chat, so a launch sends nothing
  new; see "standing announcements" below), retried until delivered — the `Frame::Burns` pattern. The receiver stores it
  as `peer_app_version` (`None` = not announced: an older build). It exists so 0.2, which does not
  talk to 0.1.x, can tell per chat who is still on 0.1.x. The cost is that a contact learns your
  exact release; contacts are already authorized and already learn your capabilities, and the
  version is never sent to a relay in the clear or to anyone outside the chat. Older builds cannot
  decode the variant and skip it (`an_unknown_frame_variant_fails_to_decode_rather_than_degrading`),
  without affecting other frames on the direct path or the relay drain.
- **Contacts still on 0.1.x (0.2).** A contact is **outdated** when the version it last announced
  predates `MIN_PEER_VERSION` (0.2), or when a frame of theirs arrives in the older wire format
  (`wire::legacy_sender` reads the sender from a v2 envelope without decoding it; unauthenticated,
  so it can only make us *hold*). Anything we would send an outdated contact waits in the held
  queue instead (`"update"`: "Waiting for {name} to update"), because a 0.1 app would take it off
  the relay or its onion and discard it; control frames wait in order with the messages, and
  standing announcements are retried once it updates. Their first readable frame, or a `Version`
  of 0.2 or later, clears the flag and the queue goes out. The chat shows "{name} needs to update
  Night Drop". And the first load of a 0.1.x state re-holds every text message of ours that no
  receipt confirmed (`resend_unconfirmed`, same ids, so the peer drops what it already has):
  what a 0.1 app sent after the other side updated never arrived. Each outdated contact is also
  told **once, in its own format** (a wire-v2 `Message`, `wire::encode_legacy`), that we updated
  and they need to; our chat notes it was sent (`send_upgrade_notices`; remove after 0.4,
  `SEND_UPGRADE_NOTICE`), and the note goes once they are seen on 0.2 (`forget_upgrade_notice`):
  the second of two contacts to update sends one too, not yet knowing the other updated first. Our `Version` always goes out, even to a contact thought outdated, and
  any readable frame forgets a stale 0.1 version: otherwise two contacts who both updated while
  holding each other's old version would hold everything for each other forever. For the same
  reason an older-format frame does not mark a contact whose last readable `Version` is 0.2 or
  later: a 0.2 app sends that format only for its upgrade notice, which it sends us while still
  holding *our* old version, and arriving after its `Version` it re-marked it as 0.1 (seen on the
  VMs, 2026-10-10; `an_upgrade_notice_from_a_contact_who_announced_0_2_does_not_mark_them_old_again`).
  A contact who goes back to 0.1 after announcing 0.2 is therefore not noticed. Tested on Linux + Windows,
  2026-10-10 (`node/tests_outdated.rs`; the upgrade run in `TODO.txt`).
- **Sending never blocks on the network.** `send` advances the ratchet and stores the message
  under the core lock (the ordered, security-critical step stays synchronous), but on a
  non-synchronous transport (`Transport::is_synchronous()` — false for Tor, true for the in-memory
  transport) it **defers the opaque-byte delivery** to the background poller instead of dialing
  inline. Composing a message returns instantly with the message stored "queued"; the poller
  attempts direct-peer delivery (with a relay fallback when the recipient has relays, otherwise
  the held queue below) on its next tick and flips the status. Only the
  transport delivery moves off the hot path — the crypto boundary is unchanged. Attachments take
  the same path from 0.1.29 (the video pre-signal first, then the payload, matched back to the
  message by its `transfer_id`); before that a media send uploaded inline, holding the core lock
  for the whole Tor transfer.
- **Network dials are time-bounded so the UI never hangs on them.** `send` runs while the core
  lock is held, so an unbounded dial to an offline peer would freeze every other FFI call and the
  poller for as long as arti retries (minutes, at a high `HS_CONNECT_ATTEMPTS`). Direct peer dials
  are capped (`PEER_DIAL_TIMEOUT`) so an offline send fails fast to the relay fallback; relay dials
  are capped (`RELAY_DIAL_TIMEOUT`) without defeating persistence, because the callers that must
  punch through a flaky path (pairing, the relay-retry poller) loop over their own schedule with a
  fresh bounded attempt each time. A capped send is never a lost message — only deferred delivery.
- **The relay self-heals; it is not babysat.** arti can keep the relay process alive while its
  descriptor publisher or introduction points wedge (seen after multi-day uptime: process up,
  onion dark, clients get "could not reach relay") — so `Restart=always` alone never recovers it,
  because nothing crashed. The relay therefore proves its own reachability and exits after a
  sustained outage so systemd restarts it fresh (re-establishing intro points, republishing). A
  weekly `RuntimeMaxSec` backstops any slow degradation the watchdog misses. The onion keystore is
  preserved across restarts, so the address never changes. The relay runs **6 introduction points**
  (vs arti's default 3) and device onions run **4**, so losing an intro point to relay churn leaves
  the service reachable instead of dark.

  **Reachability is proved two ways, because one failure mode is invisible to each.**

  *An end-to-end self-dial.* The watchdog dials its own `.onion` over Tor every 5 minutes and runs
  one real `GetDirectory` through its own accept loop — HSDir lookup, introduction, rendezvous,
  response. Each probe uses a **freshly isolated client**, because arti caches a fetched descriptor
  per (service, client isolation): reusing the main client would answer probe after probe out of
  cache, and skipping the lookup is skipping the failure being hunted.

  *The publisher's ring check.* A probe resolves the service under the one time period its own
  consensus calls current, so a descriptor published to one HsDir ring and missing from the other
  is invisible to it — the probe reaches us over the ring that works while clients on the other
  ring find nothing. arti computes exactly this (`upload_result_state`) and reports it as
  `State::DegradedUnreachable`: "definitely not reachable by all clients". The watchdog reads that
  **one variant only**, never the aggregate's `is_fully_reachable()`.

  That distinction is the whole lesson. `is_fully_reachable()` is arti's summary of *bootstrap
  progress* and is wrong in both directions — it read healthy for ~90 minutes on 2026-08-02 while
  every client timed out, and it reads false on services that are serving perfectly, which is what
  drove the systemd restart counter into the thirties. But it was also *accidentally carrying a
  real signal*: on 2026-08-05 this relay restarted itself twice, and both times the journal shows a
  genuine one-sided outage (8/8 and 5/5 on one period, 0/2 on the other). Replacing the aggregate
  wholesale with a self-dial would have discarded a true positive. Reading `DegradedUnreachable`
  narrowly keeps it without the noise: `Bootstrapping` and `Recovering` — the states behind the
  false readings — are matched *ahead* of it during aggregation, so they can only ever mask it,
  never manufacture it.

  *Confirmed in production, 2026-08-08.* The mapping from a real one-sided outage to
  `State::DegradedUnreachable` had never been exercised deliberately — the decision path downstream
  of it was unit-tested, the arti behaviour feeding it was assumed. The dev relay produced it on its
  own three times in one afternoon, logging the watchdog's own words, "the descriptor is missing
  from one of the two HsDir rings", which is reachable only when that variant is read. No staged
  HSDir block was needed.

  **One clock per signal.** That same journal exposed a bug in the bookkeeping *around* the
  verdict. `Cycle::verdict` is careful that a veto may only be spent against the signal it actually
  explains — the served-clients veto is checked *after* the ring check so that clients reaching us
  over the published ring can never excuse the ring that is not published. The dark-spell clock
  lived outside that function, and an `Inconclusive` cycle cleared it whatever had established it.
  So the ordering was defeated from the outside: a relay alternating between "missing from one ring"
  and "a client got served" reset to 0s every other cycle. That alternation is not noise around the
  failure, it **is** the failure — a one-sided outage serves everyone on the good ring throughout,
  so the veto fires forever and the threshold is unreachable. Observed climbing 0s → 302s → 604s and
  back to 0s for six hours. Each signal now carries its own clock: a good signal stops its own, an
  unusable Tor client clears both (it explains both), served clients clear only the dial's.

  **A restart must be paid for with corroborated evidence**, because it rotates the introduction
  points and strands every client holding the current descriptor until it refetches. Two things
  veto one: a real client's stream served since the dark spell began (the service is live, so our
  probe is what's broken — and a failing probe can't forge this, since a success would end the
  spell), and arti reporting our own Tor client offline/filtered/unbootstrapped (a dial made
  through a broken client says nothing about our descriptor, and a restart can't fix someone
  else's outage). That client-status signal is read in this direction *only* — as a reason to do
  nothing, never as a reason to act; using it as a trigger is the same mistake in a different place.

  Both vetoes apply to the **self-dial only**. Neither may excuse the publisher's ring check: it is
  arti's account of its own uploads rather than a guess about the network, and clients still being
  served is precisely what a one-sided outage looks like from the inside — so honouring the veto
  there would mask the failure permanently. Either signal, sustained past `WATCHDOG_MAX_DARK`,
  restarts. The threshold is several probes wide because probe latency is genuinely high-variance
  (measured 3.4s to 56.8s on a healthy relay, and a cold start can time out entirely once before
  settling), so `PROBE_TIMEOUT` is set well past the worst healthy sample: a tight cap would not
  detect an outage sooner, only invent failures on a relay that is fine.
- **Wedged entry guards self-recover, on both the relay and the app.** After weeks of a persistent
  Tor state dir, arti's confirmed entry guards can churn out of the network; a client stuck on them
  can neither publish its onion nor reach the relay, and a plain re-bootstrap reuses the same
  guards, so it can't recover — this is the state that once had to be cleared by hand. Recovery is
  to delete `guards.json` while **keeping the onion keystore** (stable `.onion`) so the next
  bootstrap picks fresh guards, and **keeping `circuit_timeouts.json`**, which holds arti's learned
  circuit-build-time distribution and has nothing to do with guard choice — deleting it only drops
  the replacement client onto conservative defaults until it re-measures. The relay escalates to
  this automatically: the watchdog counts consecutive unhealthy restarts and, after a plain restart
  (which preserves guard stickiness and fixes intro-point wedges) fails to restore reachability,
  resets guards on the next start. The app does the same in-process, at most once per launch.

  **A guard reset is a last resort, and almost nothing is allowed to trigger one.** Entry guards
  bound the probability that a hostile relay ever becomes our entry, so they are meant to be sticky
  for weeks; rotating them spends real anonymity margin, and anything that can *cause*
  unreachability could otherwise force rotation.

  More to the point, arti repairs a bad guard set by itself. Measured 2026-08-04 with a router
  dropping every packet to all four of a device's confirmed guards while the rest of the internet
  stayed up: a cold start still bootstrapped, sampled a replacement guard, reached `Running` and
  published its descriptor — in about 80 seconds. An earlier measurement saw the incremental case,
  a single guard going unreachable and being replaced in 79 s without discarding the persisted set.

  So the only automatic trigger is `direct_path_wedged`: several sends have failed and *neither* the
  direct path nor the relay has ever succeeded this run. That is positive, end-to-end evidence that
  messages are not moving, and it is self-corroborating — a working relay proves Tor works, which
  makes the problem the peer rather than us. Everything else is the user's explicit
  "Reset Tor connection" action.

  **Two triggers were tried and removed, both for inferring "the guards must be bad" from something
  that was not evidence of it.** The first was "our onion descriptor hasn't published": arti's
  aggregate onion-service state is *bootstrap progress*, with `Bootstrapping` and `Recovering`
  outranking the reachable states in its combination rules, and `Recovering` documented there as a
  state in which the service "may be reachable". A phone with its descriptor on 8/8 HSDirs for both
  time periods, 4/4 introduction points and zero upload failures read as not-published for eight
  minutes, so the heal destroyed a healthy guard set 2.5 minutes into every session — and the
  replacement client, with no guards and no learned circuit timings, was slower than the one it
  replaced.

  The second was arti's own `bootstrap_status()`. It cannot answer this question either.
  `BlockageKind::CantReachTor` is unreachable in arti 0.43 (and still in 0.47) — its match arm has no corresponding
  `ConnBlockage` variant — and the kinds that *are* reachable cannot be acted on, because `online`
  is derived from `last_tcp_success` across relay connections only. A dead guard set and a dead
  network are therefore indistinguishable from inside arti, and rotating guards because the device
  is in a lift spends anonymity margin on someone else's problem. The obvious discriminator —
  probing some non-Tor host to see whether the internet works — is barred by §6's own rule against
  hardcoding a non-anonymized network path. Since we cannot distinguish, we do not guess.

  `Transport::published` therefore answers a UI question only ("can others pair with me yet"), and
  is monotonic within a run, since a published descriptor stays valid on the HSDirs for hours.

- **One Tor instance per state dir.** arti takes an **exclusive on-disk lock** on its state
  directory, so at most one core may be live at a time. Any path that replaces a running core
  — restoring a backup, retrying a failed launch, creating a new identity after one, the guard
  heal above — must call `NightdropCore::shutdown()` first, which drops the transport *and* the
  relay (its dialer holds a clone of the same arti client) and so releases the lock
  synchronously. Dropping the core is not sufficient: the poller thread keeps the transport alive
  until its next tick, and across the FFI boundary the Rust object is only freed by a Dart
  finalizer at an unpredictable time. Two live instances fail with `State already locked`, which
  must never be reported to the user as a bad password.
- **Shutdown waits for the background threads, it does not just signal them.** Releasing the lock
  means *every* handle is gone, and two threads hold one past a teardown: the poller, which
  snapshots `RelayClient`s and drains them off the core lock (§1.5.2) — each clone carrying an
  `Arc<TorClient>` + the tokio runtime — and the Tor transport's idle-stream reaper, which holds
  that runtime (and therefore the arti tasks that own the lock) between sweeps. A replacement
  client built while either is alive comes up **read-only** ("Another process has the lock on our
  state files"), and a read-only client cannot persist the fresh guards a heal just picked — so
  the heal repeats, indefinitely. Both threads therefore sleep on a `StopSignal` (`lifecycle.rs`)
  and signal their exit, and both teardown paths wait for that exit **with a bound**: the same
  code runs the duress wipe, where hanging the app is worse than a late lock release, so an
  expiry is logged to diagnostics and execution continues. To keep the bound honest, an in-flight
  relay request is cancelled when the transport closes rather than running out its 30 s dial
  timeout.
- **No network I/O while holding the core lock.** Every blocking network step runs in three phases:
  snapshot what it needs under a brief lock, do the I/O with the lock released, re-acquire only to
  apply the result. That was true of the relay drain (§1.5.2) and is now true of **sends**
  (`plan_pending_sends` → `execute_sends` → `apply_send_outcomes`).

  A send is a peer dial (up to `PEER_DIAL_TIMEOUT`) plus, on failure, a relay post per target (up
  to `RELAY_DIAL_TIMEOUT` each), and it used to run inside `apply_tick` with the lock held. On a
  healthy network that is invisible. On a device whose circuits are timing out it pins the lock for
  minutes, and *everything* queues behind it — UI reads, and the teardown itself. Measured on a
  phone (2026-08-03): the user tapped "Reset Tor connection" and nothing happened at all, because
  `shutdown` could not take the lock the poller was holding for a dial that would never complete.
  The app was least able to recover exactly when it most needed to.

  Two consequences worth keeping: `shutdown` **tries** for the lock with a bound and proceeds
  without it rather than waiting (an unbounded acquire made "bounded shutdown" a lie), and the
  transport is held as an `Arc` so a send can carry a handle across the unlocked window.
  **Control frames and relay retries go through an outbox (0.2).** `Node::deliver` used to dial
  inline, so every control frame did its I/O under the lock: the once-per-run announcements
  (`announce_burns`, `announce_version`, `announce_mailbox`, `reannounce_address`), `announce_relay_set`,
  name/verification/storage/disappearing changes, chat-delete and screenshot notices, the
  `flush_pending_control`/`flush_held`/`sweep_unconfirmed` retries, cover traffic, and the
  relay recall + re-post of an edit or unsend. Now each is sealed under the lock (the ratchet has to
  advance there) into an `Outbound` — the frame, its route (direct then relay, relay then direct,
  relay only) and what to record when it lands — and `Node::send_or_queue` either runs it at once on
  a synchronous transport (tests, demo) or queues it. The poller runs queued entries on their own
  job, one round at a time, and re-takes the lock only to apply them (`apply_outbound`).

  What used to hang off a synchronous result is recorded instead. A standing announcement sets
  its flag when queued, so the next tick does not queue a second copy, and clears it on failure, so
  the tick after retries.

  **Standing announcements are sent on change, not per launch (0.2).** Burn support, app version,
  address, screenshot capability and the relay set are each recorded per chat as what that
  contact confirmed (`Chat::told_*`, `relays_told`, persisted), and re-sent only when ours differs.
  Until 0.2 the first four went to every contact on every launch, trying their device first, which
  told every contact when we came online and, with held messages (`optional-relay.md` §4), would
  have flushed their queues at once. `ANNOUNCE_ONLINE_ON_START` (off) restores the per-launch
  behaviour as a deliberate "I'm online" signal; `node/tests_announce.rs` runs both settings.

  **Pairing passes (0.2, `optional-relay.md` §5).** Pairing never uses a relay. The QR and the
  short-code response carry a single-use, 24-hour pass for the inviter's onion, so the joiner's
  `Hello` gets through even when that onion admits only contacts; the `Hello` carries the joiner's
  key for the inviter's onion and a reply pass for its own. Both wait for the user's Accept, and
  a request is told nothing about us until then.

  **The held queue (0.2, `optional-relay.md` §4).** A frame that reaches neither the peer nor a
  relay is held (`Node::held`, persisted, in send order) instead of being dropped. With no relay
  between the two people (either is direct only, or the peer's set is not known yet) messages
  show "waiting", and control frames are held with them. Such a contact is retried directly, oldest
  frame first and one at a time, on a per-contact backoff (1 min doubling to 5 min, 15 in the
  background) that every other retry to them also respects, and flushed at once when a frame
  arrives from them directly. A chat-delete `Closed`, a screenshot notice, or a joiner's first-contact `Hello` goes into the persisted
  `pending_control` before its first attempt, marked in flight while queued; a copy landing removes
  it, and since the chat may be gone it carries its own mailbox handle. At poller exit anything still
  queued is applied as failed, so every retry is back in place for the final save. The calls a user
  waits on — approving a request, edit and unsend —
  take their own entries (`take_caller_outbox`) and send them after releasing the lock, still
  reporting a failure; edit and unsend run as three steps (`begin_edit` → recall without the lock →
  `finish_edit`), because the frame they send depends on whether the recall succeeded. Logout and
  the duress wipe still deliver inline: they end the session, so nothing is left to wait on the lock.
  (Earlier steps on the same road: the relay-directory fetch in 0.1.28, the server-backup post and
  the inviter side of short-code pairing in 0.1.29 — `invite_service_plan` → `service_invites` →
  `apply_invite_service`. That one used to run only after a whole mailbox drain round, and once v2
  polling fragments made a round take over a minute on a phone, an Android inviter answered after
  the joiner's 120 s wait had run out.)
- **Inbound bytes are bounded, not only each frame.** A peer frame is capped by its length prefix
  (`wire::MAX_FRAME_BYTES`, sized for the largest attachment) before its body is read, but frames go
  into a channel the core drains on its own schedule, and any number of streams can be reading at
  once. Every networked transport (Tor, TCP, LAN) therefore shares an `InboundBudget`
  (`transport/inbound.rs`): 64 MiB of frames read, being read, or waiting for the core. A reader
  reserves a frame's length after its prefix and waits for room — stalling that sender's stream, so
  the back-pressure is the network's — and drops the connection after 60 s. One frame is always
  admitted when nothing is held, so an attachment larger than the budget still arrives alone. The
  same holds for what a relay sends back: a relay reply line is read with a cap
  (`relay_client::MAX_RESPONSE_LINE_BYTES`), which the relay side makes safe to enforce (§11.2).
- **Offline / space-saving path:** a **minimal relay** stores **E2E-encrypted blobs
  only**, for at most **24h**, when a peer is offline or when the user opts into
  server storage to save device space.
  - The relay never holds keys and cannot read content.
  - Metadata is minimized; blobs are addressed by derived handles that carry no identity
    key and no onion address. **Through 0.1.25 a handle was a static hash of the recipient's
    long-term identity key**, stable for the life of that identity: the relay could not tell
    *who* a mailbox belonged to, but could tell that two deposits were for the same person and
    build a contact graph from co-occurrence. **From 0.1.26** each chat agrees its own secret and
    mail goes to a handle derived from it, the recipient and the UTC day
    (`docs/design/mailbox-handles.md`): unlinkable across senders and across days, but **not**
    within one pair-day, and never "ephemeral" — §5b of that doc defines both words. Polling is
    fragmented onto isolated Tor circuits (§5c), without which collection would re-link what the
    deposits hide. A chat with a peer on an older build stays on the static handle both ways,
    and the newer side is told (§5.4).
  - When server storage is active, **both parties see a persistent in-chat warning**
    that messages are stored remotely.
- **Multi-relay / self-hosting (#17), optional relay (0.2):** each device keeps a **relay list**
  of up to 4 entries, the Night Drop relay (symbolic: the baked-in relay plus the signed
  directory's) and onions the user added; an empty list is **direct only**
  (`docs/design/optional-relay.md`). Contacts are told the **complete** set E2E
  (`Frame::RelaySet`, also inside the pairing `Hello` and the short-code response), and a sender
  posts to exactly that set: no implicit relay, nothing while the recipient's set is unknown or
  empty, and nothing at all while the sender is direct only (`Node::post_route`). A relay removed
  from the list is still drained for 24 h. Because a mailbox handle is
  **relay-agnostic** (the same handle works on every relay) and every queued blob is already
  sealed under a recipient-derived key, a sender simply seals **once** and posts the identical
  blob to every relay in the recipient's set (`queue_on_relays`); the recipient drains all
  of them and **de-duplicates by content hash** (`seen_frames`), and an edit/unsend recalls
  **every** copy. This buys **availability + censorship-resistance** if a relay is down or
  blocked — it is explicitly **not** an anonymity layer and relays never gossip (anonymity stays
  with Tor). No new trust, keys, or metadata surface. Full rationale:
  `docs/design/multi-relay-mailboxes.md`.
  - **Relay-health feedback.** Each poll records whether our own advertised relays answered
    (`relay_health()`); if a self-hosted relay goes dark the app warns the user and nudges them to
    add a backup relay, so degraded redundancy is visible instead of silent. And if opt-in server
    storage is on but no relay is reachable to store a copy (the message still went peer-to-peer),
    the chat's storage banner downgrades to "delivered but not stored" rather than implying a
    server copy exists.
  - **Signed relay directory — rotate the relay set without an app update (#17 tail).** Each relay
    can serve an **operator-signed** relay list (`Request::GetDirectory` → one-line
    `SignedDirectory` JSON). The operator holds an **Ed25519** key whose public half is **baked
    into the app** (`directory::DIRECTORY_PUBKEY`). **From 0.1.28** the app fetches it once a day
    over Tor from **our onion site** (`website/relays.json`, `directory::SITE_PATH`; daily after a
    good fetch, 3 h after a failed one, schedule persisted), so losing every relay a user knows no
    longer stops them learning the replacements; only when the site fails does it ask the relays,
    once. Up to 0.1.27 it asked on every relay poll, from whatever relay it could still reach
    (primary **or** any advertised/discovered relay),
    verifies the signature against that baked-in key, and — only if the payload's monotonic
    `version` is newer than what it already trusts — adopts the relays as `discovered_relays`
    (shared defaults it drains, pairs over, and posts to, alongside `my_relays`). Because trust is
    anchored in a key **only the operator holds**, a hostile relay cannot inject relays, and the
    monotonic version blocks rollback to a stale list. This closes the "lost the primary relay's
    onion key → every user is stranded" failure: publish a new signed list (carrying the new
    onion) from *any* still-live relay and every app migrates itself. The production key is baked
    in (`directory::DIRECTORY_PUBKEY`; an all-zero key would verify nothing). Operator flow:
    `nightdrop-relay gen-directory-key` (mint the key, paste the public half into the app, rebuild)
    → `relay/deploy/sign-directory.sh` (wraps `nightdrop-relay sign-directory`), which writes
    `website/relays.json` (the copy apps fetch) and `<state>/relay-list.json` for each relay. `discovered_relays` + `directory_version` persist in
    the encrypted store and travel in backups. **From 0.2** the directory's relays are what the
    **Night Drop** entry of the relay list stands for: used only while a list (ours, or the
    recipient's we post to) includes it, and a direct-only device does not fetch the list at all.
  - **Private (restricted) relays — self-host for just your circle (§3.2).** A relay can gate its
    onion to **authorized clients only** using the same Tor **restricted discovery** as onion client
    authorization (#22), applied to the relay's onion instead of a chat onion. When
    `<state>/authorized-clients/` holds ≥1 authorized-client key the relay runs **PRIVATE**: an
    unauthorized client cannot even fetch its descriptor, let alone post. This preserves the
    identity-blind invariant — the relay authenticates at the **Tor layer** with x25519 client keys,
    never learning chat identities. Flow: each device runs `create_relay_access_key(relay_onion)`
    (`NightdropCore` FFI → `Node::relay_access_key`: minted once, kept in the sealed store
    (`relay_keys`), re-inserted into arti's in-memory keystore at startup, and presented
    automatically on later dials) and shows the operator the public `descriptor:x25519:…` — **no
    app screen does this yet** (`RELAYS.md`); the operator runs `nightdrop-relay authorize-client <name> <key>`
    (revoke/list mirror it). An empty authorized set = a normal **PUBLIC** relay (today's default) —
    we never restrict with zero clients (that would lock everyone out). Authorizing/revoking after
    launch is picked up live (the directory is watched); the first authorization / last revocation
    flips PUBLIC↔PRIVATE and needs a restart. In-band auto-distribution of access keys (owner's
    contacts authorized automatically over the paired channel) is a deliberate future step: it needs
    either co-location or an authenticated remote-authorize op, so v1 keeps authorization a manual,
    SSH-`authorized_keys`-style operator action. See `RELAYS.md`.
- **Transport is pluggable:** Tor is the default implementation of the `Transport`
  trait; the interface allows adding other anonymity layers (I2P, Snowflake, etc.)
  where Tor is network-blocked.
- **Nearby — the same-Wi-Fi path (`transport::nearby`, `node/nearby.rs`, 0.2.2):** per chat and
  opt-in on both sides (§1a's second exception), a chat's frames go device to device over the local
  network when both are on one, with Tor behind every send. `NearbyTransport` wraps the Tor
  transport and keeps the onion as the address; each side announces its local `ip:port` and a
  per-chat token on `Frame::Captures`, a local connection opens with a proof using the pair secret
  or legacy tokens both ways,
  and only private addresses in our own subnet are dialled or answered. Content stays end-to-end
  encrypted and padded, so a local observer sees only that two devices talk — it is **not
  anonymized**. **Beacons (§5a):** while a chat has it on, each device broadcasts on its local
  networks a beacon only that contact can recognise (keyed from the shared pair secret, never
  repeating), so two phones can find each other even when Nearby is first enabled offline; the
  address a beacon gives is held in memory and replaced by the contact's next announcement;
  beacons go out for two minutes after Nearby starts or the device joins a network. Listening is
  active only while at least one local chat has Nearby enabled. The local connection opens with a
  challenge-response on the pair key, so nothing on the wire can be replayed. Bluetooth is designed (`docs/design/nearby.md` §10), not built. The older LAN-only core
  (`transport::lan`, `NightdropCore::new_lan`) remains only for the device integration tests.
- **Metadata protection — fixed-size framing:** every `Frame` is length-prefixed and
  **zero-padded to a fixed size bucket** (`core/src/wire::encode`, `WIRE_VERSION` 2) before it
  touches the transport, so a passive observer can't use frame length to distinguish a short text,
  a rename, or a control ack — they all look identical on the wire. This blunts the "Alice sends
  2 KB → Bob receives 2 KB" size-correlation channel that onion routing alone leaves open. (Coarse
  buckets for media; timing/volume correlation is a separate, harder problem — see the transport
  alternatives note and the mixnet discussion.)
- **Authenticated control plane:** the peer-state control signals `Closed`, `Ack`, `BackedUp`,
  `Verified`, `Screenshot`, and `Captures` are **E2E-authenticated** — each carries an encrypted fixed marker on the ratchet, and the
  receiver acts only if it decrypts to the expected value (`node::MARK_*`, `verify_control`). This
  closes a spoofing/replay gap: without it, anyone who knew your identity key could forge a
  "the other person deleted this chat" (`Closed`), a false delivery `Ack`, a fake backup
  transparency scare, or a fabricated screenshot accusation (`Screenshot`) — that last one being a
  way to manufacture distrust between two people who have no other channel to check. Message *content* was always ratchet-authenticated; this extends the same
  guarantee to the signals that mutate chat state. `Closed` and `Screenshot` are additionally
  **held for retry** (`pending_control`) when neither the peer nor a relay is reachable as they are
  raised: both report a one-off event the user cannot resend by hand. Design record for the
  screenshot signal, including what detection can and cannot see:
  `docs/design/screenshot-transparency.md`. `Captures` is the same machinery carrying a *capability*
  rather than an event — whether the sender's device can report screenshots at all — encoded as
  **which of two markers decrypts**, so the boolean is authenticated rather than carried in the
  clear. It is shown to the **peer**, who is the one deciding what to send: below Android 14 a
  capture raises no notice, so the absence of one means nothing. Unknown (`None`) must never render
  as "captures are visible".
- **Onion client authorization (reachability gate):** the Tor transport can restrict *who may even
  fetch our onion descriptor* to paired contacts, using v3 **restricted discovery**
  (`core/src/transport/{client_auth,tor}.rs`, `--features tor`). Each side hands the other a **public**
  client descriptor-encryption key during pairing and on address rotation (`Frame::ClientKeySealed`,
  `node::announce_client_key`), sealed on the pair's session: the key is public, but the frame must be
  authenticated, or anyone able to deliver one could replace a contact's key and cut their direct path
  (the plaintext `Frame::ClientKey` before 0.2 did exactly that and is now ignored); we write authorized peers' keys into a directory arti watches, and
  `delete_chat`/`logout` revoke them. This is **defense-in-depth**, not a new secrecy boundary (the
  ratchet already provides that): it raises the cost of frame injection, address scanning, and presence
  probing by stopping the *connection*, not just the payload. It stays **off until the first contact is
  authorized** (empty set ⇒ normal public onion — no lockout), latches on the next launch. First
  contact under restriction rode the relay fallback until 0.2; from 0.2 it uses **pairing passes**
  (§5), and a request's key is authorized only when the user accepts it, not on arrival. **Live-validated over real Tor**
  (`tor_smoke::restricted_onion_admits_authorized_client_and_refuses_unauthorized`, `#[ignore]`d): an
  authorized client is admitted to a restricted onion and an unauthorized one is refused. The client
  half rides arti's **experimental** restricted-discovery API, so that test is the upgrade canary and
  restriction stays opt-in until exercised across physical devices — see `docs/design/onion-client-auth.md`.
- **Framing & versioning:** peers exchange `Frame`s (`core/src/wire`) as a versioned envelope
  `{"v":3,"f":<frame>}` (`WIRE_VERSION`; 3 since 0.2), length-prefixed and padded as above. Everything in a
  frame is already E2E-encrypted or public handshake material — the transport and relay
  see only these bytes. The version lets two installed builds detect an incompatible
  protocol change and reject it with a clear error rather than misparse it; bump it on any
  breaking change to `Frame` or the framing. The relay's own request/response lines carry a **separate**
  `RELAY_VERSION` (§11.2), so the two protocols evolve independently.

**Storage default:** messages are stored **locally on the device**. Server storage
is **opt-in**, time-boxed to 24h, and always surfaced to both users.

> **Build plan:** the relay store-and-forward, 24h time-bomb, delivery acks, and
> offline notifications are specced in **§11** (written for a single relay; the relay list,
> direct only and the held queue are in `docs/design/optional-relay.md`; distributed deferred).

---

## 7. Key & Identity Backup

Anonymous + device-held means no recovery exists unless the user opts into a backup.
Backups are an **encrypted export** of the identity (and selected state). There are
three transfer mechanisms, each covering a different scenario.

> **Build plan:** **Lite (default)** vs **Full** backup modes, single-chat scoped backups,
> the per-chat backed-up flag, the peer "backed up this chat" signal, and Closed-on-logout
> for un-backed chats are specced in **§11**. A backup also carries the **onion identity**
> (`PersistedState::onion_identity`), so a file restore comes back on the same `.onion` and seals
> it; a backup from 0.1.15 or earlier carries arti's keystore files instead. From 0.1.16 to 0.1.28
> backups carried neither (`docs/advisories/2026-10-07-backups-lost-the-onion-address.md`).
> Every start also re-announces our address to each contact once, which repairs a stale one.

### 7a. Encrypted file export — user-held password
- The app produces an **encrypted backup file**. The encryption password is
  **randomly generated on the device** and **shown to the user exactly once** as a
  recovery code; the user must record it (it is their responsibility).
- The password is **never sent anywhere and never persisted** (not on disk, not in
  the keystore). It exists in RAM only while the password window is open and is
  **zeroized the moment that window closes**.
- Import on any install requires the user to re-enter the recorded password.

### 7b. Device-to-device transfer — no human-handled password _(planned)_

Not built yet: today a device moves by file backup (7a) or server backup (7c).

- Old device → new device over an **authenticated channel** (QR + PAKE). The backup
  key is handed directly between devices; nothing is transcribed by the user.
- **Requires the old device to still be working and present.** If the old device is
  lost or wiped, this path is unavailable — use 7c.

### 7c. Server-stored backup — opt-in, time-boxed
- Uploads the **encrypted backup blob** to the relay so it can be recovered on a
  **fresh device** after a wipe or phone change. The server holds an opaque,
  E2E-encrypted blob and **never receives the password** (no server-side keys).
- **Retention: default 24h, user-extendable up to 36h** at upload time. The exact
  expiry **timestamp** is shown, and the user must **acknowledge** that the backup is
  stored remotely and will be deleted at that time.
- **Coupling:** recovery on a fresh device requires the **user-held password from
  7a** — the server cannot decrypt and device-to-device is unavailable once the old
  device is gone. Therefore **enabling the server backup forces the 7a "shown once,
  record this" flow** and an explicit acknowledgment that **losing the password means
  losing the backup**. This is intentional and must be made loud in the UI.
- **Status (#9): done.** **Create:** `NightdropCore::create_server_backup` generates the one-time
  password, posts the opaque blob to the relay (24h default, clamped to 36h), and returns the
  exact expiry; the home-screen "Back up to server" menu shows the password once with the
  mandatory record-it + exact-expiry acknowledgment. **Restore:** `restore_server_backup_tor`
  bootstraps Tor, fetches the blob by its password-derived handle, and rebuilds the identity;
  the device comes back on a **new onion** (the relay is only reachable after bootstrap, so the
  keystore can't be pre-seeded), which the #11 startup announcement then propagates to contacts.
  Wired into onboarding as "Restore from server backup". The relay copy is drained on fetch; a
  wrong password derives a different handle and so touches nothing, and a restore that fails
  after the fetch (a damaged or newer-format blob) posts the copy back (self-audit 2026-10-17,
  R8-3). **The Night Drop relay caps every post at 24h** (`RelayLimits::max_ttl`), so the app asks
  for 24h and the 36h ceiling here applies only to a relay configured for it — offering more than
  the relay keeps would show the user a wrong expiry.
- **Which relay (0.2):** the **Night Drop relay**, and only while it is in the user's relay list
  (`relay_features().server_backup`): a fresh device restoring the backup knows no other relay to
  look on. Direct only has no server backup; the file export (7a) and device transfer (7b) are
  unaffected (`optional-relay.md` §6).

All backup files/blobs are encrypted at rest; the password is the only thing that can
open them, and only the user (7a) or the paired device (7b) ever holds it.

### 7d. App lock — the at-rest key behind a user secret

By default the 32-byte at-rest key lives in the OS keystore, so the app opens the history with no
user interaction. That is the right default (nothing to forget, nothing to lose) but it means
possession of an unlocked device is possession of the history. The **opt-in app lock** re-wraps
that key under `Argon2id(secret, salt)` — 64 MiB / t=3, well above the §7 backup parameters
because this secret is *user-chosen* — and stores `{salt, params, wrapped}` in `store-key.lock`
beside the state blob. Enabling a lock **deletes the keystore copy**; without that the lock would
be decoration. The sealed state format is unchanged, and there is no recovery path: the secret is
the only way in, by design.

The user picks **PIN or passphrase**, and the distinction is real, not cosmetic: a short PIN
defeats someone who picks up the unlocked phone, but ~20 bits cannot survive an attacker who
copies the lock file off the device, at any KDF cost. Only a passphrase covers that case. The UI
states this on each option rather than presenting them as equivalent conveniences.

Lock lifetime follows the existing background-delivery toggle, with no new setting: **off** → the
key is dropped on lock, so nothing can read the store until the next unlock; **on** → it stays
resident, because a foreground service that cannot decrypt cannot deliver. That trade is inherent
to receiving while locked (Signal makes the same one).

Design record, including how this constrains the planned duress wipe: `docs/design/app-lock.md`.

---

## 8. Threat Model (summary)

> **Assurance status.** This threat model states what the design *intends* to protect against. It
> has **not** been validated by an independent external security audit. The cryptographic
> primitives are audited libraries and the security-critical code is isolated and fuzzed, but the
> integration (pairing/PAKE, relay, at-rest storage, FFI) has not been independently reviewed — an
> external audit is a prerequisite before relying on these guarantees in adversarial settings. See
> `SECURITY.md` §Audit status.

**Protect against**
- Network observers / the relay operator reading message content → E2E + Tor.
- The relay correlating who-talks-to-whom → minimized metadata, per-pair daily handles polled
  in isolated fragments (`mailbox-handles.md`; linkable within a pair-day, and a static handle
  for peers on 0.1.25 or older), onion addressing, 24h cap.
- Stranger spam / unsolicited contact → QR pre-auth and short-code PAKE gating.
- Device theft (at rest) → encrypted local store, keys in OS keystore.
- MITM during pairing → PAKE for short codes; scanned bundle for QR.

**Explicitly out of scope (v1)**
- A fully compromised endpoint (malware with root) — cannot be defended in software.
- Global passive adversary defeating Tor itself.
- Recovery of history after device loss without an opt-in backup (§7). A user who
  never recorded the 7a password and lost their device cannot recover — by design.

### 8a. Metadata resistance — what leaks and what doesn't

Content secrecy is the easy part; metadata is where "private messengers" usually
fall down. This section is deliberately blunt about the residual leaks so users and
reviewers can judge the real guarantees rather than an implied absolute. Nothing
here weakens the §-level invariants — it states their limits.

**What is hidden**
- **Message content** — E2E Double Ratchet; only sender and receiver hold keys. No
  server ever sees plaintext or keys (invariant).
- **Real-world identity** — no phone number, email, or account; identity is a
  device-held keypair (invariant). Handles are opaque and unlinkable to a person.
- **Network path / IP** — all transport is Tor by default (invariant); the relay and
  the peer see a `.onion`, not an IP or location.
- **Frame sizes** — wire v2 pads every frame to a fixed size, so an on-path observer
  learns nothing from length (not message size, not "typing vs. media").
- **Control-plane authenticity** — `Closed`/`Ack`/`BackedUp`/`Verified`/`Screenshot`/`Captures`/`Approved` carry a
  ratchet-encrypted marker, so they can't be spoofed or replayed by the relay.
- **Onion reachability** — restricted discovery (#22) gates the onion descriptor to
  authorized contacts, so a stranger cannot even confirm a user's service is online.

**What the relay operator CAN still observe** (it only ever holds opaque, padded,
E2E blobs — but observation ≠ decryption):
- That **some** blob of the fixed padded size arrived for a given mailbox slot at
  time _T_, and that **someone** later polled/retrieved that slot. It cannot read it,
  size it meaningfully, or tie it to a real identity.
- **Liveness/timing** of a mailbox: rough activity patterns (when a slot receives or
  is drained). Cover traffic is **on by default for new identities** since 2026-10-18 (security
  settings start on; `docs/design/cover-traffic.md`); where it is off (turned off, or an install set
  up before then), timing is not obfuscated — an adversary who watches a slot sees the cadence
  of real events, just not their content.
- With **multi-relay fan-out** (#17), the same hash-dedup'd blob is posted to the
  recipient-chosen relay set at about the same time. This buys availability and
  censorship-resistance; the cost is that a **colluding set of those relays** could
  correlate the timing/size of one delivery across them — still never content or
  identity, and the set is chosen by the recipient, not imposed.

**Residual correlation risks** (honest limits, out of scope to fully defeat in v1)
- **Traffic-analysis / timing correlation.** An adversary positioned to watch both
  ends' relay traffic (or a global passive adversary against Tor) can attempt to
  correlate send/receive timing across a conversation. We add no latency, and the opt-in cover
  traffic blurs per-mailbox volume rather than end-to-end timing, so this is not defended — it is
  the classic limit of a low-latency anonymity network.
- **Rendezvous pairing.** The short-code mailbox (§5c) sees only ciphertext; the slot
  is a **non-secret** lookup key. A passive observer learns "two parties exchanged
  something under slot _N_ at time _T_," never the secret words, the identities, or
  the result. QR pairing avoids the rendezvous entirely.
- **Store-and-forward window.** Opt-in server storage / offline blobs sit at the relay
  for **up to 24h** (§6, §11), during which the relay knows a slot has pending data of
  the fixed size. Local-first delivery avoids the relay entirely when both peers are
  online.
- **Direct only trades relay metadata for presence (0.2).** With no relay between two people
  there is no relay to observe anything, but messages wait on the sender and are retried
  directly, so they arrive **the moment the recipient comes online**: a direct-only user's
  contacts learn when they are online, more precisely than a relay user's do
  (`optional-relay.md` §8). A message is also held until both are online at once, with no 24 h
  expiry. Launching the app does not by itself tell contacts anything (standing announcements go
  out on change only, §6).
- **Disappearing messages** are cooperative: they delete on both cooperating clients
  on schedule, but cannot claw back a copy from a peer that has been modified to
  retain it. This is a UX/hygiene feature, not an exfiltration defense.

**Deliberately avoided leaks**
- **Nothing in an attachment says where, when or on what it was made** (self-audit 2026-10-17).
  Photos are re-encoded to JPEG on the device (orientation applied first) and the core then keeps
  only the segments decoding needs, so EXIF (GPS, make, model, time), XMP, ICC and comments never
  leave it. Videos are cleaned in place by the core (`node/media_scrub.rs`): MP4/MOV/3GP `udta`,
  `meta` and top-level `uuid` boxes and any trailer after the last box become zeroed padding, and
  the header timestamps are zeroed; Matroska/WebM tags, attachments, title and date, and AVI's
  `INFO` and `IDIT`, likewise. Nothing moves, so picture and sound are bit for bit what was
  recorded. A video whose container cannot be walked is not sent. What the picture itself shows
  is the user's to judge.
- **Only plain JPEGs are drawn.** A received image or video preview reaches the app's decoders
  only as a Huffman-coded JPEG of sane size (`media_kind::displayable_image`), so a contact
  cannot aim GIF/WebP/BMP/HEIF decoder bugs at an open chat.
- **No third-party push.** Background delivery uses a local Android foreground service
  (#13), not FCM/APNs — so there is no push-provider metadata trail (who is notified,
  when) as there is in most mobile messengers. (iOS, which is hard to do without a
  push intermediary, is out of scope for v1.)
- **No analytics, crash reporters, or ad SDKs.** The dependency tree is audited to
  avoid anything that reaches a network/analytics endpoint — see `DEPENDENCIES.md`.

---

## 9. Donations

Published addresses, no custody, no tracking, no identity linkage. Surfaced in-app and on the
website, from `config/app_config.json`.

- **Monero** and **Zcash** (a shielded-only unified address — Sapling + Orchard, no transparent
  receiver) keep sender, receiver and amount private.
- **Bitcoin** is accepted only as a BIP352 **silent payment** address, for donors who hold no
  privacy coin. Each payment lands at a fresh output, so donations cannot be linked to each other or
  to the published address — but amounts and the donor's inputs are public. The site and app say
  so; a plain reused Bitcoin address was rejected because it publishes every donation on one list.
- Every address is checked against its spec before publishing (ZIP 316 / BIP352: checksum, network,
  receiver types, keys on curve), and the website carries them in static HTML, since Tor Browser's
  Safest level runs no JavaScript.

---

## 10. Website

A static features/marketing site that explains the app's strengths — privacy,
no-logs, P2P/Tor, local-first storage, anonymous identities — **without naming
competitors**. Hosts the donation addresses and download links.

Addresses/copy/links come from one source of truth, `config/app_config.json`, synced to
`app/assets/app_config.json` and `website/config.js` by `make config`.

### 10a. In-app update check — over Tor, to our own onion

Users who install from the onion site or from GitHub have **no update channel**: F-Droid and
Play users get told about a security fix, and everyone else does not. That is the gap this
closes, and it dictates the whole shape of the feature — it exists to carry security fixes, so
it must never become the thing that deanonymizes the user it is trying to protect.

**The path is Tor or nothing.** The app asks *our own* `.onion` for `/update.json`
(`core/src/update.rs`, `UPDATE_ONION`/`MANIFEST_PATH`) through
`Transport::onion_get`. The trait's default implementation returns `None`, and **`None` means
skip the check** — never fall back. There is no clearnet path to disable because there is no
clearnet path to begin with. Reaching a v3 onion authenticates the site by construction: the
address *is* the public key, so there is no CA in the trust path and nothing to spoof.

**When it asks** (`app/lib/src/core/update_schedule.dart`): at most once a day, so the request
is not a heartbeat that counts installs. The first check of a run waits for our onion service to
come up (at most 5 minutes), and a running app looks every hour whether a check is due — up to
0.1.27 it checked only at launch, so a desktop window left open for days never noticed a release.
A check the site did not answer is due again after 3 hours, not a day, and still not on every
launch. F-Droid installs skip it (F-Droid is their updater); "Check for updates" in the menu always
asks.

**The manifest is signed, and only what is signed is trusted.** Reaching our onion proves we
reached our server, not that the server is honest: a compromised site host could serve a
malicious AppImage or installer with a matching hash, and the hash came from the same place.
Android was saved by the OS signature check; desktop had nothing else (self-audit 2026-10-13).
So `update.json` carries `signed: {payload, sig}` — an Ed25519 signature, with the domain string
`nightdrop/update/v1\n`, over the exact manifest bytes — and the app reads **only** the signed
payload, against `UPDATE_PUBKEY` baked into it (`update::parse_manifest`, used by both the check
and the download). The same fields also sit in the clear beside it for apps from before signing,
which ignore `signed`. Unsigned or badly signed reads as "no answer". The private key signs at
publish time only (`nightdrop-relay sign-update`), so it need not live on the web host; it does
not stop a replayed *older* signed manifest, which can only hide an update, never offer a build.
**The signing key can be rotated** (`core/src/keyroll.rs`): each app also carries a *recovery* key,
kept offline and used for nothing but signing "the signing key is now K, sequence n". A manifest may
carry that statement; the app adopts the named key, remembers it in its sealed state, and refuses
every older key from then on — so a leaked key is cut off, and a lost one replaced, without a
release. The relay list (`directory.rs`) works the same way with its own pair.

**The manifest cannot drift from what is served.** `scripts/gen-update-manifest.sh` (run by
`make update-manifest` at publish time, deliberately *not* by `make config` — `MAINTENANCE.md` §12)
takes the version from `app/pubspec.yaml` and each APK's SHA-256 from the file
actually sitting in `website/applications/android/`. An APK that is not present is simply
omitted, which the app reads as "a newer version exists, but there is no download to offer" —
tell the user something, promise nothing.

**It must be this device's per-ABI build, never the universal one.** The per-ABI APKs are
numbered `base*10 + abi` (4141/4142/4143 for base 414) and the universal APK takes slot 4 (4144).
Through 0.1.17 the universal APK sat on the bare base (e.g. 403), so offering it to anyone on a
per-ABI install was a *downgrade by versionCode* that Android refused — after the whole download,
with no way for the app to learn why. Slot 4 fixed the ordering; the app still offers the per-ABI
build, which is smaller and is what F-Droid users already run. F-Droid ships per-ABI, so that is most users. `update::native_abi` picks from
the architecture the core was compiled for, which is by definition the ABI Android chose at
install time; the Dart side is not consulted because it cannot know better.

**On desktop it is the desktop build, from its own section.** The manifest has `linux` and
`windows` sections beside `android`, each keyed by CPU architecture (`"x86_64"`), holding the
AppImage and the Windows installer; `update::native_build` picks the section from the OS the core
was compiled for. They are separate sections, not more keys in `android`, because `"x86_64"` is
already an Android ABI there: until 0.1.27 a PC looked itself up in `android`, found the Android
x86_64 APK under exactly that key, and Linux users were handed an `.apk` (left in
`~/.local/share`). A desktop whose section is missing (any manifest from before 0.1.27) gets no
download rather than the APK. `scripts/gen-update-manifest.sh` adds a desktop entry only when the
version embedded in the file (`libapp.so` inside the AppImage, the installer's PE version
resource) is the release being announced: `deploy-website.sh` copies those files in without a
version check, and a stale one under the new number is the forever-prompt described above. The
verified file goes to the user's Downloads folder (`PublicDownloads.toDownloadsFolder`), named
with its version; the AppImage is marked executable so it can be started from the file manager.
Nothing runs it.

**Downloads are verified before they land.** `update::download` fetches that build,
hashes it, and writes to the destination **only** on a match. A file that exists is a file the
user may be one tap from installing, so a partial or mismatched download must never reach that
path. A mismatch is a hard error, not a retry: we asked an authenticated onion for a file it
told us the hash of.

**AppImage managers are a separate, clearnet path — outside the app.** From 0.1.30 the AppImage
embeds update information (`gh-releases-zsync|…|latest|…zsync`, `scripts/build-appimage.sh`) and
each GitHub release carries the matching `.zsync`, so AppImageUpdate, Gear Lever or AppImageLauncher
can update it. Those tools ask GitHub directly, not through Tor — the same server, by the same route,
as downloading the AppImage from GitHub in the first place — and only when the user asks: Gear
Lever's startup check is opt-in (`fetch-updates-in-background`, default off). The app itself never
reads that information or contacts GitHub; its own check above stays Tor-only.

**The app never installs.** Android verifies signatures itself and refuses to replace Night Drop
with anything not signed by our release key, so the worst a compromised site achieves is a
wasted download — not a swapped app. Adding an in-app installer would mean
`REQUEST_INSTALL_PACKAGES` on a privacy tool for a small delta; declined for now, and recorded
here so it is not re-litigated: F-Droid surfaces that permission to users as "install other apps",
reviewers of a privacy messenger will ask about it, and it needs a `FileProvider` for the
`content://` URI on top. Android still shows its own install prompt and still refuses anything not
signed by our release key, so the security delta is genuinely small — the cost is a visible
permission. Revisit only if users ask for it.

**It lands where the user can find it, without a permission.** Since the app does not install,
the file has to be reachable by hand — so the verified build is published to the **public
Downloads folder** via `MediaStore.Downloads` (`Downloads.kt`, `PublicDownloads`), which on API
29+ costs no permission at all. `getExternalStorageDirectory()` is *not* the cheap answer it
looks like: it returns a path under `/Android/data/`, which the system Files app and SAF-based
file managers have refused to navigate since Android 11, so a build written there is no more
findable than an app-private one. It remains only as the pre-API-29 fallback, where that
lockdown does not exist and the public folder *would* cost `WRITE_EXTERNAL_STORAGE` — a
permission the manifest deliberately strips.

The download is staged app-privately and only published after the hash matches, so the ordering
invariant holds end to end: **nothing the user can see is unverified.** The MediaStore copy runs
with `IS_PENDING` set for the same reason, and a failed copy deletes its row rather than leaving
a truncated entry. If no route works the file stays where it is and the user is told that path —
a verified build is never discarded over a publishing problem.

**Streamed, not buffered.** `Transport::onion_get_to_file` writes the build to disk as it
arrives, so resident memory stays at one 16 KiB buffer instead of the whole ~45MB — which
mattered because those minutes are exactly when the app is backgrounded and the low-memory killer
is picking a victim. The bytes go to a `<dest>.part` sibling, are hashed by reading the file back,
and are `rename`d into place only on a match; rename within a filesystem is atomic, so no partial
build is ever visible under the final name, and every failure path deletes the scratch file rather
than leaving tens of megabytes behind. Streaming means the response head must be parsed
incrementally rather than split out of one buffer — `update::ResponseHead` does that, and lives in
`update` rather than the transport so the chunk-boundary cases (including a `\r\n\r\n` straddling
two reads) are testable without a live circuit.

**Bounds and lock discipline.** The manifest read is capped at `MAX_MANIFEST_BYTES` (8 KiB) so a
routine background fetch can never OOM the app; the build download has its own, much larger cap
(`MAX_DOWNLOAD_BYTES`) via `onion_get_capped`, kept separate precisely so one cap large enough
for an APK does not silently unbound the every-24h fetch. Timeouts are generous, not tight
(§6: measured onion connect latency ranged 3.4s–56.8s on a healthy network) — a tight cap does
not fail faster in any useful sense, it just turns a slow circuit into "no update exists", which
is the one answer this must never give wrongly. All of it runs off the core lock via
`Node::transport_handle`.

**A failed check says so.** Reporting "up to date" when the site did not answer is a confident
lie on the one screen where the user deliberately asked, and it hides exactly the security fix
the feature exists to surface. `checkForUpdateNow()` returns whether the site answered, and the
UI distinguishes the two.

**One download at a time, and the UI shows it wherever it was started from.** `downloadUpdate` is
single-flight: a second call joins the running one. The banner and the "Update app" menu item are
two entry points to a single operation, so neither may hold that state itself — found on hardware
when a user started a download from the menu and then tapped the banner to *watch* it, which
started a second concurrent transfer. Both streamed to the same scratch file, and when the first
verified and renamed it into place the second, whose file descriptor survives a rename, carried on
writing into the **published** file: bytes landed after verification, defeating the guarantee the
hash exists to give. It produced a correct APK only because both streams carried identical
content. Scratch names are now unique per attempt as well, so even a bypassed guard costs a wasted
download rather than a corrupt one.

Progress reaches the UI as an `update_progress` `AppEvent` carrying bytes-so-far and the server's
claimed `Content-Length`. The Dart side routes it **away** from its roster/history refresh, which
reloads every changed chat and would otherwise run several times a second for the length of a
download. The log gets the same numbers on a slower cadence.

**A download holds the process at foreground priority** for its whole duration
(`BackgroundDelivery.holdDuring`), because a multi-minute Tor transfer is otherwise fair game for
Doze and App Standby to freeze partway through. Two details are load-bearing: the hold ignores the
background-delivery opt-in, since declining passive message delivery is not declining to finish a
download the user just started; and it is taken while the app is still foreground from the tap,
because Android 12+ refuses to start a foreground service once the app has left. It is
best-effort — if the service cannot start, the download still runs. Verified on a Galaxy S25
under forced Doze (screen off, unplugged, `deviceidle force-idle`): a 45MB build completed in
2m48s with no attempt by the system to freeze the process, against attempts every ~6s while
backgrounded without the hold.

**An interrupted download resumes.** The scratch file is keyed by the **expected hash**
(`<dest>.<sha16>.part`), which answers the question a partial otherwise raises — how long is it
trustworthy? Indefinitely, because a partial for any other build lands in a different slot and is
swept, and the final SHA-256 over the assembled file is what decides acceptability regardless. A
failed transfer therefore keeps its bytes and the next attempt sends `Range: bytes=N-`; a server
that ignores the range replies 200, and the implementation must then discard what was on disk
rather than append to it, since half a build followed by a whole one is not a build. A hash
mismatch deletes the partial too — resuming into the same bad result forever is worse than
starting over. The Range header is used only for builds, never for the manifest, whose request
must stay byte-identical for every install.

---

## 11. Relay store-and-forward & backup evolution — implementation plan

Status: **built** — the phases in §11.7 are done, and later work extended it (multi-relay fan-out
and the signed directory in §6, rotating mailbox handles in §11.2). It was written for one relay
that every install used; from 0.2 the relay is optional, each user keeps a list of up to 4, and
an empty list is direct only (`docs/design/optional-relay.md`, which wins where they differ). Kept as the record of the
decisions. Distributed/federated relays and erasure-coded blob splitting remain **explicitly
deferred**. Brute-force of E2E content is **not a threat** and is
**not** a design driver (X25519 + AES-256/ChaCha20 are not brute-forceable); the rationale for
short retention is **metadata minimization, exposure window, and user control**, not "anti
brute force."

### 11.1 Locked decisions
- **Time-bomb (24h):** always on the **relay queue** (undelivered blob older than 24h → reaped).
  On the **device**, auto-deletion applies **only to messages from while opt-in server storage
  was on** (§11.4), **never** to normal local-first history.
- **Delivery state via ack** (not a mailbox-gone guess): `queued → delivered | expired | recalled`.
- **Backup modes:** **Lite (default)** and **Full**.
  - **Lite** = identity + onion key + contacts (`.onion` + names) + **session pickles**. **No**
    message history, **no** media. Restore is seamless (same onion, chats resume); a leaked Lite
    backup reveals only identity + contact graph (unavoidable for any restorable backup), and
    forward secrecy means session pickles can't decrypt **past** messages.
  - **Full** = Lite + message history + media (the current §11-pre behavior).
- **Single-chat backup:** a backup file may be **scoped to one chat** (still identity-owned).
  Restore phase 1 = standard *replace* restore; **import-into-existing-identity (merge)** is a
  later phase.
- **Backed-up flag** per chat: set when a chat is included in any backup (whole or single).
- **Closed-on-logout:** on identity deletion, chats **without** the backed-up flag send a
  `Closed` signal to the peer (via the relay, since the onion is about to die); backed-up chats
  stay silent (the user may restore them).
- **Backup transparency signal:** when a chat is backed up, signal the peer ("🗄️ backed up this
  chat") — text reflects scope (Lite "no message content" vs Full "messages included").
- **Receiving after restore:** a message into an existing (restored) authorized chat shows in
  the list + notification with **no accept prompt** (already authorized) and **does not
  auto-open** the chat.

### 11.2 Relay protocol (single relay, over Tor)
The relay is a **standalone binary** (the `relay/` crate) that **embeds arti and publishes its
own `.onion`** with its **own keystore, separate from any chat identity** (not linkable). Because
it is an onion service it is reachable **from any network — LTE, NAT, café Wi-Fi — with no LAN,
port-forwarding, or public IP** (Tor solves reachability; the old LAN/TCP pain is gone). Clients
dial it **through their own Tor client** (`RelayClient` must dial via the Tor client, not plain
TCP). Dev: run it on the dev box with a **persisted state dir so its `.onion` is stable** across
restarts; its address is baked into each build with `--dart-define=NIGHTDROP_RELAY=…` (from
`relay-state/onion` in the install scripts, from `fdroid/app.nightdrop.yml` in the F-Droid and
Windows builds; desktop also reads it from the environment). Ships externally unchanged (any host;
same onion via its state dir).

All payloads are opaque E2E blobs; the relay learns no keys, no plaintext, no identity. Mailbox
handle = a derived key both peers can compute, never the identity/onion
(`docs/design/mailbox-handles.md`). **v2** (`node::mailbox`, from 0.1.26): HKDF over a per-pair
secret, the recipient's key and the UTC day — different per sender and per day, so a relay cannot
link two senders' deposits for one person or one day's to the next; it can still link one pair's
deposits within a day. From 0.2 a new pair gets its secret from a seed in the joiner's `Hello`
(direct only, E2E); a pair from 0.1.x agreed it in-band (`Frame::MailboxKey`). A side posts to a
pair only once the peer has proven it holds the secret, and **a pair without one has no relay
route**: its frames go directly or wait. Readers poll d-1/d/d+1 of every pair plus their own cover
handle, in fragments fixed for the epoch, each on its own Tor isolation group, padded with dummy
handles (§5c); the 50-contact cap bounds that work (§8). The static **v1** handle of 0.1.x (a hash
of the recipient's identity key, linkable for the life of the identity) is neither posted nor
polled from 0.2 (`mailbox-handles.md` §10). Every queued frame is additionally
**sealed** (ChaCha20-Poly1305 under a key derived from the recipient's identity key) before
posting — wire frames carry routing metadata (sender identity keys; the sender's onion in
`Hello`) that is fine peer-to-peer but must not sit readable on the relay. Only the recipient
(or a party who already knows their identity key, i.e. their contacts) can even parse an
envelope; message content inside remains Double-Ratchet E2E as always.

`take_many(handles)` drains one polling fragment (at most 64 handles) in one round-trip; a relay
that predates it answers "bad request" and the client falls back to one `take` per handle. The
handles in it already share a circuit, so batching tells the relay nothing the circuit did not.

A draining reply (`take`, `take_many`, `fetch`) carries at most `TAKE_BUDGET_BYTES` (32 MiB) of
blobs, oldest first, plus always its first blob; the rest stays queued for the next poll (0.2).
That bound is what lets a client cap the reply line it reads (one budget plus one maximum blob,
base64): a take is destructive, so a client that refused a long but genuine reply would lose the
mail in it, and before the budget a reply was bounded only by the relay's whole store.

The relay enforces **resource limits** (`RelayLimits`): a max blob size, per-mailbox depth and
byte caps, and a global byte ceiling — all **reject-new**, so a flooder can neither OOM the
in-memory store nor evict a victim's queued mail (the poster gets an error; their direct P2P
path is unaffected). Requested TTLs are **clamped** server-side to the 24h cap, keeping the
§6 promise even against a hostile client. Rejections are visible in the dev flow-log.

Each request and response is one JSON line wrapped in a versioned envelope —
`{"v":1,"req":<request>}` / `{"v":1,"resp":<response>}` (`RELAY_VERSION`). A client and relay on
mismatched versions reject each other with a clear error instead of misparsing; the relay
protocol versions **independently** of the peer-to-peer `WIRE_VERSION` (§6). Bump it on any
breaking change to the request/response shape.

Operations (idempotent, authenticated only by capability tokens, never identity):
- `post(handle, blob, ttl≤24h) -> msg_id, delete_token` — enqueue a blob. Returns a per-message
  `delete_token` (random secret) the **poster** keeps for recall.
- `peek(handle) -> count` — **content-free**; returns only how many blobs wait. Used by the
  background/low-data check. (No blob bytes, minimal data.)
- `fetch(handle) -> [(msg_id, blob)]` — pull queued blobs (receiver). Relay marks them for
  delete-on-fetch (or deletes after ack — see below).
- `recall(handle, msg_id, delete_token)` — sender deletes a **still-queued** (unfetched) blob.
  Only whoever holds `delete_token` can delete → no identity, no DoS.
- `reaper` — background loop on the relay deletes any blob with `age > ttl`.

### 11.3 Delivery + notification state machine (client)
- **Send while peer offline / server-storage on:** `post()` → mark message **queued**; show the
  sender badge "Queued on relay (delivers when they're online; expires in 24h)."
- **Receiver online / app-open / background `peek` says count>0:** `fetch()` → decrypt locally →
  insert into chat → **local generic notification** ("New message" — no content leaves the
  device) → send a **silent delivery `ack`** back (E2E control frame, itself store-and-forwarded;
  acks raise no notification and are never acked).
- **Send while peer reachable:** the direct dial succeeds → mark message **sent**, badge "Not
  confirmed yet" (a clock, never a tick). This is *not* delivery: the dial proves their onion
  service answered, not that their app processed the frame.
- **Sender gets a per-message receipt (`Frame::Delivered`):** badge `sent|queued → delivered`, for
  **that message id only**. This is the *only* transition into `delivered`.
- **No receipt within `RECEIPT_TIMEOUT` (30 s):** the sender re-seals the message under the **same
  id** and queues it on the relay → badge `sent → queued`, and the ordinary relay lifecycle takes
  over. Once per message. A peer that already has it discards the copy as a duplicate **and
  receipts it**, which is what settles the sender; a peer too old to send receipts never confirms,
  so each of its messages costs one relay copy and shows twice on their screen — the safe direction
  to be wrong in.
- **The receipt itself travels over a fresh connection** (`Transport::send_fresh`) — the first one
  to each peer in a batch; later ones reuse what it opened. Nothing confirms a receipt, so one
  written into a stream kept open from earlier traffic whose other end had gone was lost with no
  error: `send` returned `Ok`, the relay fallback never ran, and the sender's message stayed
  `queued` for good (a Windows ↔ phone test, 2026-09-30). A fresh dial to a vanished peer fails and
  the receipt goes to the relay. Burn-view receipts (`Frame::Viewed`) do the same. The cost is one
  stream setup per peer per batch, paid after the messages are surfaced, never under the core lock.
- **A receipt that fails every route is retried** (`node::ReceiptRetries`, in the poller), after
  1 min and then doubling up to every 15 min, for up to the relay's 24 h. The sender never re-sends
  a `queued` message, so the receipt is the only thing that settles it: dropped, the message stayed
  "Held for delivery" and after 24 h read "Not delivered (expired)" although it had arrived (seen
  2026-11-02, when a phone's Tor client could reach neither the peer nor the relay for minutes).
  The sealed bytes go again unchanged; a copy that did land the first time fails to decrypt as a
  replay and is skipped. Kept in memory only, so an app restart loses the pending ones. At most
  four retries a tick, and nothing more that tick after one fails, new receipts included (those are
  kept untried and due at once): each failure waits out the dial and relay timeouts on the poller's
  thread, so a run of them would hold up inbound mail. One for
  a chat the user deleted is dropped: retrying would tell that person, for up to a day, that the
  app is online.
- **Sender gets `Ack`:** nothing. See below.

**Only a named receipt confirms a message (2026-08-02, revised on review).** `sent` used to be
terminal and drew no badge, so a message that was merely dialled looked exactly like one that had
arrived — and on a device, one was lost when the core was torn down with the frame still buffered,
while the *next* message arrived normally. Olm decrypts out of order and a gap does not block later
messages, so a later frame is no evidence about an earlier one.

Naming the message in the receipt was necessary but not sufficient: **three** other signals were
still promoting messages to `delivered` on the strength of "the peer is alive" — a direct dial
succeeding, a message arriving from them, and their relay `Ack`. Each could mark a message the peer
had dropped or never collected. All three are gone; `Frame::Delivered` is the sole confirmation.
`Ack` (mailbox-drained, no id) is still **sent**, because a peer on an older build understands only
that, and still **received** as proof of life — but it confirms nothing.

An unconfirmed message is never simply abandoned, either: that is what the relay fallback above is
for. The end state of a message is always one the sender can trust — `delivered` (receipted),
`queued`/`expired` (the relay's own lifecycle), or visibly unconfirmed.

**Receipts are built after decryption, by the handler that accepted the frame** — not from the frame
beforehand. Only `Frame::Message` carries its id in the clear; an attachment's lives inside the
envelope, which is why media had nothing to confirm it. An attachment is receipted by its
`transfer_id` (the id both sides already share, tagged `t:` so it cannot be mistaken for a text
`msg_id`); putting a `msg_id` into the media envelope instead would corrupt every attachment for
peers on older builds, since the payload is trailing data after three length-prefixed fields.
Edits and unsends still carry no receipt — they have no badge of their own.

**A message can arrive twice.** With server storage on, every message is sent directly *and* copied
to the relay, so both reach the receiver; a relay fallback resend is a second copy by construction.
Two layers handle it: identical frames are recognised by hash across **both** intake paths (a replay
of a spent Olm message key cannot decrypt, so this must happen before the ratchet sees it), and a
re-sealed resend — different bytes, same id — is caught by id at the point of acceptance and
receipted without being shown. Frame-hash dedup applies only to user-content frames: several control
frames carry no per-instance ciphertext, so a legitimate repeat is byte-identical (`Approved` on a
re-pair is the one that bites). And a frame that will not process never aborts a relay drain — those
blobs are already destructively taken, so failing the batch loses the rest for good. The same holds
for the direct path: until 0.1.29 one bad direct frame aborted the poll tick before it applied the
relay harvest it was holding, which lost that harvest.
- **24h passes, never collected:** badge `queued → expired` ("not delivered").
- **Sender recall:** `recall()` while unfetched → blob gone, receiver never notified; badge
  `queued → recalled` ("unsent"); the "stored on relay" indicator disappears on the sender.
- The "stored on relay / queued" indicator also disappears once **delivered** or **expired**.

### 11.4 Time-bomb (ephemeral chats, device side)
- Only for messages sent or received while **opt-in server storage** was on (a shared setting,
  persistent warning shown on both sides). A client loop checks each such message's age; `age >
  24h` → destroy on the device. The relay reaper independently destroys the server copy.
  **Forward-only and per message** (decided 2026-10-12, `Chat::storage_timeline`, read by
  `storage_on_at`): history from before storage was switched on and messages after it was
  switched off are **untouched**, and what was sent while it was on still expires after it is
  switched off. System notices are exempt. A state from before 0.2, which kept no record of when
  storage was switched on, counts it as on from the load, so the upgrade deletes nothing.
- Honest limits to document in UI: cannot force-delete the **peer's** device copy, and a hostile
  relay could retain a blob — but it is undecryptable ciphertext, and once the **honest** network
  expires it, an honest fetch can't recover it.
- **User-set disappearing timer** (shipped, #10): an independent per-chat timer
  (`disappearing_secs`, 0 = off) that does **not** require server storage. It is a **shared**
  setting — changing it sends an E2E `Disappearing` frame so both devices mirror the value and a
  notice records the change. **Forward-only** (decided 2026-10-11): each message expires by the timer
  in effect when it was sent or received (`Chat::disappearing_timeline`, the dated list of changes,
  read by `timer_at`), so turning a timer on never deletes the history before it, and turning it off
  still expires what was sent while it was on. The notices themselves are never swept by it. It
  used to apply to the whole chat: setting 1 hour deleted everything older on both devices, notices
  included, which let either person wipe the other's copy and left no trace why (seen on devices,
  2026-10-11). A state saved before the timeline gets one entry from the beginning, so a chat that
  already had a timer keeps expiring its existing messages. `sweep_time` applies both, each per
  message. Same honest limits apply (age is measured from
  send/receipt).

### 11.5 Backup content matrix
| Item | Lite (default) | Full | Single-chat (Lite/Full) |
|---|---|---|---|
| Identity key | ✓ | ✓ | ✓ |
| Onion identity (the `.onion`) | ✓ | ✓ | ✗ (a merge keeps the live address) |
| Contacts (`.onion` + names) | all | all | the one chat |
| Session pickles | ✓ | ✓ | ✓ (that chat) |
| Message history | ✗ | ✓ | per mode |
| Media bytes | ✗ | ✓ | per mode |

**Lite/Full — implemented** (#7): `Node::backup_with_mode(password, full)` filters what
`export()` includes — Full bundles media; Lite clears each chat's `history` and skips media
(both carry the onion identity). Exposed via the `full` flag on `create_backup` /
`create_server_backup`, offered as a Lite/Full choice in the backup menu.

**Single-chat scoped backup — implemented** (#8): `Node::backup_chat(contact_id, password,
full)` seals a blob carrying **only** that conversation (its `collect_media_for` attachments
when Full); `Node::merge_from_backup(blob, password)` folds it into the **live** identity —
inserting a chat we lack, or, for one we already have, appending only history messages we're
missing (deduped by `msg_id`; the live session is never rewound) and sealing any carried media
into the store. A merge refuses a blob from a different identity (its sessions belong to that
account, and the contact never paired with ours), and a new chat counts against the contact cap
(§8) like a pairing does; an inserted chat's client key goes straight into the in-memory keystore.
Exposed as `create_chat_backup` / `merge_backup`; UI in the chat overflow and
the home backup menu. The per-chat backed-up flag + logout/transparency signals (§11.6) are the
rest of #7.

### 11.6 Logout & the "abandoned chat" signal
On identity deletion: for each chat **without** the backed-up flag, `post()` a `Closed` to the
peer's mailbox (relay) before wiping; backed-up chats are left silent. This is why a peer who
messages a **backed-up-then-deleted** identity gets queued (and delivered on restore within 24h),
whereas an **un-backed** chat's peer is told it's deleted.

**Implemented** (#7): `Contact.backed_up` / `Contact.peer_backed_up` (persisted, `#[serde(default)]`).
`Node::mark_backed_up(ids, full)` — called after every `create_backup` / `create_chat_backup` /
`create_server_backup` — sets `backed_up` on the covered chats and, for a **Full** backup only
(Lite copies no messages), sends each peer a `Frame::BackedUp` transparency signal. The receiver
sets `peer_backed_up` and shows a persistent in-chat banner (mirroring the server-storage
warning) that their messages may persist in the sender's backup. `Node::logout` (surfaced as
`NightdropCore::logout`, called by the app **before** it wipes local files) posts `Closed` to every
un-backed, non-closed chat's peer and clears all chats; backed-up chats stay silent so the peer's
mail queues on the relay until we restore within its 24h window.

### 11.7 Build phases (do in order; each shippable)
1. **Relay store-and-forward** wired into the Tor build: `RelayClient` dials the relay onion via
   the Tor client; `post/peek/fetch/recall` + reaper; queued/delivered/expired badge via ack;
   fetch-on-open + background `peek` → notification; device time-bomb for ephemeral chats only.
   **Done** (drain uses `take` rather than `peek`+`fetch`; fetch-on-open = immediate relay poll on
   launch/foreground; expired badge + ephemeral time-bomb run in `Node::sweep_time` on the relay
   cadence, driven by per-message timestamps).
2. **Sender recall** — **superseded by message *editing*** (shipped): a sent text can be edited
   within **15 minutes**, or at any age while still **queued** (the relay blob is `recall`ed via
   its `delete_token` and the new text posted in its place, so the peer never sees the draft).
   Delivered edits go as an E2E `Edit` frame naming the message's random `msg_id`; both sides
   show an **"edited"** tag. **Unsend ("delete for both")** — shipped — reuses this exactly: a
   queued message is `recall`ed to nothing (the peer never receives it); a delivered one gets an
   E2E `Unsend` frame, and both sides replace it with a `kind == "deleted"` tombstone. The quiet
   path needs **every** copy recalled, and a message that was first handed straight to the peer
   (queued only because no receipt came in time, `sweep_unconfirmed`) is never fully recalled: the
   direct copy may still land from a connection the peer has not read yet, e.g. an app the OS
   froze (`QueuedReceipt::handed_directly`). It is edited or unsent with the E2E frame. Found on
   two Linux test devices with one frozen, 2026-10-11: the peer had shown the draft and the
   unsent message (`edit_and_unsend_of_a_message_also_handed_directly_…` in `node/tests_a.rs`).
3. **Backup modes** (Lite default / Full) + **backed-up flag** + **Closed-on-logout for un-backed
   chats** + **backup transparency signal** to peers.
4. **Single-chat scoped backup**, then **import-into-existing-identity (merge)** restore.
5. Also shipped from the locked decisions: the **server-storage toggle is mirrored to the peer**
   (E2E `Storage` frame) so both parties see the persistent warning (§6 invariant).

### 11.8 Notifications scope (v1)
**Wake-from-killed is dropped** (it needs APNs/FCM device tokens → an anonymity leak, rejected).
- App **alive** (foreground or backgrounded-but-running): background `peek` finds queued → local
  notification.
- App **killed**: no notification until reopened; **fetch-on-open** then delivers the queue.
- **Cadence follows visibility, notifications follow focus** (`app.dart`). On screen, focused
  (`resumed`) or not (`inactive`: a desktop window behind another app, Android's notification
  shade), the relay is checked every 15 s; hidden or paused, every 5 minutes. A new message raises
  a notification whenever the app is not focused. `inactive` used to count as background, so a
  desktop window in plain view checked every 5 minutes and a contact's change took that long to
  show (2026-11-14, a Nearby "off" seen 5½ minutes late).
- Deferred option (not v1): an **Android foreground service** keeps the `peek` alive in the
  background **without** any push provider (peek is over Tor) — reliable background notifications
  at the cost of a persistent notification. iOS cannot, by design.

**Implemented** (#13): opt-in, `core/background_delivery.dart` over `flutter_foreground_task`. The
service keeps the app **process** at foreground priority (a persistent notification) so the
already-running main-isolate poller keeps doing its Tor `peek` + local notifications — the service
task itself does nothing (`ForegroundTaskEventAction.nothing()`), so there is **no second Tor
core** and no push provider. Started/stopped from the app lifecycle (`app.dart`), toggled by a
"Background delivery…" home-menu switch (prompts for the Android-13+ notification permission), and
stopped on logout. The service is `specialUse` (a `dataSync` one is capped at six hours a day on
Android 15 — see the manifest).

**Swiping the app away keeps delivering** (0.1.24). Two things used to stop it: the service was
`stopWithTask="true"`, and the Flutter engine — which runs the poller and posts the notifications —
belonged to the activity and died with it. Now the service is `stopWithTask="false"` (manifest *and*
plugin option: with the manifest flag set, Android stops the service itself and never asks the
plugin), and `MainActivity` caches one engine per process, destroying it with the screen only when
background delivery is off. Reopening reattaches to the running engine rather than building a
second core. If Android kills the process anyway, the plugin's restart alarm brings back only the
service; it then stops itself (`TaskStarter.system`) instead of showing "Watching for messages"
over nothing. Verified on an S25 (2026-09-26): task removed, service and process alive a minute
later, a message sent from the desktop notified.

**After a reboot or an app update, delivery comes back by itself** (0.2), as it does in SimpleX;
Signal, Molly and Session also restart on boot, through their push or polling services. Both end the
process. `autoRunOnBoot`/`autoRunOnMyPackageReplaced` stay off, because they restart only the
service, not the engine that runs the core, which is the "watching over nothing" case the service
refuses; the plugin's boot receiver is removed from the manifest. Instead `BootReceiver.kt` answers
`BOOT_COMPLETED` and `MY_PACKAGE_REPLACED`, only while background delivery is on (read from a copy of
the setting `MainActivity` writes on every `setKeepAlive`, since no Dart runs before it decides).
It creates the same cached engine `MainActivity` attaches to and runs `main` with `--boot`.
`BootDelivery` then starts the foreground service first, while Android still allows a
background start after boot, and then the core. When the user later opens the app, the screen
attaches to that engine, and `startOnce` keeps the UI from starting a core that is already running.
With an app lock set, the key is not in memory after a restart, so the core cannot open. Like
Briar, whose database needs a password, it then posts a reminder notification ("Night Drop is
locked") and ends the process instead of running a service that can receive nothing. The first
update *to* this version is the one gap: the copy of the setting is written only once a build that
has it has run. Verified on a Galaxy S25 (2026-10-08): after a real reboot the process was started
"for broadcast BootReceiver" right after the first unlock, and a message sent meanwhile notified
without the app being opened. It took a while: for about the first 15 minutes after boot Android's
Doze firewall blocked the app's network (`dumpsys netpolicy`: `blocked=DOZE|APP_BACKGROUND`) until a
rule change lifted it, so delivery after a reboot can lag that long. That was with the app's battery
setting on "Optimized". Set to "Unrestricted" (the user battery allowlist), the same test (2026-10-09)
had no block at all (`allowed=…POWER_SAVE_ALLOWLIST`): Tor up 2 minutes after unlock, the waiting
message taken from the relay at 4 minutes and notified. So the delay is the battery setting, which the
user controls; `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS` would only let the app show the system dialog
for it. Android also delivers `BOOT_COMPLETED` to an app leaving the stopped state as it starts,
i.e. right after a force-stop when the user opens it; the receiver stands aside when its process is
in the foreground, because the activity then starts the engine itself.

**Desktop: close to the tray** (0.2, Linux and Windows). Closing the window used to end the process.
"Keep running when closed…" in the menu (`desktop/desktop_shell.dart`) hides the window in the tray
instead, and "Start when you log in" adds an XDG autostart entry (Linux, pointing at the AppImage
file itself) or a per-user `Run` key (Windows), starting into the tray with `--hidden`. Each runner
owns its window and takes `app.nightdrop/window` calls (close-to-tray, show, hide, quit). On Windows
the tray icon is `Shell_NotifyIcon` with an Open/Quit menu, and the runner quits for real on
`WM_ENDSESSION`, so an installer's Restart Manager can close it. On Linux it is a
StatusNotifierItem spoken over D-Bus from Dart (`linux_tray.dart`), with the icon sent as pixels.
Tray plugins link `libayatana-appindicator3`, which many systems lack, and a missing library would
stop the AppImage from starting at all (§11.7 of MAINTENANCE.md). Close-to-tray is offered only
where a tray exists: Windows, and Linux sessions with a StatusNotifierItem host. Stock GNOME has
none, and a hidden window with no icon would look like the app had vanished. Launching the app
again also brings the window back: Linux was already single-instance, and Windows now is too,
through a named mutex, so a second launch hands over to the first instead of starting a second
core on the same Tor state. Windows notifications (toasts) were never initialised before this;
now they are, and a click on one opens the window. While the app runs in the tray, the app lock
leaves the key in memory, as with Android background delivery.

**What background delivery costs** (measured on a Galaxy S25 overnight on mobile data; method and
every run in `docs/background-traffic.md`). With 0.1.28: **~30 mAh/h** for Night Drop, of which
~17 is the wake lock and ~12.5 the mobile radio, and ~0.8 MB/h up, ~1.0 MB/h down. Three findings
set that figure:

- **arti's onion-service publisher reuploaded more the longer it ran.** `tor-hsservice` kept its
  reupload timers in a `BinaryHeap` and never dropped an earlier timer for the same time period, so
  every extra upload round (an intro-point change, a network change, a failed round) became a
  repeating one: 1-4 timer firings an hour after a start, 30+ after a day, and 200-270 HSDir
  uploads an hour. We ship a patched crate (`third_party/tor-hsservice/NIGHTDROP-PATCH.md`, one
  timer per period) since 0.1.27; it cut timer firings to 0.3/h, upload traffic by 72% and Night
  Drop's battery use by 41%. Reported upstream (anonymous ticket, 2026-10-03). Until a fixed arti
  ships, every arti upgrade must carry the patch forward.
- **The wake lock stays** (decided 2026-10-03). Without it Night Drop drew ~20 mAh/h instead of
  ~34, but background mailbox checks slowed from every 5 minutes to every 14-26, because the timer
  only ran in Android's maintenance windows. 3-5x slower offline mail is not worth ~18 mAh/h.
- **The 2 s circuit-build floor** (0.1.25, `core/src/transport/tor.rs`) abandons ~7% of circuits on
  mobile data at night, some of which would have completed. Failed rounds no longer multiply, but
  they still cost circuits, and 84% of HSDir upload attempts fail. Revisiting the floor is open.

Not separable from one night each: Run 6's gain over the fix alone (13% less battery, half the
upload) came with arti 0.43 → 0.47 and the daily relay-list fetch together. Whole-phone drain is not
a measure of Night Drop: other apps' background radio use and the number of network changes swing
it more than Night Drop does.

**Exit** (home menu, issue #15) is the deliberate way to stop: it stops the service, shuts the core
down (Tor closed, pending saves written — `shutdown` now flushes the save debounce), then ends the
process. The identity is untouched. Its dialog states the cost: mail sent meanwhile waits on the
relay for 24h (`RELAY_TTL`) and then expires.

The persistent notification cannot be hidden by the app — Android requires one for a foreground
service and raises its channel to at least LOW (a MIN channel was stored as importance 2 on the
S25). The user can hide it instead: turning off that notification category leaves the service
running, and message notifications are a separate channel. The category is named "Background
delivery status" so it cannot be mistaken for the in-app switch, which stops delivery. Confirmed on
the S25 (2026-09-26): category at importance 0, service up, a message from the desktop notified. On
Samsung the category sits under App info › Notifications › *Notification categories*, not on the
first screen; long-pressing the notification also reaches it, and *Minimize* is the middle ground.

### 11.9 Dev observability (relay flow log)
A relay **flow log**, gated by a dev flag (`--dev` / `NIGHTDROP_RELAY_DEV=1`), **off in production**:
writes human-readable lines to **stdout + a tailable file** (`relay.log`), one per operation,
showing **everything the relay can see** — timestamp, op (`POST/PEEK/FETCH/RECALL/REAP`), handle
(truncated), `msg_id`, **blob size + short hash only** (never the bytes), ttl/expiry, per-handle
queue depth, result, source = "anonymous (Tor)". Doubles as proof the relay knows only opaque
handles/sizes/timings — no identities, content, or keys.

**TUI dashboard (dev tool, `NIGHTDROP_RELAY_TUI=1`):** a live in-terminal dashboard (Rust `ratatui` + `crossterm`)
layered on the **same event stream** as the flow-log — a header (onion address, uptime, queued /
reaped totals), a per-mailbox table (handle, depth, oldest age, sizes), and a live flow pane. It
is a thin presentation layer over the log (no extra relay logic), and is never enabled in
production.

### 11.10 Invariant compliance
All of the above keep: opaque E2E blobs only, no server-side keys/logs, no persistent
identity-linked metadata (mailbox handles carry no identity — rotating per pair and day from 0.1.26,
see §11.2 for what a relay can still link — and capability tokens carry no identity),
opt-in + 24h cap + persistent warning for server storage, Tor by default. The one area needing
care is the **notification path**: keep it **content-free** (local notifications generated
on-device; the relay only ever returns a `peek` count). Timely push to a **killed** app (esp.
iOS) is a separate, later problem with its own metadata tradeoffs (see §6 / deferred).
