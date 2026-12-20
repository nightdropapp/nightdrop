//! [`Node`] persistence & backup: export/restore, Lite/Full + scoped backups, merge,
//! onion-keystore bundling, and server backup. Split out of `node.rs`.
use super::*;

/// Wall-clock time in unix seconds, for expiries that have to survive a process restart
/// (`Instant` is monotonic and means nothing across one). Saturates to 0 on a pre-epoch clock.
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Node {
    /// Capture the full device state for at-rest persistence (`storage::`). Identity and
    /// sessions are vodozemac-encrypted under `key`; the rest is sealed by the caller.
    pub fn export(&self, key: &StoreKey) -> PersistedState {
        let account_pickle = self.identity.account().pickle().encrypt(key);
        let chats = self
            .chats
            .values()
            .map(|chat| {
                let (
                    mailbox_own,
                    mailbox_peer,
                    mailbox_peer_confirmed,
                    mailbox_confirm_sent,
                    mailbox_announced_at,
                ) = super::mailbox::to_persisted(&chat.mailbox);
                PersistedChat {
                    contact_id: chat.contact.id.clone(),
                    peer_address: chat.peer_address.clone(),
                    their_name: chat.contact.their_name.clone(),
                    my_name: chat.contact.my_name.clone(),
                    remote_storage: chat.contact.remote_storage,
                    disappearing_secs: chat.contact.disappearing_secs,
                    disappearing_timeline: Some(chat.disappearing_timeline.clone()),
                    storage_timeline: Some(chat.storage_timeline.clone()),
                    session_pickle: chat.session.pickle().encrypt(key),
                    history: chat
                        .history
                        .iter()
                        .map(|m| PersistedMessage {
                            from_me: m.from_me,
                            text: m.text.clone(),
                            system: m.system,
                            msg_id: m.msg_id.clone(),
                            edited: m.edited,
                            at: m.at,
                            delivery: m.delivery.clone(),
                            kind: m.kind.clone(),
                            mime: m.mime.clone(),
                            media_id: m.media_id.clone(),
                            media_size: m.media_size,
                            transfer_id: m.transfer_id.clone(),
                            thumb_id: m.thumb_id.clone(),
                            burn_secs: m.burn_secs,
                            viewed_at: m.viewed_at,
                        })
                        .collect(),
                    closed: chat.closed,
                    backed_up: chat.contact.backed_up,
                    peer_backed_up: chat.contact.peer_backed_up,
                    verified: chat.contact.verified,
                    peer_verified: chat.contact.peer_verified,
                    peer_captures_silent: chat.contact.peer_captures_silent,
                    peer_blocks_capture: chat.contact.peer_blocks_capture,
                    capture_override: chat.contact.capture_override,
                    peer_relays: chat
                        .relay_set
                        .as_ref()
                        .map(|s| s.relays.clone())
                        .unwrap_or_default(),
                    relay_set: chat.relay_set.clone(),
                    relay_set_unknown: chat.relay_set.is_none(),
                    relays_told: chat.relays_told.clone(),
                    told_burns: chat.told_burns,
                    told_version: chat.told_version.clone(),
                    told_address: chat.told_address.clone(),
                    told_captures: chat.told_captures,
                    told_block: chat.told_block,
                    peer_block_seq: chat.peer_block_seq,
                    nearby_token: chat.nearby_token.clone(),
                    nearby_seq: chat.nearby_seq,
                    told_nearby_seq: chat.told_nearby_seq,
                    peer_nearby_on: chat.peer_nearby_on,
                    peer_nearby_at: chat.peer_nearby_at.map(|at| at.to_string()),
                    peer_nearby_token: chat.peer_nearby_token.clone(),
                    peer_nearby_seq: chat.peer_nearby_seq,
                    own_key_pending: chat.own_key_pending.as_ref().map(super::encode_secret),
                    peer_wire_old: chat.peer_wire_old,
                    told_upgrade: chat.told_upgrade,
                    peer_key_pending: chat.peer_key_pending.clone(),
                    pass_pending: chat.pass_pending.as_ref().map(super::encode_secret),
                    peer_supports_burn: chat.contact.peer_supports_burn,
                    peer_app_version: chat.contact.peer_app_version.clone(),
                    mailbox_own,
                    mailbox_peer,
                    mailbox_peer_confirmed,
                    mailbox_confirm_sent,
                    mailbox_announced_at,
                    // Persist recall receipts for still-queued messages so an edit/unsend can pull an
                    // undelivered blob off the relay even after a restart (§1.1). Flatten the
                    // by-msg_id map into a list carrying its target.
                    queued_receipts: chat
                        .relay_receipts
                        .iter()
                        .flat_map(|(target, receipts)| {
                            receipts
                                .iter()
                                .map(move |r| crate::storage::PersistedReceipt {
                                    target_msg_id: target.clone(),
                                    relay_addr: r.relay_addr.clone(),
                                    handle: r.handle.clone(),
                                    msg_id: r.msg_id.clone(),
                                    delete_token: r.delete_token.clone(),
                                })
                        })
                        .collect(),
                    last_seen_unix: chat.last_seen,
                    client_key: chat.client_key.map(|k| {
                        use base64::Engine as _;
                        base64::engine::general_purpose::STANDARD.encode(k)
                    }),
                    local_name: chat.local_name.clone(),
                    authorized: chat.authorized,
                }
            })
            .collect();
        PersistedState {
            account_pickle,
            address: self.address(),
            chats,
            media: Vec::new(), // populated only for backups (see `backup_with_mode`)
            onion_keys: Vec::new(), // populated only for backups (see `backup_with_mode`)
            onion_identity: None, // likewise
            my_relays: self.my_relays(),
            relays: Some(self.relays.clone()),
            relays_draining: self.relays_draining.clone(),
            passes: self
                .passes
                .iter()
                .map(|(name, otk, expires)| crate::storage::PersistedPass {
                    name: name.clone(),
                    otk: otk.clone(),
                    expires: *expires,
                })
                .collect(),
            held: self
                .held
                .iter()
                .map(|h| crate::storage::PersistedHeld {
                    contact_id: h.contact_id.clone(),
                    msg_id: h.msg_id.clone(),
                    bytes: {
                        use base64::Engine as _;
                        base64::engine::general_purpose::STANDARD.encode(&h.bytes)
                    },
                })
                .collect(),
            discovered_relays: self.discovered_relays.clone(),
            directory_version: self.directory_version,
            update_key: self.update_key.clone(),
            directory_key: self.directory_key.clone(),
            directory_next_check: self.directory_next_check,
            pending_control: self.export_pending_control(),
            pending_invites: self.export_pending_invites(),
            poll_seed: Some(base64_handle(&self.poll_seed)),
            pq_prekeys: self
                .identity
                .pq_prekeys()
                .iter()
                .map(|(otk, seed)| crate::storage::PersistedPqPrekey {
                    one_time_key: otk.clone(),
                    seed: {
                        use base64::Engine as _;
                        base64::engine::general_purpose::STANDARD.encode(seed.as_slice())
                    },
                })
                .collect(),
            relay_keys: self
                .relay_keys
                .iter()
                .map(
                    |(relay, public, secret)| crate::storage::PersistedRelayKey {
                        relay: relay.clone(),
                        public: public.clone(),
                        secret: {
                            use base64::Engine as _;
                            base64::engine::general_purpose::STANDARD.encode(secret)
                        },
                    },
                )
                .collect(),
        }
    }

    /// Serialize the in-flight short-code invites (§5b). The monotonic `Instant` expiry becomes
    /// wall-clock unix seconds — the only form that means anything after a rebuild. Invites that
    /// have already run out are dropped here rather than written and skipped on the way back in.
    fn export_pending_invites(&self) -> Vec<crate::storage::PersistedInvite> {
        let now = Instant::now();
        self.pending_invites
            .iter()
            .filter_map(|p| {
                let remaining = p.expiry.checked_duration_since(now)?;
                if remaining.is_zero() {
                    return None;
                }
                Some(crate::storage::PersistedInvite {
                    slot: p.slot.clone(),
                    secret: p.secret.clone(),
                    payload: p.payload.clone(),
                    ttl_secs: p.ttl.as_secs(),
                    expires_unix: now_unix().saturating_add(remaining.as_secs()),
                    openers: p.openers.iter().map(hex_32).collect(),
                })
            })
            .collect()
    }

    /// Rebuild the short-code invites we're still hosting. Anything already expired is dropped, so
    /// a device that was off past the code's TTL comes back up hosting nothing. The remaining time
    /// is clamped to the invite's own TTL: a backwards clock jump must not resurrect a code for
    /// longer than it was ever meant to live.
    fn import_pending_invites(persisted: &[crate::storage::PersistedInvite]) -> Vec<PendingInvite> {
        let now_unix = now_unix();
        persisted
            .iter()
            .filter_map(|p| {
                let remaining = p.expires_unix.saturating_sub(now_unix).min(p.ttl_secs);
                if remaining == 0 {
                    return None;
                }
                Some(PendingInvite {
                    slot: p.slot.clone(),
                    secret: p.secret.clone(),
                    payload: p.payload.clone(),
                    ttl: Duration::from_secs(p.ttl_secs),
                    expiry: Instant::now() + Duration::from_secs(remaining),
                    openers: p.openers.iter().filter_map(|h| unhex_32(h)).collect(),
                })
            })
            .collect()
    }

    /// Serialize the undelivered chat-delete `Closed` queue (§11.6) for persistence: the sealed
    /// frame bytes go out base64-encoded (the whole state is sealed around them).
    pub(super) fn export_pending_control(&self) -> Vec<crate::storage::PersistedPendingControl> {
        use base64::Engine as _;
        self.pending_control
            .iter()
            .map(|p| crate::storage::PersistedPendingControl {
                recipient_ik: p.recipient_ik.clone(),
                peer_address: p.peer_address.clone(),
                relays: p.relays.clone(),
                nightdrop: p.nightdrop,
                bytes: base64::engine::general_purpose::STANDARD.encode(&p.bytes),
                handle: p.handle.clone(),
            })
            .collect()
    }

    /// Rebuild the undelivered chat-delete `Closed` queue (§11.6) on restore; entries whose bytes
    /// don't base64-decode are dropped rather than aborting the whole restore.
    fn import_pending_control(
        persisted: &[crate::storage::PersistedPendingControl],
    ) -> Vec<super::PendingControl> {
        use base64::Engine as _;
        persisted
            .iter()
            .filter_map(|p| {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(p.bytes.as_bytes())
                    .ok()?;
                Some(super::PendingControl {
                    recipient_ik: p.recipient_ik.clone(),
                    peer_address: p.peer_address.clone(),
                    relays: p.relays.clone(),
                    nightdrop: p.nightdrop,
                    bytes,
                    // Empty for one saved by 0.1.x for a v1 mailbox: no relay route, so it goes
                    // directly or waits (`Node::detach_pending`).
                    handle: p.handle.clone(),
                    in_flight: false,
                })
            })
            .collect()
    }

    /// Read arti's onion keystore (`<state_dir>/arti-state/keystore`) into base64 [`PersistedFile`](crate::storage::PersistedFile)s
    /// so a backup reproduces the same `.onion`. Empty if Tor state isn't known or absent.
    fn collect_onion_keys(&self) -> Vec<crate::storage::PersistedFile> {
        use base64::Engine as _;
        let Some(base) = &self.tor_state_dir else {
            return Vec::new();
        };
        let root = std::path::Path::new(base)
            .join("arti-state")
            .join("keystore");
        let mut out = Vec::new();
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(bytes) = std::fs::read(&p) {
                    if let Ok(rel) = p.strip_prefix(&root) {
                        out.push(crate::storage::PersistedFile {
                            path: rel.to_string_lossy().into_owned(),
                            data: base64::engine::general_purpose::STANDARD.encode(&bytes),
                        });
                    }
                }
            }
        }
        out
    }

    /// Write the onion keystore from a restored backup into `<state_dir>/arti-state/keystore`
    /// (key files mode 0600) so the next Tor bootstrap publishes the same `.onion`. Must run
    /// *before* the Tor transport bootstraps.
    #[cfg_attr(not(feature = "tor"), allow(dead_code))]
    pub fn write_onion_keys(
        files: &[crate::storage::PersistedFile],
        state_dir: &str,
    ) -> Result<()> {
        use base64::Engine as _;
        let root = std::path::Path::new(state_dir)
            .join("arti-state")
            .join("keystore");
        for f in files {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(f.data.as_bytes())
                .map_err(|_| anyhow::anyhow!("bad onion-key encoding"))?;
            // The path comes from the backup, which an attacker can craft: `join` follows `..` and
            // an absolute path replaces `root` outright, so an unchecked one could write anywhere
            // the user can — an autostart entry on desktop. Only plain relative components, as
            // `collect_onion_keys` produces.
            let dest = keystore_dest(&root, &f.path)?;
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&dest, &bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o600));
            }
        }
        Ok(())
    }

    /// Collect every attachment referenced by chat history (images, videos, and video
    /// thumbnails), decrypted from the media store, so a backup can be self-contained. No-op
    /// (empty) if media storage isn't configured.
    fn collect_media(&self) -> Vec<crate::storage::PersistedMedia> {
        use base64::Engine as _;
        let mut seen = std::collections::HashSet::new();
        let mut ids: Vec<String> = Vec::new();
        for chat in self.chats.values() {
            for m in &chat.history {
                for id in [m.media_id.as_str(), m.thumb_id.as_str()] {
                    if !id.is_empty() && seen.insert(id) {
                        ids.push(id.to_string());
                    }
                }
            }
        }
        let mut out = Vec::new();
        for id in ids {
            if let Ok(bytes) = self.media_plain(&id) {
                out.push(crate::storage::PersistedMedia {
                    id,
                    data: base64::engine::general_purpose::STANDARD.encode(&bytes),
                });
            }
        }
        out
    }

    /// Rebuild a node from persisted state onto a (fresh) transport, restoring the
    /// identity, every session, and history so the app resumes after a restart.
    pub fn restore(
        state: &PersistedState,
        transport: Box<dyn Transport>,
        key: &StoreKey,
    ) -> Result<Self> {
        let account = Account::from_pickle(
            AccountPickle::from_encrypted(&state.account_pickle, key)
                .map_err(|e| anyhow::anyhow!("restore account: {e}"))?,
        );
        let mut identity = LocalIdentity::from_account(account);
        // A seed that does not decode is dropped: that one invite then pairs only if the joiner
        // falls back to classical, which a current joiner does not, so it fails as a stale code.
        identity.restore_pq_prekeys(
            state
                .pq_prekeys
                .iter()
                .filter_map(|p| {
                    use base64::Engine as _;
                    let bytes = zeroize::Zeroizing::new(
                        base64::engine::general_purpose::STANDARD
                            .decode(&p.seed)
                            .ok()?,
                    );
                    let seed: [u8; 64] = bytes.as_slice().try_into().ok()?;
                    Some((p.one_time_key.clone(), zeroize::Zeroizing::new(seed)))
                })
                .collect(),
        );
        let mut node = Self::with_identity(identity, transport);
        // Backups carry attachments inline; stash them to be written once a media store is set.
        node.pending_media = state.media.clone();
        // Remember the address we last persisted, so startup can detect an onion change (#11).
        node.restored_address = state.address.clone();
        let (relays, overflow) = super::restored_relays(state);
        node.relays = relays;
        node.relays_draining = state.relays_draining.clone();
        // A state from before 0.2 (it has no relay list) is loading in 0.2 for the first time.
        let upgrading = state.relays.is_none();
        node.passes = state
            .passes
            .iter()
            .map(|p| (p.name.clone(), p.otk.clone(), p.expires))
            .collect();
        node.held = state
            .held
            .iter()
            .filter_map(|h| {
                use base64::Engine as _;
                Some(super::HeldSend {
                    contact_id: h.contact_id.clone(),
                    msg_id: h.msg_id.clone(),
                    bytes: base64::engine::general_purpose::STANDARD
                        .decode(&h.bytes)
                        .ok()?,
                    in_flight: false,
                })
            })
            .collect();
        let until = crate::api::now_secs() + super::RELAY_TTL.as_secs();
        node.relays_draining
            .extend(overflow.into_iter().map(|e| (e, until)));
        node.discovered_relays = state.discovered_relays.clone();
        node.directory_version = state.directory_version;
        node.update_key = state.update_key.clone();
        node.directory_key = state.directory_key.clone();
        node.directory_next_check = state.directory_next_check;
        node.relay_keys = state
            .relay_keys
            .iter()
            .filter_map(|k| {
                use base64::Engine as _;
                let secret = base64::engine::general_purpose::STANDARD
                    .decode(&k.secret)
                    .ok()?
                    .try_into()
                    .ok()?;
                Some((k.relay.clone(), k.public.clone(), secret))
            })
            .collect();
        // Keep the polling partition fixed across the restart (`mailbox.rs`). An older state file
        // has none: the fresh random seed from `Node::new` stands, and is saved on the next write.
        if let Some(seed) = state.poll_seed.as_deref().and_then(|b| {
            use base64::engine::general_purpose::URL_SAFE_NO_PAD;
            use base64::Engine as _;
            URL_SAFE_NO_PAD.decode(b).ok()?.try_into().ok()
        }) {
            node.poll_seed = seed;
        } else {
            node.dirty = true;
        }
        node.pending_control = Self::import_pending_control(&state.pending_control);
        node.pending_invites = Self::import_pending_invites(&state.pending_invites);
        for chat in &state.chats {
            let session = Session::from_pickle(
                SessionPickle::from_encrypted(&chat.session_pickle, key)
                    .map_err(|e| anyhow::anyhow!("restore session: {e}"))?,
            );
            // Rebuild the recall receipts for still-queued messages (§1.1) so an edit/unsend after
            // this restart can still pull an undelivered blob off the relay.
            let mut relay_receipts: HashMap<String, Vec<QueuedReceipt>> = HashMap::new();
            for pr in &chat.queued_receipts {
                relay_receipts
                    .entry(pr.target_msg_id.clone())
                    .or_default()
                    .push(QueuedReceipt {
                        relay_addr: pr.relay_addr.clone(),
                        handle: pr.handle.clone(),
                        msg_id: pr.msg_id.clone(),
                        delete_token: pr.delete_token.clone(),
                    });
            }
            node.chats.insert(
                chat.contact_id.clone(),
                chat_from_persisted(chat, session, relay_receipts),
            );
        }
        if upgrading {
            node.resend_unconfirmed(None);
        }
        Ok(node)
    }

    /// Merge a **single-chat scoped backup** ([`backup_chat`](Self::backup_chat)) into this
    /// live identity (#8): bring in each chat the blob carries **without** disturbing our
    /// identity or an active session. A chat we don't have is inserted; one we already have
    /// keeps its (possibly more-advanced) session and only gains the backup's missing history
    /// messages (deduped by `msg_id`). Returns how many messages were added. Any attachments in
    /// the blob are sealed into the media store.
    pub fn merge_from_backup(&mut self, blob: &[u8], password: &str) -> Result<usize> {
        let (state, mut key) = Self::open_backup(blob, password)?;
        // Sessions belong to the account that made them: another identity's chats would go out
        // under a key the contact never paired with. A different identity is a full restore.
        let same_identity = AccountPickle::from_encrypted(&state.account_pickle, &key)
            .map(|p| Account::from_pickle(p).curve25519_key().to_base64() == self.identity_key())
            .unwrap_or(false);
        if !same_identity {
            key.zeroize();
            anyhow::bail!(
                "this backup belongs to a different identity; restore it instead of merging"
            );
        }
        let mut added = 0usize;
        for pchat in &state.chats {
            match self.chats.get_mut(&pchat.contact_id) {
                None => {
                    // New chat: rebuild its session and insert it wholesale — within the contact
                    // cap, which pairing enforces too (`mailbox.rs`, §8).
                    if pchat.authorized
                        && !pchat.closed
                        && self.open_contacts() >= super::mailbox::MAX_CONTACTS
                    {
                        key.zeroize();
                        anyhow::bail!(super::mailbox::AT_CONTACT_CAP);
                    }
                    let session = match SessionPickle::from_encrypted(&pchat.session_pickle, &key) {
                        Ok(p) => Session::from_pickle(p),
                        Err(_) => continue, // wrong key / corrupt — skip this chat
                    };
                    let chat = chat_from_persisted(pchat, session, HashMap::new());
                    added += chat.history.len();
                    // The keystore is in memory, so the chat's client key for the peer's restricted
                    // onion goes in now; startup's `restore_client_keys` only covers chats it saw.
                    if let Some(secret) = &chat.client_key {
                        if !chat.peer_address.is_empty() {
                            let _ = self.transport.insert_client_key(&chat.peer_address, secret);
                        }
                    }
                    self.chats.insert(pchat.contact_id.clone(), chat);
                }
                Some(chat) => {
                    // Existing chat: keep the live session; fold in only messages we're missing.
                    let have: std::collections::HashSet<String> = chat
                        .history
                        .iter()
                        .filter(|m| !m.msg_id.is_empty())
                        .map(|m| m.msg_id.clone())
                        .collect();
                    for pm in &pchat.history {
                        // Only merge identifiable messages we don't already have (can't dedup
                        // ones with no id, so skip those to avoid duplicates).
                        if pm.msg_id.is_empty() || have.contains(&pm.msg_id) {
                            continue;
                        }
                        chat.history.push(persisted_to_message(pm));
                        added += 1;
                    }
                    chat.history.sort_by_key(|m| m.at);
                }
            }
        }
        // Seal any carried attachments into the store so the merged history resolves them.
        if let Some((dir, mkey)) = &self.media_store {
            use base64::Engine as _;
            for item in &state.media {
                if let Ok(bytes) =
                    base64::engine::general_purpose::STANDARD.decode(item.data.as_bytes())
                {
                    if let Ok(sealed) = crate::storage::seal(mkey, &bytes) {
                        if super::messaging::is_media_id(&item.id) {
                            let _ = std::fs::write(format!("{dir}/{}.bin", item.id), sealed);
                        }
                    }
                }
            }
        }
        key.zeroize();
        Ok(added)
    }

    // -------- Backup & restore (§7) --------

    /// Produce a **portable, password-encrypted backup** (§7a). The key is derived from
    /// `password` with Argon2 (random salt prepended); identity, sessions, and history are
    /// inside. Tests only: the app calls [`backup_with_mode`](Self::backup_with_mode).
    #[cfg(test)]
    pub fn backup(&self, password: &str) -> Result<Vec<u8>> {
        self.backup_with_mode(password, true)
    }

    /// A password-encrypted backup (§7a), choosing the **content matrix** (§11.5, #7):
    ///
    /// * **Full** (`full = true`): identity + onion identity + contacts + session pickles **plus
    ///   message history and media** — a complete clone of the device.
    /// * **Lite** (`full = false`): identity + onion identity + contacts + session pickles only —
    ///   enough to *keep chatting* (the ratchet survives) and reappear on the same `.onion`, but
    ///   **no message history and no attachments** leave the device. The privacy-preferring
    ///   default the UI offers.
    ///
    /// Both modes bundle the onion keystore so identity survives a device change; Lite simply
    /// drops each chat's history and skips media bundling.
    pub fn backup_with_mode(&self, password: &str, full: bool) -> Result<Vec<u8>> {
        let mut salt = [0u8; BACKUP_SALT_LEN];
        rand::Rng::fill(&mut rand::thread_rng(), &mut salt);
        let mut key = crate::storage::derive_key(password, &salt)?;
        let mut state = self.export(&key);
        // Nearby is this device's network: a restore elsewhere starts with it off, and the bumped
        // sequence tells the contact so (`docs/design/nearby.md` §7).
        for chat in state.chats.iter_mut().filter(|c| c.nearby_token.is_some()) {
            chat.nearby_token = None;
            chat.nearby_seq += 1;
        }
        if full {
            state.media = self.collect_media();
        } else {
            // Lite: strip message history; keep names/sessions so the chat still works.
            for chat in &mut state.chats {
                chat.history.clear();
            }
        }
        state.onion_keys = self.collect_onion_keys();
        state.onion_identity = self.transport.onion_identity().map(|mut secret| {
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::STANDARD.encode(secret);
            secret.zeroize();
            b64
        });
        let mut json = serde_json::to_vec(&state)?;
        if let Some(id) = state.onion_identity.as_mut() {
            id.zeroize();
        }
        let sealed = crate::storage::seal(&key, &json);
        json.zeroize();
        key.zeroize();
        let mut out = salt.to_vec();
        out.extend_from_slice(&sealed?);
        Ok(out)
    }

    /// A **single-chat scoped backup** (§11.7 phase 4, #8): the same encrypted blob as
    /// [`backup_with_mode`](Self::backup_with_mode) but carrying **only** the one chat (its contact + session pickle,
    /// plus history + media when `full`). Meant to be **merged** into an existing identity via
    /// [`merge_from_backup`](Self::merge_from_backup) — e.g. to bring one conversation's history
    /// onto a device restored from a Lite backup. Errors if the contact is unknown.
    pub fn backup_chat(&self, contact_id: &str, password: &str, full: bool) -> Result<Vec<u8>> {
        if !self.chats.contains_key(contact_id) {
            anyhow::bail!("unknown contact");
        }
        let mut salt = [0u8; BACKUP_SALT_LEN];
        rand::Rng::fill(&mut rand::thread_rng(), &mut salt);
        let mut key = crate::storage::derive_key(password, &salt)?;
        let mut state = self.export(&key);
        state.chats.retain(|c| c.contact_id == contact_id);
        if full {
            state.media = self.collect_media_for(contact_id);
        } else {
            for chat in &mut state.chats {
                chat.history.clear();
            }
        }
        // A scoped backup restores identity/onion only via a *full-device* restore; the merge
        // path ignores them, so leave the onion keystore out to keep the blob small.
        let sealed = crate::storage::seal(&key, &serde_json::to_vec(&state)?)?;
        key.zeroize();
        let mut out = salt.to_vec();
        out.extend_from_slice(&sealed);
        Ok(out)
    }

    /// Attachments referenced by one chat's history (for a scoped backup).
    fn collect_media_for(&self, contact_id: &str) -> Vec<crate::storage::PersistedMedia> {
        use base64::Engine as _;
        let Some(chat) = self.chats.get(contact_id) else {
            return Vec::new();
        };
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for m in &chat.history {
            for id in [m.media_id.as_str(), m.thumb_id.as_str()] {
                if !id.is_empty() && seen.insert(id.to_string()) {
                    if let Ok(bytes) = self.media_plain(id) {
                        out.push(crate::storage::PersistedMedia {
                            id: id.to_string(),
                            data: base64::engine::general_purpose::STANDARD.encode(&bytes),
                        });
                    }
                }
            }
        }
        out
    }

    /// Decrypt a password-encrypted backup into its [`PersistedState`] + the derived key, without
    /// binding it to a transport — so the caller can restore the onion identity (and thus the
    /// `.onion`) *before* bootstrapping Tor, then call [`restore`](Self::restore) with the key.
    pub fn open_backup(blob: &[u8], password: &str) -> Result<(PersistedState, StoreKey)> {
        if blob.len() < BACKUP_SALT_LEN {
            anyhow::bail!("backup too short");
        }
        let (salt, sealed) = blob.split_at(BACKUP_SALT_LEN);
        let key = crate::storage::derive_key(password, salt)?;
        let json = crate::storage::open(&key, sealed)?;
        let state: PersistedState = serde_json::from_slice(&json)?;
        Ok((state, key))
    }

    /// Restore a node from a password-encrypted backup onto a fresh transport (§7).
    pub fn restore_from_backup(
        blob: &[u8],
        password: &str,
        transport: Box<dyn Transport>,
    ) -> Result<Self> {
        let (state, mut key) = Self::open_backup(blob, password)?;
        let node = Self::restore(&state, transport, &key);
        key.zeroize();
        node
    }

    /// Upload an encrypted backup to the relay for fresh-device recovery (§7c). Retention
    /// defaults to 24h and is capped at 36h. The relay only ever holds the opaque blob;
    /// the password (and thus the contents) never reach it.
    #[cfg(test)]
    pub fn server_backup(
        &self,
        relay: &RelayClient,
        password: &str,
        ttl: Option<Duration>,
        full: bool,
    ) -> Result<()> {
        let (handle, blob, ttl) = self.server_backup_parts(password, ttl, full)?;
        relay.post(&handle, &blob, ttl).map(|_| ())
    }

    /// Everything a server backup posts — the password-derived handle, the
    /// encrypted blob, and the clamped TTL — without posting it, so a caller holding the core lock
    /// can release it before the Tor round trip.
    pub fn server_backup_parts(
        &self,
        password: &str,
        ttl: Option<Duration>,
        full: bool,
    ) -> Result<(String, Vec<u8>, Duration)> {
        let ttl = ttl
            .unwrap_or(SERVER_BACKUP_DEFAULT_TTL)
            .min(SERVER_BACKUP_MAX_TTL);
        let blob = self.backup_with_mode(password, full)?;
        Ok((backup_handle(password)?, blob, ttl))
    }
}

impl Node {
    /// Recover from a server backup on a fresh device using the recovery password (§7c).
    #[cfg_attr(not(feature = "tor"), allow(dead_code))]
    pub fn restore_from_server(
        relay: &RelayClient,
        password: &str,
        transport: Box<dyn Transport>,
    ) -> Result<Self> {
        let handle = backup_handle(password)?;
        let blob = relay.take(&handle)?.into_iter().next().ok_or_else(|| {
            anyhow::anyhow!("no server backup found (expired or wrong password?)")
        })?;
        // `take` removed the relay's copy. If restoring it fails (a damaged or newer-format blob),
        // put it back, or a failed attempt would destroy the only server backup. A wrong password
        // never gets here: it derives a different handle.
        Self::restore_from_backup(&blob, password, transport).inspect_err(|_| {
            let _ = relay.post(&handle, &blob, SERVER_BACKUP_DEFAULT_TTL);
        })
    }
}

/// Where a restored keystore file goes: `root` joined with `rel`, **only** if `rel` is made of
/// plain relative components. Refuses an absolute path, a drive prefix, `..`, an empty path, and
/// (Windows) a component carrying `\` or `:` that `Path` on Unix would not split — so a backup
/// written on one OS cannot smuggle a separator to another. See `write_onion_keys`.
fn keystore_dest(root: &std::path::Path, rel: &str) -> Result<std::path::PathBuf> {
    use std::path::Component;
    let path = std::path::Path::new(rel);
    let mut parts = 0usize;
    for c in path.components() {
        match c {
            Component::Normal(part) if !part.to_string_lossy().contains(['\\', ':']) => parts += 1,
            _ => anyhow::bail!("backup carries an unsafe keystore path"),
        }
    }
    if parts == 0 {
        anyhow::bail!("backup carries an empty keystore path");
    }
    Ok(root.join(path))
}

/// A chat rebuilt from its persisted form (restore and scoped-backup merge). `relay_receipts` is
/// passed in because only a restore has queued copies to recall.
fn chat_from_persisted(
    chat: &crate::storage::PersistedChat,
    session: Session,
    relay_receipts: HashMap<String, Vec<QueuedReceipt>>,
) -> Chat {
    Chat {
        contact: Contact {
            id: chat.contact_id.clone(),
            // Names stored before they were cleaned on receipt are cleaned here.
            their_name: super::clean_display_name(&chat.their_name),
            my_name: chat.my_name.clone(),
            remote_storage: chat.remote_storage,
            disappearing_secs: chat.disappearing_secs,
            backed_up: chat.backed_up,
            peer_backed_up: chat.peer_backed_up,
            verified: chat.verified,
            peer_verified: chat.peer_verified,
            peer_captures_silent: chat.peer_captures_silent,
            peer_blocks_capture: chat.peer_blocks_capture,
            capture_override: chat.capture_override,
            nearby: false, // these three are filled in `contacts()` from the chat
            peer_nearby: false,
            nearby_connected: false,
            peer_relays: Vec::new(), // filled in `contacts()` from `relay_set`
            peer_supports_burn: chat.peer_supports_burn,
            peer_app_version: chat.peer_app_version.clone(),
            remote_storage_healthy: true,
            last_seen_secs: 0, // these four are filled in `contacts()` from the chat
            local_name: String::new(),
            identity_tag: String::new(),
            peer_on_old_version: false,
            peer_relay_state: String::new(), // filled in `contacts()`
            peer_outdated: false,
            server_storage_available: false,
        },
        peer_address: chat.peer_address.clone(),
        session,
        history: chat.history.iter().map(persisted_to_message).collect(),
        last_seen: chat.last_seen_unix,
        local_name: chat.local_name.clone(),
        client_key: chat.client_key.as_ref().and_then(|b| {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(b)
                .ok()
                .and_then(|v| v.try_into().ok())
        }),
        // Persisted, not assumed: a pending inbound request is stored like any other chat, and
        // assuming approval here once promoted strangers to contacts on the next restart. Old
        // files (field absent) still read as approved — see the field's note.
        authorized: chat.authorized,
        code: None,
        closed: chat.closed,
        relay_receipts,
        disappearing_timeline: match &chat.disappearing_timeline {
            Some(timeline) => timeline.clone(),
            // From before 0.2, when the timer applied to the whole chat: keep it applying to
            // what is already there.
            None if chat.disappearing_secs > 0 => vec![(0, chat.disappearing_secs)],
            None => Vec::new(),
        },
        storage_timeline: match &chat.storage_timeline {
            Some(timeline) => timeline.clone(),
            // From before 0.2, when the bomb covered the whole chat and when storage was switched
            // on was not kept: treat it as on from now, so no message already here is deleted.
            None if chat.remote_storage => vec![(crate::api::now_secs(), true)],
            None => Vec::new(),
        },
        remote_storage_healthy: true,
        mailbox: super::mailbox::from_persisted(chat),
        relay_set: match (&chat.relay_set, chat.relay_set_unknown) {
            (Some(set), _) => Some(super::sanitize_peer_set(set.clone())),
            (None, true) => None,
            // A chat from before 0.2: what we were already posting to (`optional-relay.md` §3
            // rule 5), so no existing chat starts holding its mail.
            (None, false) => Some(super::sanitize_peer_set(RelaySet {
                nightdrop: true,
                relays: chat.peer_relays.clone(),
            })),
        },
        relays_told: chat.relays_told.clone(),
        told_burns: chat.told_burns,
        told_version: chat.told_version.clone(),
        told_address: chat.told_address.clone(),
        told_captures: chat.told_captures,
        told_block: chat.told_block,
        peer_block_seq: chat.peer_block_seq,
        nearby_token: chat
            .nearby_token
            .clone()
            .filter(|t| crate::transport::nearby::valid_token(t)),
        nearby_seq: chat.nearby_seq,
        told_nearby_seq: chat.told_nearby_seq,
        peer_nearby_on: chat.peer_nearby_on,
        // Checked as on receipt: a stored address is still only ever a private one.
        peer_nearby_token: chat
            .peer_nearby_token
            .clone()
            .filter(|t| crate::transport::nearby::valid_token(t)),
        peer_nearby_at: chat
            .peer_nearby_token
            .as_deref()
            .filter(|t| crate::transport::nearby::valid_token(t))
            .and(chat.peer_nearby_at.as_deref())
            .and_then(|at| at.parse::<std::net::SocketAddrV4>().ok())
            .filter(|a| {
                crate::transport::nearby::is_private(*a.ip())
                    && crate::transport::nearby::valid_port(a.port())
            }),
        peer_nearby_seq: chat.peer_nearby_seq,
        own_key_pending: chat
            .own_key_pending
            .as_deref()
            .and_then(super::decode_secret),
        peer_key_pending: chat.peer_key_pending.clone(),
        pass_pending: chat.pass_pending.as_deref().and_then(super::decode_secret),
        peer_wire_old: chat.peer_wire_old,
        told_upgrade: chat.told_upgrade,
        alive_count: 0,
        allowance: super::limits::Allowance::default(),
    }
}

/// Lowercase hex of a 32-byte hash, for the persisted invite's opener list.
fn hex_32(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The inverse of [`hex_32`]; `None` on anything malformed (that entry is simply forgotten).
fn unhex_32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod path_safety_tests {
    use super::keystore_dest;
    use std::path::Path;

    #[test]
    fn a_real_keystore_path_lands_under_root() {
        let root = Path::new("/data/app/arti-state/keystore");
        let rel = "hss/nightdrop/ks_hs_blind_id+20649_1440_43200.ed25519_expanded_private";
        assert_eq!(keystore_dest(root, rel).unwrap(), root.join(rel));
    }

    #[test]
    fn a_crafted_path_is_refused() {
        let root = Path::new("/data/app/arti-state/keystore");
        for bad in [
            "/home/u/.config/autostart/x.desktop",
            "../../../../.config/autostart/x.desktop",
            "hss/../../escape",
            "",
            ".",
            "hss\\..\\..\\evil",
            "C:\\Users\\u\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Startup\\x.bat",
            "C:x",
        ] {
            assert!(keystore_dest(root, bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn restoring_a_crafted_keystore_file_writes_nothing_outside_the_state_dir() {
        use base64::Engine as _;
        let base = std::env::temp_dir().join(format!("nd-ks-{}", std::process::id()));
        let state = base.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let target = base.join("escaped.txt");
        let files = vec![crate::storage::PersistedFile {
            path: target.to_string_lossy().into_owned(),
            data: base64::engine::general_purpose::STANDARD.encode(b"owned"),
        }];
        let r = crate::node::Node::write_onion_keys(&files, state.to_str().unwrap());
        assert!(r.is_err());
        assert!(!target.exists(), "an absolute path escaped the keystore");
        let files = vec![crate::storage::PersistedFile {
            path: "../../../escaped.txt".into(),
            data: base64::engine::general_purpose::STANDARD.encode(b"owned"),
        }];
        assert!(crate::node::Node::write_onion_keys(&files, state.to_str().unwrap()).is_err());
        assert!(!target.exists(), "a ../ path escaped the keystore");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn media_ids_carry_no_path_characters() {
        use super::super::messaging::is_media_id;
        assert!(is_media_id(&crate::storage::random_password()));
        for bad in [
            "",
            "../x",
            "A/B",
            "A\\B",
            "a-lower",
            "X.bin",
            "ABC:DEF",
            &"A".repeat(65),
        ] {
            assert!(!is_media_id(bad), "{bad:?}");
        }
    }
}
