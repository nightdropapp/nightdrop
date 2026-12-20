# Trust boundaries — every value that enters from outside

Made 2026-10-13 after six rounds of self-audit kept finding the same kind of bug: a value from a
contact, an invite, a backup, a relay or the network, used without a check. This is the list of
every such value, where it is used, and what bounds it. **A change that adds a field crossing one of
these boundaries adds a row here**, with its check, in the same commit.

Who is on the other side of each boundary:

* **Contact** — anyone paired with us. Authenticated (Olm), but not trusted: they may be hostile.
* **Stranger** — anyone holding an invite (QR or short code) or able to reach our onion or mailbox.
* **Relay** — the operator of any relay in either side's set. Sees handles, sizes and timing; can drop,
  replay or inject blobs.
* **Site** — whoever controls the onion website host. Authenticated by the onion address only.
* **Backup** — a backup file and its password, which may have been handed over by someone else.
* **Local** — another user or app on the same device. Out of scope for anything readable as us.

**Tested from the hostile side** in `core/src/node/tests_hostile.rs`: replays, forged senders,
oversized fields, cross-contact edits, 3,000 seeded mutations of genuine frames, and 1,500 hostile
plaintexts sealed on a real contact's session across every content-bearing frame, each checked
against the bounds below. Relay-side abuse is in `relay_client` and `relay/src/main.rs` tests and
the `relay_handle_line` fuzz target.

## Frames from contacts and strangers (`core/src/node/frames.rs`)

All but six frames carry an Olm message and act only on a chat whose session decrypts it.

| Value | From | Used for | Bound |
|---|---|---|---|
| Frame length | anyone reaching us | allocation | `MAX_FRAME_BYTES`, checked before reading (`wire::frame_len`) |
| Inbound streams to our onion | anyone reaching us | frames | 16 streams per circuit; 300 s with no frame closes the stream, 60 s without a byte mid-frame closes it and frees its budget (`tor::read_frame`); 64 MiB inbound budget (`InboundBudget`) |
| `from` in an Olm frame | contact | which session decrypts | must name a chat; the decrypt authenticates it |
| `Hello.identity_key` + prekey message | stranger with an invite | new chat | must decrypt with one of our one-time keys (single use) and its pass; becomes a *request* until accepted |
| `Hello.pq` (ML-KEM ciphertext) | stranger with an invite | hybrid session root | base64url, exactly 1,088 bytes (`pqkem::decapsulate_with_seed`); needs the seed of the one-time key the prekey message names; the first message must decrypt under the derived root before the one-time key or seed is spent (`crypto::accept_hybrid`). Absent: classical start, still single-use |
| `PqKeyRequest` (`from`, `address`, `otk`, `pass`) | stranger with a QR invite | one dial back with our ML-KEM key | `sane_id(from)`, `sane_address(address)`; answered only for a one-time key we still hold, at most `PQ_KEY_ANSWERS` (5) times per invite; `pass` only via 32-byte `decode_secret`, and never installed over the key we use for an open contact's onion or a private relay (`install_invite_key`); the dial needs a v3 onion (`tor::require_onion`). Unknown or spent `otk`: ignored (`pairing::answer_pq_key_request`) |
| `PqKey` (`otk`, `pq`) | anyone reaching us | the key a QR join encapsulates to | kept only for an `otk` we asked about and still wait on, ≤1,600 chars (`receive_pq_key`); kept only if its SHA-256 equals the QR's `pqh=` (`receive_pq_key`), so a junk answer cannot displace the real one; if only wrong keys arrive the join stops before anything is created |
| QR or link `addr`, `ck=`, identity key (unverified until the join) | whoever made the code | the onion we dial, our key for it, the reply pass on ours | a scanned pass never replaces the key of a *different* open contact; re-pairing the same contact may, and an unfinished key fetch puts the saved key back (`cancel_pq_key_request`); the reply pass for an open contact goes in a second slot (`client_auth::reply_slot`), leaving their key in place |
| `Hello.address` | stranger | kept, dialed | `limits::sane_address` (≤128, safe chars), else the transport's view; dialed only if a v3 onion (`tor::require_onion`) |
| Hello body: relay set / client key / pass / mailbox seed | stranger | routing, onion access | `sanitize_peer_set` (≤4, ≤128 each, deduped); `client_auth::validate_key`; 32-byte secrets via `decode_secret` |
| `Message.id`, `Burn.id` | contact | kept with the message, matched by receipts | `limits::sane_id` (≤128 printable), else dropped before decrypting |
| Message / burn / edit text | contact | stored, shown | `limits::clamp_text` (64 KiB, marked when cut); sending refuses more |
| `Burn` timer | contact | delete schedule | parsed u64; 0 refuses to store as permanent |
| Edit / unsend / viewed / delivered target id | contact | matched against our history | compared only, never stored; scoped to that contact's own (or our own) messages in that chat |
| Media `kind`, `mime` | contact | rendering; how a file is opened | `media_kind::sanitize` (image/video, fixed mime list) |
| Media / thumbnail bytes | contact | stored sealed; shown; opened externally | `MAX_FRAME_BYTES`; drawn in the app only as a plain JPEG (Huffman baseline/progressive, 1 or 3 components, ≤8192 px a side, ≤40 MP: `media_kind::displayable_image`, checked in `media_bytes`); opened outside the app only as a sniffed, self-contained video (`media_kind::video_ext`) under a name from those bytes |
| Media `transfer_id` | contact | kept, matched | `limits::sane_id` in every unpacker |
| `MediaIncoming.size` | contact | shown on a placeholder | display only |
| `MediaIncoming` preview | contact | stored, drawn | ≤256 KiB (`limits::MAX_THUMB_BYTES`), else dropped; then the JPEG gate when drawn |
| How much one contact adds | contact | history, media store | per rolling day 5,000 messages and 1 GiB of attachments (`limits::Allowance`); past that dropped, receipted, one notice |
| `Name` | contact | shown as their name | `clean_display_name` (no control/bidi/invisible, 64 chars) |
| `Address` | contact | kept, dialed | `limits::sane_address`; dial needs a v3 onion |
| `RelaySet` | contact | where their mail is posted | `sanitize_peer_set`; dial needs a v3 onion |
| Nearby announcement (`Frame::Captures`, `nightdrop/ctl/nearby/v1:`) | contact | where we dial them on the local network, and the token we present | `node::nearby::parse_body`: `<seq>:0`, `<seq>:1`, `<seq>:1:<token>`, or `<seq>:1:<ipv4>:<port>:<token>` exactly; the address must be private (RFC 1918 or link-local), the port 32768 or above (`MIN_PORT`), the token 43 base64url characters; ignored from a request not yet accepted or a deleted chat; an older or equal sequence is ignored; a change counts against the allowance; dialled only while our side is on and only in our own subnet (`docs/design/nearby.md`) |
| `Disappearing` / `Storage` / `Captures` / `Burns` / `Verified` / `BackedUp` / `Closed` / `Screenshot` / `Version` / `Ack` | contact | settings and notices | Olm + exact marker or parsed value (`verify_control`, `is_plausible_version`); `Screenshot` carries one of four markers (screenshot, screen recording, capture block overridden here, and back on), and `Captures` either one of two exact markers (can report captures or not) or the capture-block prefix followed by `0|1:<seq>` (an older or unparsable sequence is ignored; a renewed block in a chat the user overrode is answered with the override notice again, at most once an hour), each decrypted once, anything else ignored — a contact's "blocks captures" makes this app block captures in their chat only while its own Block screenshots is on too (their wish, honoured cooperatively); every one that leaves a notice counts against the contact's daily allowance (`limits::Allowance`), and a repeat of the current state leaves none |
| `MailboxKey` | contact | pair mailbox secret | Olm; 32 bytes |
| `ClientKeySealed` | contact | their key for our onion | Olm + marker; `validate_key`; installed only once accepted |
| `ClientKey` (unsealed) | anyone | — | ignored |
| `CodeInUse` | anyone | closes a waiting request | only if our session has never received anything |
| `Approved` | anyone | clears the "waiting" notice | changes only that notice and re-sends our own relay set on our session |
| `Pake`, `Cover` | anyone | — | ignored |

## Invites and short codes (`core/src/api.rs`, `node/pairing.rs`)

| Value | From | Used for | Bound |
|---|---|---|---|
| QR `addr=` | whoever made the QR | kept, dialed | `sane_address`; dial needs a v3 onion |
| QR `ik=`, `otk=` | QR | Olm session | must parse as keys; the Hello must decrypt |
| QR `pqh=` | QR or link | which ML-KEM key to accept | compared as a string with base64url SHA-256 of the fetched key (`pqkem::key_hash`); mismatch or no answer within 150 s: no join, nothing created. Never a classical fallback while `pqh=` is present |
| QR / short-code `pq=` | QR, link or short-code answer | ML-KEM encapsulation | base64url, must be a valid 1,184-byte ML-KEM-768 key (`EncapsulationKey::new`), refused by `open_outbound` before anything is sent. Absent: classical start |
| QR `rs=`, `ck=` | QR | relay set, pass | `sanitize_peer_set`; 32-byte `decode_secret` |
| Typed short code | user (from a stranger) | slot + SPAKE2 secret | trimmed, lowercased; three openers per invite; wrong code fails the AEAD |
| Short-code opener / answer | stranger, relay | SPAKE2 + ML-KEM | `two_fields` / `three_fields` length-checked (`take_field`, checked arithmetic) |

## Relay (`core/src/relay_client/mod.rs`, `relay/src/main.rs`)

| Value | From | Used for | Bound |
|---|---|---|---|
| Request line (relay side) | anyone reaching the relay | parsed | `max_line_bytes`; 512 MiB in flight across streams; 60 s idle / 256 B/s after 120 s; 30 req/s per stream; 16 streams per circuit; 512 streams |
| Response line (relay side) | relay, to anyone reaching it | written back | same pacing as a request line: cut after 60 s accepting nothing / under 256 B/s after 120 s (`write_paced`), so a client that takes a blob and stops reading frees its stream slot |
| Post handle | anyone | store key | `valid_handle` (1–128, safe chars) |
| Post blob | anyone | stored ≤24 h | `max_blob_bytes`; each entry charged blob + handle + 512 B; per-mailbox and total caps; large blobs leave a 128 MiB reserve |
| Response line (client side) | relay | parsed | `MAX_RESPONSE_LINE_BYTES`, `MAX_TAKE_MANY` |
| Taken blobs | relay (or anyone who can post) | frames | `relay_unwrap` (AEAD under our key), then the frame rules above |

## Signed documents

| Value | From | Used for | Bound |
|---|---|---|---|
| `update.json` | site | update notice, download | ≤8 KiB; Ed25519 over the payload with the current update key (`keyroll`); refused past its signed `expires` or without one; download only if strictly newer; build bytes checked against the signed SHA-256 |
| `relays.json` / relay `GetDirectory` | site, relay | shared relay set | ≤16 KiB; Ed25519 with the current directory key; version monotonic |
| Key rotation | site, relay | which key signs | recovery-key signature binding purpose and sequence; sequence remembered, older keys refused |
| Remembered signing key (`keyroll::Trust`) | state file, backup | which key signs | kept with its rotation signature and re-verified on every use; unsigned or tampered is ignored (baked key) |

## Backups (`core/src/node/backup.rs`)

| Value | From | Used for | Bound |
|---|---|---|---|
| Backup file | backup | everything below | ChaCha20-Poly1305 under Argon2(password) |
| Onion keystore file paths | backup | written to disk | `keystore_dest`: plain relative components only |
| Media ids | backup | file names | `is_media_id` before any path is built |
| Contact names | backup | shown | `clean_display_name` |
| ML-KEM seeds (`pq_prekeys`) | backup | answering our open invites | 64 bytes after base64 or dropped; used only to decapsulate for a one-time key the account still holds |
| Learned update / directory keys | backup | which key signs | re-verified against the recovery key (row under Signed documents) |
| Everything else (history, relay sets, queued frames) | backup | the restored identity | trusted as the user's own data: restoring a backup someone else made means taking on their identity. Noted, not bounded |

## Network and files

| Value | From | Used for | Bound |
|---|---|---|---|
| Bridge lines (typed or fetched) | user, moat over a CDN | Tor bridges | `check_bridge_line` (the bootstrap's own parser); moat over verified TLS |
| WebTunnel TLS | network | bridge transport | WebPKI, or a pin/name from the bridge line; the bridge fingerprint is checked by Tor |
| Lock file, attempts file | local | unlock | Argon2 params from the file; a damaged file reads as locked out, never as open |
| Nearby connection preamble | anyone on the local network | which chat a local connection belongs to | answered only while Nearby is enabled locally and from a private address in our subnet, 16 connections at once; fixed-length lines read under a 3 s timeout (`ND-NEARBY/3 ` + 22-character nonce, then a 43-character proof); the proof recomputed over fresh nonces for the pair-derived discovery key or both exchanged legacy tokens and compared in constant time, so a recorded handshake does not replay; frames then as from any transport (`InboundBudget`, 16 MiB) and end-to-end checked (`transport/nearby.rs`) |
| Nearby beacon (UDP 41873) | anyone on the local network | where a contact listens, including before their Nearby announcement reaches us | listener is active only while a local chat has Nearby enabled; only from a private address in our subnet, at most 50 checked a second; exactly 30 bytes with `NDB1` (legacy per-toggle token) or `NDB2` (pair-derived discovery key); the tag recomputed over the sending address, port and nonce for the windows either side of now, and compared in constant time against enabled chats' keys; a packet from one of our own interface addresses naming our own TCP listening port is ignored; port must be 32768 or above; a match only changes where we dial, held in memory and replaced by an announcement, and the connection still has to pass the nonce-based preamble exchange (`transport/nearby/beacon.rs`, `docs/design/nearby.md` §5a) |
| Decrypted media for a player | — | written to `nightdrop-open/` | `0600` in a `0700` dir; removed with the message (`forget_media`), on logout and at start |
