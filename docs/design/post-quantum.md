# Design — Post-quantum key agreement (hybrid PQXDH)

**Status:** **Option B implemented** (hybrid session start, §4.1, `core/src/crypto/mod.rs`) on
vodozemac 0.12's `low-level-api`, and **Option D implemented** (hybrid-sealed short-code payload,
`core/src/pqkem.rs`). Still classical: the DH ratchet steps, the Ed25519 signatures on the update
manifest and relay list, and Tor itself (§5). Relates to the anonymity/injection review (#23) and
`ARCHITECTURE.md` §3.

## 1. The threat: harvest-now-decrypt-later (HNDL)

No cryptographically relevant quantum computer (CRQC) exists yet; RSA-2048 had not been publicly
factored as of 2026-12. The exposure that matters now is **HNDL**: someone who records ciphertext
today (a relay operator, a network observer, a seized device's mailbox) and decrypts it once a CRQC
can break X25519. For a messenger meant to protect people over years, that is the gap worth closing
first.

**What is already quantum-adequate:** hashing (SHA-256 handles, HKDF) and symmetric encryption
(ChaCha20-Poly1305 at rest, the ratchet's AES-256/HMAC message keys, Argon2 backups). Grover only
halves their strength; 256-bit keys keep ~128 bits. Nothing to change there.

**What is not:** every use of X25519 or Ed25519 — the session's initial agreement, the DH ratchet
steps, signatures, and Tor's own handshakes.

## 2. Why the root key is the part that matters

In the Double Ratchet each DH ratchet step derives the next root as `KDF(root, DH output)`. A
passive attacker who can solve every X25519 problem still lacks the *initial* root, so every
later key stays out of reach. Making the initial agreement hybrid therefore protects the **whole
session** from HNDL, not just its first message. This is the same reasoning as Signal's PQXDH.

What it does not buy: post-compromise security against a quantum attacker. If a device's ratchet
state is stolen, a quantum attacker can follow the DH steps forward, where a classical one could not.
That needs a KEM in the ratchet itself (Signal's later "SPQR"/triple ratchet) — out of scope (§5).

## 3. Options considered

- **A. Wait for vodozemac/Matrix PQ.** No built-in PQXDH in 0.12. Still worth adopting when it
  lands, if it covers 1:1 Olm.
- **B. Hybrid PQXDH at session start.** ✅ Implemented, §4.1.
- **C. Migrate to libsignal or MLS.** Large, and MLS is group-oriented. Not now.
- **D. Hybrid-seal the short-code payload.** ✅ Implemented (`pqkem.rs`): the inviter's bundle and
  onion address travel through the relay sealed under `HKDF(SPAKE2 ‖ ML-KEM)`.

## 4. The design

### 4.1 Hybrid session start (Option B)

Inviter **B** publishes, per invite (QR, shared link or short-code answer):
`ik` (Curve25519 identity), `otk` (one-time key) and a one-time **ML-KEM-768** public key (base64url,
1,184 bytes), generated from a fresh 64-byte FIPS 203 seed paired with that `otk`. The short-code
answer carries the key itself (`pq`). The QR and the shared link (the same string) carry only its
hash, **`pqh`** = base64url SHA-256 of the key, so the code stays small (§4.3); the joiner fetches the
key first:

0. A → B: `PqKeyRequest {from, address, otk, pass}`, sent and repeated every 30 s, or 2 s after a dial that failed, each time
   (and B's answer too) over a fresh connection, never one kept open from earlier traffic: nothing
   confirms either frame, and a kept-open connection that has died swallows them silently. B
   answers only for a one-time key it still holds, at most 5 times per invite, by dialing A's onion
   with `PqKey {otk, pq}`. A keeps only a key whose hash equals `pqh`, so a junk answer cannot end
   the join. No matching key within 150 s: the join stops and nothing is created (saying so if a
   wrong key arrived). There is no classical fallback while `pqh` is
   present. This costs one extra Tor connection, roughly 15–30 s. Scanning the same code again
   while it connects, or after, starts no second join: it waits for the first and returns its chat
   (a second fetch could never get the key the first had taken, and reported a failure).

Joiner **A** (`crypto::open_outbound`):

1. `(ct, ss) = ML-KEM.Encaps(pq)`; fresh base key `EK`.
2. Olm's 3DH, in Olm's order: `DH(IK_A, OTK_B) ‖ DH(EK, IK_B) ‖ DH(EK, OTK_B)` — each leg refused
   if not contributory.
3. `root ‖ chain = HKDF-SHA256(salt = "nightdrop/pqxdh/v1", ikm = 3DH ‖ ss,
   info = "nightdrop/pqxdh/v1/root" ‖ SHA-256(len-prefixed IK_A, IK_B, EK, OTK_B, pq, ct))`.
4. `Session::from_root_key_material(v2, {IK_A, EK, OTK_B}, root, chain, fresh ratchet key)`; the
   first message is an ordinary Olm pre-key message. `ct` rides in the `Hello`'s **`pq`** field.

Inviter B (`crypto::accept_hybrid`): checks the pre-key message names the `Hello`'s identity key,
finds the `otk` secret and its seed, decapsulates, derives the same root,
`Session::from_root_key_material_inbound(...)`, and **decrypts the first message before spending
anything**. Only then are the one-time key and its seed removed — exactly the order vodozemac's own
`create_inbound_session` uses, so a forged `Hello` cannot burn a key an honest joiner holds.

Properties:

- **Hybrid, never PQ-only.** The root is secret unless *both* X25519 and ML-KEM fall. RustCrypto's
  `ml-kem` states it has never been independently audited; the hybrid construction is what makes
  that acceptable — a flaw in it leaves today's classical security, never less.
- **Transcript-bound.** Swapping `ct`, `pq` or any key derives an unrelated root; the first message
  fails, nothing is spent (`a_tampered_or_stripped_ciphertext_is_refused_without_spending_the_key`).
- **The Double Ratchet is vodozemac's, unchanged.** Only the 3DH output is replaced, which is the use
  `from_root_key_material*` is documented for. The hand-written part is the 3DH + KDF above (~60
  lines), all in Rust.
- **Seeds persist** with the account, sealed in the state file and in backups
  (`PersistedState::pq_prekeys`), so an invite made before a restart still works. They are dropped
  with the one-time keys vodozemac discards past its 5,000-key store, and when spent.

### 4.2 Compatibility and downgrade

| Inviter | Joiner | Result |
|---|---|---|
| new (has `pq=` or `pqh=`) | new | hybrid |
| old (neither) | new | classical, as before; both chats get the notice below |
| new | old (ignores `pq=`/`pqh=`) | classical — accepted, seed dropped; both chats get the notice below |
| a hybrid `Hello` reaching an old build | — | old build derives the classical root, decrypt fails: refused, fails closed |

A **passive** recorder cannot downgrade anything. Stripping `pq` from a hybrid `Hello` makes it fail;
stripping `pq=` from an invite needs an active attacker on the invite channel, who could replace the
whole bundle anyway (QR in person, short code under SPAKE2 + ML-KEM, a shared link only as safe as the
channel it was shared over).

A classical start is never silent: the new chat on each side gets a system notice (kind
`classical_pairing`) saying it was paired without post-quantum protection because the other Night
Drop is older, and to update it and pair again.

**Existing chats stay classical until re-paired.** Nothing re-keys them automatically; a re-pair (new
invite) gives the chat a hybrid session.

### 4.3 Cost

- **The QR carries `pqh=`, not the key.** With the full key in it (`pq=`, ~1,810 characters) the QR
  was **version 31 (141×141)**. Tested phone to phone on 2026-12-05 (the S10 showed it, the S25
  scanned it): it paired, but only after ~35 s of aiming, with the scanner at 2× zoom and 4K. Up
  close the S25's main lens could not focus. With the 43-character hash the link is ~230–275
  characters (depending on the optional `ck=`/`rs=`), back to **version 9–11 (53–61 modules)**, which
  scans in about a second. The price is the key fetch in §4.1 step 0: one more Tor connection, ~15–30 s.
- The short-code answer still carries the full key: it travels sealed through the relay and is
  never scanned.
- The `Hello` grows by the 1,088-byte ciphertext (~1.5 KB base64), well under `MAX_FRAME_BYTES`.
- 64 bytes of sealed state per outstanding invite.

## 5. Still classical

- **DH ratchet steps** — see §2; only matters after a device compromise. Upstream work, not ours to
  hand-roll.
- **Signatures on the update manifest and relay list** (Ed25519, `update.rs`, `directory.rs`,
  `keyroll.rs`). Not an HNDL exposure: a signature cannot be broken retroactively. It must be hybrid
  (Ed25519 + ML-DSA) **before** a CRQC exists, because a forged manifest is a malicious update. Not done
  yet because: RustCrypto `ml-dsa` states it has never been audited and had a signature-verification
  bug in 2026 (CVE-2026-24850, fixed in 0.1.0-rc.4); and it needs new offline signing *and* recovery
  keys baked into a release, plus a `keyroll` format change. The Android OS also checks the APK
  signature, so on Android a forged manifest alone cannot install anything.
- **Tor** (circuit handshakes, onion-service keys, client authorization): arti 0.48 has no ML-KEM.
  Upstream's job.
- **`moat` bridge-fetch TLS** (rustls + ring): ring has no hybrid key exchange; aws-lc-rs would add a C
  dependency for the one clearnet request that only fetches bridge lines.

## Sources

- Signal, PQXDH: https://signal.org/docs/specifications/pqxdh/
- vodozemac 0.12.0 changelog (`from_root_key_material_inbound`, `low-level-api`): https://github.com/matrix-org/vodozemac/blob/main/CHANGELOG.md
- FIPS 203 (ML-KEM): https://csrc.nist.gov/pubs/fips/203/final
- CVE-2026-24850 (`ml-dsa`): https://nvd.nist.gov/vuln/detail/CVE-2026-24850
