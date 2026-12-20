# Design draft — Screenshot transparency (#1)

**Status:** 🟢 **implemented and verified on hardware** (2026-08-01), including delivery to an
offline peer via the relay; see §7 for what was exercised and §8 for what is still open. The
peer-capability signal (§9) was added 2026-08-08 and verified on hardware the same day.
**Relates to:** `ARCHITECTURE.md` §11 (authenticated control plane), the `SECURITY.md` entry on
detection limits, and the "Only you can control this" section of `website/limits.html`.

## 1. Problem

Everything else in Night Drop protects a message in transit and at rest. None of it survives the
other person pointing a camera at their screen, or pressing the screenshot key: at that instant a
plaintext copy exists somewhere we have no reach — outside disappearing timers, outside the 24h
remote-storage cap, outside `unsend`.

## 2. Why not just block screenshots

`FLAG_SECURE` set permanently would block them, and that was rejected:

* It doesn't work. Someone who wants a copy photographs the screen with a second phone, which **no
  API can ever detect**. Blocking converts a detectable act into an undetectable one.
* It breaks a legitimate need. People screenshot conversations to keep a receipt, to report abuse,
  to remember an address.

So screenshots were **allowed and made visible** instead. The user chose this framing directly:
"Allow screenshots, but show a message saying that a screenshot was taken."

**Changed 2026-10-18:** "Block screenshots" (Android, `FLAG_SECURE`, added 2026-10-17) is now **on
by default**, by the maintainer's rule that security settings start on and users choose to lower
them. The notice described here applies once the user turns blocking off (and on platforms that
cannot block, such as Linux; see "Other platforms" below). The arguments above still hold for why it is not the *only* layer:
a photo of the screen gets past any block, so the notice is what a contact relies on when the
sender allowed captures.

**Changed 2026-12-20 — what is blocked** (the maintainer's decision): the chat list, always; a chat,
only when **both** sides have Block screenshots on. Nothing else: invite, settings, backup and other
pages can be captured. The app decides and tells the platform (`holdList` / `holdBlock` in
`screenshot_detector.dart`); a window starts blocked until it does. Where the paragraphs around this
one say a side's own setting blocks everything, or a contact's block alone applies, this replaces it.

**Also 2026-10-18 — a contact's block applies in their chat.** "Block screenshots" used to protect
only the person who turned it on from capturing their own screen, which read as protecting the
conversation. Now each app tells its contacts whether it blocks (a capture-block marker on
`Frame::Captures` carrying on/off and a sequence, so a quick toggle that arrives out of order
settles on the newest; announced on change, re-sent to every chat on a change, on a contact's
update, and by a joiner once approved), and the contact's app blocks captures
while that chat is open, whatever its own setting (`holdBlock` → FLAG_SECURE on Android), saying
"They block screenshots of this chat". Where the platform cannot block (Linux), or can only ask
(macOS), the chat says the contact asked and that it is up to the reader. This is cooperative: a modified app can ignore it,
and a photo of the screen gets past any block.

**The user may override it per chat** (round 12, 2026-10-18): a harasser could otherwise turn on
Block screenshots and stop the person they harass from keeping screenshots as evidence — one of the
reasons this design allowed screenshots in the first place. The chat menu offers "Allow screenshots
in this chat" (confirmed first); the contact is told at once, and again if it is turned back off, by
two more markers on `Frame::Screenshot` (counted against the daily allowance like the other notices),
and each screenshot taken there is still reported to them as usual. The override stands until the
user removes it (round 14): the contact turning their block off and on again does not cancel it —
that would let the harasser undo the choice — but it does get an answer: a note in the chat and the
"overridden here" notice re-sent, at most once an hour per chat so toggling cannot fill the queue.
Neither block reaches a video opened in another app's player: that
window is the other app's, which Night Drop cannot mark.

The **Recents thumbnail** is the opposite case and *is* blocked — Android snapshots the window on
backgrounding with no user intent behind it, and that image sits in the task switcher for anyone who
opens it. `FLAG_SECURE` is therefore held only while backgrounded (`MainActivity.onPause` →
`onResume`), which is what makes deliberate screenshots keep working.

**Other platforms (2026-10-29).** Asked for so that screen sharing and streams (OBS, Discord, Teams)
do not show Night Drop. Each platform reaches a different distance, named by `CaptureBlock` in
`screenshot_detector.dart`, and the setting dialog and the chat banner say which; the setting is
kept natively on each platform so it applies before the first frame, and is on by default
everywhere it exists:

| Platform | Mechanism | Reach |
| --- | --- | --- |
| Android | `FLAG_SECURE` | full: screenshots, recording, casting come out black |
| Windows | `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`, `WDA_MONITOR` before Windows 10 2004 (`windows/runner/flutter_window.cpp`; setting in `HKCU\Software\Night Drop\BlockCapture`) | full: the window is left out of every capture, which shows what is behind it |
| iOS | a cover view while `UIScreen.isCaptured` / `sceneCaptureState` (`AppDelegate.swift`) | recording, mirroring and AirPlay only: iOS has no screenshot block, so screenshots stay reported |
| macOS | `NSWindow.sharingType = .none` (`MainFlutterWindow.swift`) | a request: older capture APIs honour it, ScreenCaptureKit on recent macOS may not, so the chat still says it is up to the reader |
| Linux | none | X11 lets any client read the screen; Wayland's screencast portal has no opt-out for a window. The only protection is sharing a single window rather than the screen |

The iOS and macOS code is written to the same channel contract but **not yet built or run** (no Mac
in the build setup).

**Verified on Windows (2026-10-29),** Windows 11 25H2 VM (build 26200), release build of the runner:
with the setting at its default, a GDI screen capture taken inside the guest (`CopyFromScreen`, the
path screenshot tools use) showed the wallpaper where the Night Drop window was, while the VM's
real display, captured from the host, showed the window; with `BlockCapture` set to 0 the same
capture showed the window. Then through **OBS Studio 33.0.1** (portable, driven over obs-websocket),
with Night Drop in front:

| OBS source | Block on (default) | Block off |
| --- | --- | --- |
| Display Capture, DXGI duplication | wallpaper where the window is | window shown |
| Display Capture, Windows Graphics Capture | wallpaper where the window is | window shown |
| Window Capture, Windows Graphics Capture | no frame at all | window shown |
| Window Capture, BitBlt | solid black | window shown |

Not yet checked by hand: the toggle and a contact's hold at runtime (the same `ApplyCaptureBlock`
call, reached through the channel), and Discord or Teams.

**Linux checked the same day,** Ubuntu 24.04.5 VM, GNOME on Wayland, the 0.2.1 AppImage, OBS 30.0.2
through the screencast portal: a **screen** capture shows Night Drop as on the real display; a
**window** capture of a terminal that Night Drop fully covered shows only the terminal. So on
Wayland, sharing a single window is the protection, and sharing the screen has none. X11 was not
tried.

## 3. The signal

`Frame::Screenshot { from, message }`, appended at the **end** of the `Frame` enum by convention.
(Checked 2026-08-08: order is *not* in fact wire-visible — `Frame` is
`#[serde(tag = "t", rename_all = "snake_case")]` over JSON, so variants travel by name and adding
one mid-enum changes nothing on the wire. The convention is still worth keeping, since a future
move to a positional format would make order load-bearing overnight. What *does* matter for a new
variant is that older builds cannot decode it at all — see `an_unparseable_frame_costs_that_frame_
and_nothing_else`.) It reuses the existing authenticated-control-frame machinery exactly as
`BackedUp` does: `authed_control` encrypts a fixed domain marker
(`MARK_SCREENSHOT = b"nightdrop/ctl/screenshot/v1"`) on the chat's ratchet, and `verify_control`
accepts only a frame that decrypts to precisely that marker.

Authentication is not decoration here. Unauthenticated, anyone who knew an identity key could
**manufacture distrust** between two people — a fabricated "they screenshotted your chat" is a
social attack with no technical countermeasure available to the victim. The domain separation also
stops a *cross-type splice*: a genuine `BackedUp` ciphertext from a real peer, relabelled as a
`Screenshot`, fails verification. That case is covered by a test, because it is the one an attacker
with a valid session would actually reach for.

**An event, not a state flag.** `BackedUp` sets `peer_backed_up` once and dedupes. Screenshots are
logged *every time*: "they screenshotted this once, months ago" and "they are screenshotting it
right now" are different facts, and collapsing them would destroy the informative part. Both sides
get a system message — the capturer sees `📸 You took a screenshot. The other person was told.`,
so nobody is surprised by what was disclosed on their behalf.

## 4. Detection, and what it cannot see

`Activity.ScreenCaptureCallback` (Android 14 / API 34) plus the `DETECT_SCREEN_CAPTURE` permission
— a *normal* permission, no prompt, and it conveys **no ability to read screen content**; it only
reports that a capture occurred. Registered in `onResume`, unregistered in `onPause`, since it fires
only while the activity is visible and leaving it registered leaks it.

It is blind to all of:

| Case | Reported? |
| --- | --- |
| Screenshot, Android 14+ | ✅ |
| Screenshot, Android ≤ 13 | ❌ |
| Screen **recording**, Android 15+ (2026-10-17: `WindowManager.addScreenRecordingCallback`, `DETECT_SCREEN_RECORDING`; once per recording, including one already running when the app comes forward) | ✅ |
| Screen recording, Android ≤ 14 | ❌ |
| Screenshot or recording, desktop | ❌ |
| A camera pointed at the screen | ❌ — and always will be |

All of this is for when blocking is off: with Block screenshots on (the default), a capture comes
out black and there is nothing to report.

**Therefore: no notice is not evidence that nothing was captured.** This is stated in
`SECURITY.md` and on the public limits page, and the code comments repeat it, because it is exactly
the kind of feature users over-trust. `ScreenshotDetector.canDetect()` exists as the hook for any UI
that wants to be explicit about which world the device is in.

## 5. Wiring

`MainActivity` → `MethodChannel('app.nightdrop/screenshots')` → `ScreenshotDetector` →
`ChatScreen.initState` → `core.reportScreenshot(contactId)` → `Node::report_screenshot`.

Registration is **per open chat**, not global, and `dispose` clears it: a screenshot taken on the
chat list must not be attributed to whichever conversation the user was last looking at. Both
properties are covered by widget tests that drive the platform channel directly.

## 6. Delivery when the peer is offline

The peer being offline is the **normal** case, not an edge case: the capturer has no idea whether
the other client is running, and a notice that only lands when both sides happen to be online would
be silently useless most of the time. Three tiers, in order:

1. **Direct** — `deliver` dials the peer's onion. Deliberately tried first (unlike `delete_chat`,
   which is relay-first): "they are screenshotting this *right now*" is the informative case, and it
   shouldn't wait on the peer's next relay poll.
2. **Relay** — on a failed dial, the sealed frame is queued on the recipient's mailbox for their
   next drain, within the standard 24h window.
3. **Held for retry** — if *neither* path is reachable, the frame goes into `pending_control` (the
   same queue a chat-delete `Closed` uses) and the poller retries until a copy lands. Screenshotting
   on a phone with no signal is ordinary, and the local side has already told the user "the other
   person was told" — there is no user-visible resend to make good on that promise, so the core
   must keep it.

## 7. Verified on hardware (2026-08-01)

Galaxy S25, Android 16 (API 36), release build, against the dev relay and a Linux desktop peer:

* A hand-taken screenshot fires `ScreenCaptureCallback` → channel → `report_screenshot`, and both
  sides log it. **An adb-injected `KEYCODE_SYSRQ` does not fire the callback** — it produces a real
  screenshot with no notice, so it is useless for testing this and misleading if mistaken for a
  failure of the feature.
* With the peer's client **closed**: the direct dial failed after the 15s `PEER_DIAL_TIMEOUT`, the
  frame was queued on the relay (`deliver: queued on the relay for the peer to drain`), and the
  peer drained and rendered it ~4 minutes later on reopening — while its own onion was still
  publishing, which does not block an outbound drain.

## 8. Not yet done

* ~~**The Recents thumbnail was not re-checked on this build.**~~ Re-checked 2026-08-01, and the
  card was showing the conversation.

  The old approach **was not broken so much as racy**, which is worth stating precisely because it
  had been verified working before and looked settled. `FLAG_SECURE` does not take effect the
  moment `addFlags` is called — it needs a window relayout — and the system captures its Recents
  snapshot during the same transition. `onPause` → `addFlags` → relayout therefore *races* the
  snapshot: win and the card is blank, lose and the conversation is legible. It had been winning.
  What tipped it is unproven; more work at the transition (the cover-traffic poller, a second
  instance running in Secure Folder) is the plausible cause.

  Fixed on API 33+ with `setRecentsScreenshotEnabled(false)`, which removes the race rather than
  trying to win it: the system never takes the snapshot, and because `FLAG_SECURE` is never
  involved, deliberate screenshots keep working. Verified blank on the S25 with the task still
  present in the recents list. Below API 33 the old approach remains the only option and stays a
  best effort — a race we usually win, not a guarantee.
* **`canDetect` is not surfaced to the user about their own device.** They are not told whether
  their *own* screenshots will be announced to their peer. Deliberate, for now: on Android ≤ 13
  that reads as "your screenshots are private", which is an invitation, and the person who needs
  the fact is the one on the other end (§9).

## 9. Capability advertisement (added 2026-08-08)

This was the "not yet done" item above, and it was resolved the other way from the original note.

`Frame::Captures { from, message }` carries the same authenticated-control-frame shape as
`Screenshot`, but with **two** domain markers rather than one — `MARK_CAPTURES_VISIBLE`
(`nightdrop/ctl/captures-visible/v1`) and `MARK_CAPTURES_SILENT` (`…/captures-silent/v1`). The value
is *which marker decrypts*, so a boolean cannot be flipped in transit without breaking
authentication; there is no plaintext field to tamper with. It sets `peer_captures_silent:
Option<bool>` on the chat, persisted with `#[serde(default)]`.

**It is shown to the sender, not to the person on the old device.** That was the deciding argument.
The one who screenshots already knows they did; the one who cannot otherwise know anything is the
one deciding what to put on the screen, because on a peer below Android 14 the *absence* of a
notice is uninformative. Warning the ≤ 13 user about their own device would be telling them their
captures are unobserved — the wrong half of the pair to inform.

`Option<bool>` and not `bool`, throughout, for one reason: **`None` must render as unknown, never as
"captures are visible"**. Reading silence as the reassuring answer is precisely the false guarantee
this signal exists to remove, so an unannounced peer shows no banner at all rather than an implied
all-clear. The Dart banner is gated on `== true` and the Rust test asserts the `None` case
explicitly.

Announced on change (`Node::announce_captures`) and to each newly paired chat
(`announce_captures_to`, called from both the joiner and the inviter side of pairing). Until 0.2
the value went out once per launch, so a peer who missed it heard it next time. From 0.2 each chat
records what it confirmed (`Chat::told_captures`, persisted) and an undelivered value is re-sent on
later ticks (`reannounce_captures`), so a launch no longer tells every contact we came online. It is **not** a history event: it is a
standing property of a device, so a rollout must not post a system message into every existing chat.

**Verified on hardware (2026-08-08).** Galaxy S25 (Android 16, `canDetect` true) paired to the Linux
desktop build (`canDetect` false), both already running, pairing by short code so the chat was
created *after* both had announced:

* the phone showed the banner — "This person's device can't tell them about screenshots, so it
  won't tell you either" — and showed it **before the desktop approved the request**. That is
  `announce_captures_to` on the inviter's inbound-`Hello` path, i.e. the half the launch-time
  broadcast cannot reach and the half most likely to be wrong.
* the desktop showed **no** capture banner, only its usual "not verified" one. The negative case is
  the point of the test: a peer that *can* report must produce silence, not a warning.

**The fingerprinting cost is real and was accepted.** "Cannot report captures" narrows the peer's
OS to Android ≤ 13 or a desktop — one bit, to a contact who is already paired, already knows the
platform from a dozen other tells, and is by construction someone the user chose to talk to. Against
that: without it, every user of an up-to-date phone silently believes an old-device peer's quiet is
evidence of no screenshot. The bit goes to one authenticated contact; the false belief was going to
everyone.
