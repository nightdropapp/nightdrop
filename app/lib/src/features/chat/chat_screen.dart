import 'dart:async';
import 'dart:io';
import 'dart:ui' show ImageFilter;

import 'package:fc_native_video_thumbnail/fc_native_video_thumbnail.dart';
import 'package:file_picker/file_picker.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:open_filex/open_filex.dart';

import '../../../l10n/app_localizations.dart';
import '../../app.dart';
import '../../core/image_prep.dart';
import '../../core/nightdrop_core.dart';
import '../../core/media_cache.dart';
import '../../core/models.dart';
import '../../core/screenshot_detector.dart';
import '../backup/backup_actions.dart';
import 'verify_screen.dart';

/// Largest attachment the core accepts (must match `MAX_MEDIA_BYTES` in the Rust core).
const int kMaxMediaBytes = 100 * 1024 * 1024;

const Set<String> _videoExts = {
  'mp4',
  'mov',
  'webm',
  'mkv',
  'avi',
  'm4v',
  '3gp'
};

String _mimeFor(String ext, bool isVideo) {
  const map = {
    'jpg': 'image/jpeg',
    'jpeg': 'image/jpeg',
    'png': 'image/png',
    'gif': 'image/gif',
    'webp': 'image/webp',
    'heic': 'image/heic',
    'mp4': 'video/mp4',
    'mov': 'video/quicktime',
    'webm': 'video/webm',
    'mkv': 'video/x-matroska',
    'avi': 'video/x-msvideo',
    'm4v': 'video/x-m4v',
    '3gp': 'video/3gpp',
  };
  return map[ext] ?? (isVideo ? 'video/octet-stream' : 'image/png');
}

/// Human-readable byte size, e.g. "3.2 MB".
String formatBytes(int bytes) {
  if (bytes < 1024) return '$bytes B';
  const units = ['KB', 'MB', 'GB'];
  var size = bytes / 1024;
  var unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit++;
  }
  return '${size.toStringAsFixed(size >= 10 ? 0 : 1)} ${units[unit]}';
}

/// The six-character tag derived from a contact's identity key, shown beside the name of anyone
/// you haven't nicknamed yourself (`docs/design/contact-naming.md`).
///
/// Styled as an identifier, never as a name: monospace, muted, and always *beside* the name rather
/// than replacing it. That distinction is load-bearing — the tag is short enough that someone who
/// wants a matching one can generate keys until they get it, so it disambiguates and never
/// verifies. The safety number remains the only answer to "is this really them".
class IdentityTag extends StatelessWidget {
  const IdentityTag({super.key, required this.tag});

  final String tag;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
      decoration: BoxDecoration(
        color: scheme.surfaceContainerHighest,
        borderRadius: BorderRadius.circular(5),
      ),
      child: Text(
        tag,
        style: TextStyle(
          fontFamily: 'monospace',
          fontSize: 11.5,
          letterSpacing: 0.5,
          color: scheme.onSurfaceVariant,
        ),
      ),
    );
  }
}

/// A 1:1 conversation. Shows the remote-storage warning banner when server storage is
/// on, lets you rename yourself in this chat, and toggle 24h server storage.
class ChatScreen extends StatefulWidget {
  const ChatScreen({super.key, required this.contactId});

  final String contactId;

  @override
  State<ChatScreen> createState() => _ChatScreenState();
}

class _ChatScreenState extends State<ChatScreen> with WidgetsBindingObserver {
  /// Tracks the message count so we can auto-scroll to the bottom on any new message
  /// (sent or received), and on first open.
  int _lastCount = 0;
  final _input = TextEditingController();
  final _scroll = ScrollController();

  /// Whether the list is showing its newest message. While it is, a keyboard sliding in keeps the
  /// newest message in view: the screen shrinks from the bottom, and a list left at the same offset
  /// would hide exactly the messages being replied to. Someone who scrolled up to read history is
  /// left where they are.
  bool _atBottom = true;

  void _trackBottom() {
    if (!_scroll.hasClients) return;
    final p = _scroll.position;
    _atBottom = p.pixels >= p.maxScrollExtent - 48;
  }

  /// Keyboard in or out (and any other resize): while at the bottom, stay there. It fires on every
  /// frame of the keyboard animation, so the list follows the keyboard up instead of jumping at the
  /// end. Closing needs nothing: the list grows back and a list at the bottom stays at the bottom.
  @override
  void didChangeMetrics() {
    if (!_atBottom) return;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || !_scroll.hasClients) return;
      _scroll.jumpTo(_scroll.position.maxScrollExtent);
    });
  }

  @override
  void initState() {
    super.initState();
    ScreenshotDetector.blockCapture().then((on) {
      if (mounted) setState(() => _myBlock = on);
    });
    WidgetsBinding.instance.addObserver(this);
    _scroll.addListener(_trackBottom);
    // Screenshot transparency (#1): while this chat is open, a screenshot is logged here and the
    // peer is told. Registered per-chat rather than globally so a capture is never attributed to a
    // conversation the user isn't actually looking at.
    ScreenshotDetector.listen(() {
      if (!mounted) return;
      NightdropScope.of(context).reportScreenshot(widget.contactId);
    }, onRecording: () {
      // Android 15+: a screen recording started, or was running when the chat opened. Once per
      // recording and chat (the detector remembers), so leaving and reopening it does not repeat.
      // Deferred: when the chat opens mid-recording this runs inside initState, where the scope
      // cannot be looked up yet. A microtask, not a post-frame callback: an idle chat may not
      // draw another frame for a while.
      Future.microtask(() {
        if (!mounted || !ScreenshotDetector.claimRecordingReport(widget.contactId)) return;
        NightdropScope.of(context).reportScreenRecording(widget.contactId);
      });
    });
    WidgetsBinding.instance.addPostFrameCallback((_) async {
      if (!mounted) return;
      final features = await NightdropScope.of(context).relayFeatures();
      if (mounted) setState(() => _directOnly = features.directOnly);
    });
  }

  /// Whether this chat is holding captures blocked: the contact's "Block screenshots" and ours
  /// are both on. Kept in step on every build and released when the chat closes.
  bool _holdingBlock = false;

  /// Our own "Block screenshots". Taken as on until the platform answers.
  bool _myBlock = true;

  void _syncPeerBlock(bool wanted) {
    if (wanted == _holdingBlock) return;
    _holdingBlock = wanted;
    ScreenshotDetector.holdBlock(wanted);
  }

  /// Android keeps the hold in the activity, and an activity rebuilt while this chat stays open
  /// (memory pressure, with the engine kept for background delivery) starts without it — so the
  /// block would lapse silently. Say it again whenever the app comes forward.
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed && _holdingBlock) {
      ScreenshotDetector.syncBlock();
    }
  }

  /// Allow screenshots here although the contact blocks them (asking first, since they are told),
  /// or block them again.
  Future<void> _toggleCaptureOverride(Contact contact) async {
    final core = NightdropScope.of(context);
    final l10n = AppLocalizations.of(context)!;
    if (!contact.captureOverride) {
      final ok = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: Text(l10n.captureOverrideTitle),
          content: Text(l10n.captureOverrideBody),
          actions: [
            TextButton(
                onPressed: () => Navigator.of(context).pop(false),
                child: Text(l10n.cancel)),
            FilledButton(
                onPressed: () => Navigator.of(context).pop(true),
                child: Text(l10n.captureOverrideConfirm)),
          ],
        ),
      );
      if (ok != true || !mounted) return;
    }
    await core.setCaptureOverride(contact.id, !contact.captureOverride);
  }

  /// "Also connect on the same Wi-Fi" (docs/design/nearby.md): turning it on says first what it
  /// reveals; turning it off needs no confirmation.
  Future<void> _toggleNearby(Contact contact) async {
    final core = NightdropScope.of(context);
    final l10n = AppLocalizations.of(context)!;
    if (!contact.nearby) {
      final ok = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: Text(l10n.nearbyTitle),
          content: SingleChildScrollView(child: Text(l10n.nearbyBody)),
          actions: [
            TextButton(
                onPressed: () => Navigator.of(context).pop(false),
                child: Text(l10n.cancel)),
            FilledButton(
                onPressed: () => Navigator.of(context).pop(true),
                child: Text(l10n.nearbyConfirm)),
          ],
        ),
      );
      if (ok != true || !mounted) return;
    }
    await core.setNearby(contact.id, !contact.nearby);
  }

  /// We are on direct only (`optional-relay.md` §3): said once in each chat.
  bool _directOnly = false;

  /// Server storage needs relays on both sides (§6). Turning it off always works; turning it on
  /// where it cannot says why instead.
  Future<void> _toggleRemoteStorage(Contact contact) async {
    final core = NightdropScope.of(context);
    final l10n = AppLocalizations.of(context)!;
    if (!contact.remoteStorage && !contact.serverStorageAvailable) {
      final reason = switch (contact.peerRelayState) {
        'direct' => l10n.serverStorageNeedsRelayPeer(contact.displayName),
        'unknown' => l10n.chatPeerRelaysUnknown(contact.displayName),
        _ => l10n.serverStorageNeedsRelaySelf,
      };
      ScaffoldMessenger.of(context)
        ..hideCurrentSnackBar()
        ..showSnackBar(SnackBar(content: Text(reason)));
      return;
    }
    await core.setRemoteStorage(widget.contactId, !contact.remoteStorage);
  }

  /// Pending auto-scroll callbacks, cancelled on dispose (see [_scrollToEnd]).
  final List<Timer> _scrollTimers = [];

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _scroll.removeListener(_trackBottom);
    ScreenshotDetector.stop();
    if (_holdingBlock) ScreenshotDetector.holdBlock(false);
    for (final t in _scrollTimers) {
      t.cancel();
    }
    _scrollTimers.clear();
    _input.dispose();
    _scroll.dispose();
    super.dispose();
  }

  Contact? _contact(NightdropCore core) {
    for (final c in core.contacts) {
      if (c.id == widget.contactId) return c;
    }
    return null; // gone (deleted locally or never existed) — build pops out
  }

  Future<void> _send() async {
    final l10n = AppLocalizations.of(context)!;
    final text = _input.text;
    if (text.trim().isEmpty) return;
    try {
      await NightdropScope.of(context).sendMessage(widget.contactId, text);
      // Only clear the draft once the core has accepted it — a failed send keeps your text.
      _input.clear();
      _scrollToEnd();
    } catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(_sendErrorText(l10n, e))),
      );
    }
  }

  /// Offer to send the drafted message as a **burn message** (long-press / right-click on send).
  ///
  /// Picking a duration sends immediately. The alternative — arming the composer and then tapping
  /// send — is a mode, and a mode here fails in both directions: a forgotten "on" burns something
  /// meant to be kept, a forgotten "off" keeps something meant to burn.
  Future<void> _offerBurn(Offset position) async {
    if (_input.text.trim().isEmpty) return;
    final secs = await _pickBurnSeconds(position);
    if (secs == null || !mounted) return;
    await _sendBurn(secs);
  }

  /// Long-press / right-click the attach button: pick an attachment and send it as a burn
  /// message.
  Future<void> _offerBurnMedia(Offset position) async {
    final secs = await _pickBurnSeconds(position);
    if (secs == null || !mounted) return;
    await _attachMedia(burnSecs: secs);
  }

  /// The shared duration menu. Returns null if burn is unavailable or the user dismissed it.
  Future<int?> _pickBurnSeconds(Offset position) async {
    final l10n = AppLocalizations.of(context)!;
    final contact = _contact(NightdropScope.of(context));
    if (contact == null) return null;

    // Unknown support reads as unsupported. Offering a burn that lands as a permanent message is
    // the one failure this feature must not have, and with no read receipts the sender would
    // never find out — so the refusal has to happen here, before anything is sent.
    if (contact.peerSupportsBurn != true) {
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(l10n.burnUnsupported)),
      );
      return null;
    }

    final overlay = Overlay.of(context).context.findRenderObject() as RenderBox?;
    if (overlay == null) return null;
    final theme = Theme.of(context);
    final secs = await showMenu<int>(
      context: context,
      position: RelativeRect.fromRect(
        Rect.fromLTWH(position.dx, position.dy, 0, 0),
        Offset.zero & overlay.size,
      ),
      items: [
        PopupMenuItem<int>(
          enabled: false,
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(l10n.burnMenuTitle, style: theme.textTheme.titleSmall),
              const SizedBox(height: 4),
              // The caveat sits in the menu, at the moment of choosing — not buried in settings.
              // It is the difference between a courtesy the user understands and a guarantee they
              // wrongly believe they have (SECURITY.md).
              SizedBox(
                width: 240,
                child: Text(
                  l10n.burnCaveat,
                  style: theme.textTheme.bodySmall?.copyWith(
                    color: theme.colorScheme.onSurfaceVariant,
                  ),
                ),
              ),
              // Only when server storage is on for this chat. The relay copy cannot be pulled
              // back when the message burns: recall is sender-driven and there is deliberately
              // no read receipt to tell the sender it happened. So this is a standing property
              // to disclose at the moment of choosing, not a bug to be fixed later.
              if (contact.remoteStorage) ...[
                const SizedBox(height: 6),
                SizedBox(
                  width: 240,
                  child: Text(
                    l10n.burnServerStorageCaveat,
                    style: theme.textTheme.bodySmall?.copyWith(
                      color: theme.colorScheme.error,
                    ),
                  ),
                ),
              ],
            ],
          ),
        ),
        const PopupMenuDivider(),
        PopupMenuItem(value: 10, child: Text(l10n.burnSeconds(10))),
        PopupMenuItem(value: 30, child: Text(l10n.burnSeconds(30))),
        PopupMenuItem(value: 60, child: Text(l10n.burnOneMinute)),
        PopupMenuItem(value: 300, child: Text(l10n.burnMinutes(5))),
      ],
    );
    return secs;
  }

  Future<void> _sendBurn(int secs) async {
    final l10n = AppLocalizations.of(context)!;
    final text = _input.text;
    if (text.trim().isEmpty) return;
    try {
      await NightdropScope.of(context)
          .sendBurnMessage(widget.contactId, text, secs);
      _input.clear();
      _scrollToEnd();
    } catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(_sendErrorText(l10n, e))),
      );
    }
  }

  /// A friendly, non-technical explanation for a failed send. The draft is preserved on failure,
  /// so nothing the user typed is lost and nothing lands in the transcript that wasn't sent.
  String _sendErrorText(AppLocalizations l10n, Object e) {
    final msg = cleanCoreError(e);
    if (msg.contains('no relay accepted')) {
      return l10n.couldntSendOffline;
    }
    // The core refuses sends until the other side accepts: the peer would drop them anyway, so
    // they must not sit in the transcript looking delivered.
    if (msg.contains('accept the chat')) {
      return l10n.cantSendUntilAccepted;
    }
    return l10n.couldntSend(msg);
  }

  /// Pick an image or video from the device and send it.
  /// Pick an attachment and send it. [burnSecs] > 0 sends it as a burn message, in which case
  /// no thumbnail is generated at all — a preview of an unrevealed message would give away the
  /// content the feature exists to withhold, so it must not be produced, let alone transmitted.
  Future<void> _attachMedia({int burnSecs = 0}) async {
    final l10n = AppLocalizations.of(context)!;
    final picked = await FilePicker.pickFile(
      type:
          FileType.media, // images + videos; we read large files from the path
    );
    final path = picked?.path;
    if (path == null) return;

    // file_picker 12 reports the length it already has, or null when the platform did not
    // say; then ask the file itself.
    final size = picked!.lengthSync() ?? await File(path).length();
    if (size > kMaxMediaBytes) {
      _toast(l10n.fileTooLarge(formatBytes(size), formatBytes(kMaxMediaBytes)));
      return;
    }
    final ext = (picked.extension ?? '').toLowerCase();
    final isVideo = _videoExts.contains(ext);
    var bytes = await File(path).readAsBytes();
    var mime = _mimeFor(ext, isVideo);
    var thumb = <int>[];
    if (isVideo && burnSecs == 0) {
      thumb = await _videoThumbnail(path);
    } else if (!isVideo) {
      // Every picture leaves as a fresh JPEG with no metadata (no GPS, camera or time), whatever it
      // was: the recipient's app draws nothing else. One that cannot be read is not sent at all,
      // never sent as it was (image_prep.dart). An animated GIF sends its first frame.
      final clean = await prepareImageForSending(bytes);
      if (clean == null) {
        if (mounted) _toast(l10n.imageUnreadable);
        return;
      }
      bytes = clean;
      mime = 'image/jpeg';
    }
    if (burnSecs > 0) {
      await _sendBurnMedia(bytes, mime, isVideo ? 'video' : 'image', burnSecs);
    } else {
      await _sendMedia(bytes, mime, isVideo ? 'video' : 'image', thumb);
    }
  }

  Future<void> _sendBurnMedia(
      List<int> bytes, String mime, String kind, int secs) async {
    final l10n = AppLocalizations.of(context)!;
    try {
      await NightdropScope.of(context)
          .sendBurnMedia(widget.contactId, bytes, mime, kind, secs);
      _scrollToEnd();
    } catch (e) {
      if (!mounted) return;
      ScaffoldMessenger.of(context).showSnackBar(
        SnackBar(content: Text(_sendErrorText(l10n, e))),
      );
    }
  }

  /// Extract a small preview frame from a video (Android, iOS/macOS, Windows). Linux has none:
  /// the plugin's Linux half linked the system FFmpeg and is removed
  /// (`third_party/fc_native_video_thumbnail/NIGHTDROP-PATCH.md`), so the call fails there.
  /// Any failure just means no thumbnail — the receiver sees the generic video tile instead.
  Future<List<int>> _videoThumbnail(String path) async {
    try {
      final data = await FcNativeVideoThumbnail().saveThumbnailToBytes(
        srcFile: path,
        width: 320,
        height: 320,
        format: 'jpeg',
        quality: 60,
      );
      return data ?? const [];
    } catch (_) {
      return const [];
    }
  }

  /// Paste text from the clipboard into the composer at the cursor. (Image paste was dropped
  /// with the `pasteboard` plugin — the last KGP-warning dependency; send a picture with the
  /// attach button instead, which also compresses it for Tor.)
  Future<void> _paste() async {
    final l10n = AppLocalizations.of(context)!;
    final data = await Clipboard.getData(Clipboard.kTextPlain);
    final text = data?.text;
    if (text != null && text.isNotEmpty) {
      final sel = _input.selection;
      final base = _input.text;
      if (sel.isValid) {
        _input.text = base.replaceRange(sel.start, sel.end, text);
      } else {
        _input.text = base + text;
      }
    } else {
      _toast(l10n.nothingToPaste);
    }
  }

  Future<void> _sendMedia(
      List<int> bytes, String mime, String kind, List<int> thumb) async {
    final l10n = AppLocalizations.of(context)!;
    try {
      await NightdropScope.of(context)
          .sendMedia(widget.contactId, bytes, mime, kind, thumb);
      _scrollToEnd();
    } catch (e) {
      _toast(l10n.couldNotSendAttachment(e.toString()));
    }
  }

  void _toast(String message) {
    if (!mounted) return;
    ScaffoldMessenger.of(context)
        .showSnackBar(SnackBar(content: Text(message)));
  }

  Future<void> _confirmDelete(Contact contact) async {
    final l10n = AppLocalizations.of(context)!;
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(l10n.deleteThisChat),
        content: Text(l10n.deleteChatBody(contact.theirName)),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: Text(l10n.cancel),
          ),
          FilledButton.tonal(
            style: FilledButton.styleFrom(
              backgroundColor: Theme.of(context).colorScheme.errorContainer,
              foregroundColor: Theme.of(context).colorScheme.onErrorContainer,
            ),
            onPressed: () => Navigator.pop(context, true),
            child: Text(l10n.deleteChat),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;
    await NightdropScope.of(context).deleteChat(widget.contactId);
    if (mounted) Navigator.of(context).pop(); // back to the chat list
  }

  void _scrollToEnd() {
    void toBottom({bool animate = false}) {
      if (!_scroll.hasClients) return;
      final target = _scroll.position.maxScrollExtent;
      if (animate) {
        _scroll.animateTo(target,
            duration: const Duration(milliseconds: 200), curve: Curves.easeOut);
      } else {
        _scroll.jumpTo(target);
      }
    }

    // Scroll after layout, then settle again shortly after — tall items (images) finish
    // laying out asynchronously, so a single pass lands at the top of the new message.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted) return;
      toBottom(animate: true);
      // Held so dispose can cancel them. They used to be bare Future.delayed calls, which fire
      // after the screen is gone and reach for a disposed ScrollController — harmless only
      // because of the hasClients guard above, and enough to leave a test hanging on a pending
      // timer long after the widget it belonged to had been torn down.
      for (final ms in const [350, 800]) {
        _scrollTimers.add(Timer(Duration(milliseconds: ms), () {
          if (mounted) toBottom();
        }));
      }
      _scrollTimers.removeWhere((t) => !t.isActive);
    });
  }

  /// Edit one of our own messages (long-press on an eligible bubble). The core enforces
  /// the same rule as [Message.canEdit]; errors (e.g. window just closed) surface as a
  /// snackbar.
  Future<void> _editMessage(Message message) async {
    final l10n = AppLocalizations.of(context)!;
    final controller = TextEditingController(text: message.text);
    final newText = await showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        scrollable: true,
        title: Text(l10n.editMessageTitle),
        content: TextField(
          enableIMEPersonalizedLearning: false,
          controller: controller,
          autofocus: true,
          minLines: 1,
          maxLines: 5,
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: Text(l10n.cancel),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, controller.text),
            child: Text(l10n.save),
          ),
        ],
      ),
    );
    if (newText == null || !mounted) return;
    final trimmed = newText.trim();
    if (trimmed.isEmpty || trimmed == message.text) return;
    try {
      await NightdropScope.of(context)
          .editMessage(widget.contactId, message.msgId, trimmed);
    } catch (e) {
      _toast(l10n.couldNotEdit(e.toString()));
    }
  }

  /// Long-press menu for one of our own eligible messages: edit or unsend.
  Future<void> _showMessageMenu(Message message) async {
    final l10n = AppLocalizations.of(context)!;
    final action = await showModalBottomSheet<String>(
      context: context,
      builder: (context) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            ListTile(
              leading: const Icon(Icons.edit_outlined),
              title: Text(l10n.edit),
              onTap: () => Navigator.pop(context, 'edit'),
            ),
            ListTile(
              leading: const Icon(Icons.delete_outline),
              title: Text(l10n.deleteForEveryone),
              onTap: () => Navigator.pop(context, 'unsend'),
            ),
          ],
        ),
      ),
    );
    if (!mounted || action == null) return;
    if (action == 'edit') {
      await _editMessage(message);
    } else if (action == 'unsend') {
      await _unsendMessage(message);
    }
  }

  /// Unsend ("delete for both"). Confirms first, then asks the core to tombstone the message
  /// on both devices (recalling it from the relay if it hasn't been delivered yet).
  Future<void> _unsendMessage(Message message) async {
    final l10n = AppLocalizations.of(context)!;
    final confirm = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(l10n.deleteForEveryoneTitle),
        content: Text(l10n.unsendBody),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: Text(l10n.cancel),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: Text(l10n.delete),
          ),
        ],
      ),
    );
    if (confirm != true || !mounted) return;
    try {
      await NightdropScope.of(context)
          .unsendMessage(widget.contactId, message.msgId);
    } catch (e) {
      _toast(l10n.couldNotDelete(e.toString()));
    }
  }

  Future<void> _renameSelf(Contact contact) async {
    final l10n = AppLocalizations.of(context)!;
    final controller = TextEditingController(text: contact.myName);
    final name = await showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        scrollable: true,
        title: Text(l10n.yourNameInChat),
        content: TextField(
          enableIMEPersonalizedLearning: false,
          controller: controller,
          autofocus: true,
          decoration: const InputDecoration(hintText: kDefaultName),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: Text(l10n.cancel),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, controller.text),
            child: Text(l10n.save),
          ),
        ],
      ),
    );
    if (name != null && mounted) {
      NightdropScope.of(context).setMyNameInChat(widget.contactId, name);
    }
  }

  /// Name this contact, for your eyes only. Distinct from [_renameSelf], which announces *your*
  /// name to them: this one never leaves the device, because only you know that this identity key
  /// is the person you actually met.
  Future<void> _nameContact(Contact contact) async {
    final l10n = AppLocalizations.of(context)!;
    final controller = TextEditingController(text: contact.localName);
    final name = await showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        scrollable: true,
        title: Text(l10n.nameContactTitle),
        content: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(l10n.nameContactBody(contact.identityTag)),
            const SizedBox(height: 16),
            TextField(
              enableIMEPersonalizedLearning: false,
              controller: controller,
              autofocus: true,
              decoration: InputDecoration(hintText: contact.theirName),
            ),
          ],
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context),
            child: Text(l10n.cancel),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, controller.text),
            child: Text(l10n.save),
          ),
        ],
      ),
    );
    // Not disposed here: `showDialog` returns as the dialog *starts* to close, and its TextField is
    // still built through the exit animation. Disposing the controller now crashed the debug build
    // ("used after being disposed", then "_dependents.isEmpty"). Unreferenced, it is collected.
    if (name != null && mounted) {
      await NightdropScope.of(context).setLocalName(widget.contactId, name);
    }
  }

  /// Pick this chat's disappearing-messages timer. The choice is synced to the peer (both
  /// devices then delete messages older than the timer).
  Future<void> _pickDisappearing(Contact contact) async {
    final l10n = AppLocalizations.of(context)!;
    final options = <String, int>{
      l10n.disappearingOff: 0,
      l10n.disappearing1Hour: 3600,
      l10n.disappearing1Day: 86400,
      l10n.disappearing1Week: 604800,
    };
    final secs = await showModalBottomSheet<int>(
      context: context,
      builder: (context) => SafeArea(
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            ListTile(
              title: Text(l10n.disappearingMessages),
              subtitle: Text(l10n.disappearingSubtitle),
            ),
            for (final e in options.entries)
              ListTile(
                title: Text(e.key),
                trailing: contact.disappearingSecs == e.value
                    ? const Icon(Icons.check)
                    : null,
                onTap: () => Navigator.pop(context, e.value),
              ),
          ],
        ),
      ),
    );
    if (secs == null || !mounted || secs == contact.disappearingSecs) return;
    try {
      await NightdropScope.of(context).setDisappearing(widget.contactId, secs);
    } catch (e) {
      _toast(l10n.couldNotSetTimer(e.toString()));
    }
  }

  @override
  Widget build(BuildContext context) {
    final core = NightdropScope.of(context);
    final l10n = AppLocalizations.of(context)!;
    return ListenableBuilder(
      listenable: core,
      builder: (context, _) {
        final contact = _contact(core);
        _syncPeerBlock(_myBlock &&
            contact?.peerBlocksCapture == true &&
            contact?.captureOverride != true);
        // Ours is off (where it could have blocked): theirs alone blocks nothing here.
        final theirsOnly = !_myBlock && ScreenshotDetector.canBlockCapture;
        if (contact == null) {
          // The chat was deleted while open — leave the screen on the next frame.
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (mounted) Navigator.of(context).maybePop();
          });
          return const Scaffold(body: SizedBox.shrink());
        }
        final messages = core.messagesFor(widget.contactId);
        // Joiner-side short-code pairing: the core leaves an `await_approval` system notice until
        // the code provider accepts (or the first message arrives). Surface it as a persistent
        // banner rather than a scrollable line, and hide the raw notice from the list.
        final awaitingApproval =
            messages.any((m) => m.system && m.kind == 'await_approval');
        final visibleMessages = awaitingApproval
            ? messages
                .where((m) => !(m.system && m.kind == 'await_approval'))
                .toList()
            : messages;
        // Viewing the chat clears its unread badge (post-frame to avoid notifying mid-build).
        if (core.unreadCount(widget.contactId) > 0) {
          WidgetsBinding.instance.addPostFrameCallback((_) {
            if (mounted) core.markRead(widget.contactId);
          });
        }
        // Auto-scroll to the newest message whenever the count changes (new send/receive
        // or first open).
        if (messages.length != _lastCount) {
          _lastCount = messages.length;
          _scrollToEnd();
        }
        return Scaffold(
          appBar: AppBar(
            title: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Flexible(child: Text(contact.displayName)),
                    if (contact.showIdentityTag) ...[
                      const SizedBox(width: 6),
                      IdentityTag(tag: contact.identityTag),
                    ],
                    if (contact.verified) ...[
                      const SizedBox(width: 6),
                      Icon(Icons.verified_user,
                          semanticLabel: l10n.verified,
                          size: 16,
                          color: Theme.of(context).colorScheme.primary),
                    ],
                  ],
                ),
                Text(
                  shortId(contact.id),
                  style: const TextStyle(
                    fontSize: 11,
                    fontFamily: 'monospace',
                    fontWeight: FontWeight.normal,
                  ),
                ),
              ],
            ),
            // Only the two icons that show a setting's state stay in the bar; everything else is
            // in the overflow menu. Seven icons filled a phone's app bar edge to edge, and the
            // verify shield sat right beside Back, so reaching for Back opened the verify screen.
            // Verification state is still visible without it: the badge beside the name, and the
            // unverified banner (which opens the same screen).
            actions: [
              IconButton(
                tooltip: contact.remoteStorage
                    ? l10n.storedServerTooltipOn
                    : l10n.storedServerTooltipOff,
                icon: Icon(
                  contact.remoteStorage ? Icons.cloud : Icons.cloud_off,
                ),
                onPressed: () => _toggleRemoteStorage(contact),
              ),
              IconButton(
                tooltip: contact.disappearingSecs > 0
                    ? l10n.disappearingTooltipOn(
                        _disappearingLabel(contact.disappearingSecs))
                    : l10n.disappearingTooltipOff,
                icon: Icon(contact.disappearingSecs > 0
                    ? Icons.timer
                    : Icons.timer_off_outlined),
                onPressed: () => _pickDisappearing(contact),
              ),
              PopupMenuButton<String>(
                tooltip: l10n.more,
                onSelected: (v) {
                  switch (v) {
                    case 'verify':
                      Navigator.of(context).push(
                        MaterialPageRoute<void>(
                          builder: (_) => VerifyScreen(
                            contactId: contact.id,
                            name: contact.theirName,
                          ),
                        ),
                      );
                    case 'name':
                      _nameContact(contact);
                    case 'rename':
                      _renameSelf(contact);
                    case 'backup':
                      createAndSaveBackup(context, core,
                          contactId: widget.contactId);
                    case 'delete':
                      _confirmDelete(contact);
                    case 'capture':
                      _toggleCaptureOverride(contact);
                    case 'nearby':
                      _toggleNearby(contact);
                  }
                },
                itemBuilder: (context) => [
                  _menuItem('verify',
                      contact.verified
                          ? Icons.verified_user
                          : Icons.shield_outlined,
                      l10n.verifySafetyNumber),
                  _menuItem('name', Icons.drive_file_rename_outline,
                      l10n.nameContactTooltip),
                  _menuItem('rename', Icons.badge_outlined,
                      l10n.renameYourselfTooltip),
                  _menuItem('backup', Icons.save_alt, l10n.backUpThisChat),
                  // Their block is a request; overriding it here is the user's right (keeping
                  // evidence of abuse), and the contact is told.
                  if (contact.peerBlocksCapture == true &&
                      _myBlock &&
                      ScreenshotDetector.canBlockCapture)
                    _menuItem(
                        'capture',
                        contact.captureOverride
                            ? Icons.screenshot_monitor_outlined
                            : Icons.lock_open_outlined,
                        contact.captureOverride
                            ? l10n.captureOverrideOffMenu
                            : l10n.captureOverrideOnMenu),
                  if (!awaitingApproval)
                    _menuItem(
                        'nearby',
                        contact.nearby ? Icons.wifi_off : Icons.wifi,
                        contact.nearby ? l10n.nearbyOffMenu : l10n.nearbyOnMenu),
                  const PopupMenuDivider(),
                  _menuItem('delete', Icons.delete_outline,
                      l10n.deleteThisChatTooltip),
                ],
              ),
            ],
          ),
          body: Column(
            children: [
              if (awaitingApproval) const _AwaitingApprovalBanner(),
              // Nudge toward safety-number verification once the chat is live and still unverified.
              // Tapping opens the same VerifyScreen as the app-bar shield. Suppressed while awaiting
              // approval (nothing to verify yet).
              if (!awaitingApproval && !contact.verified)
                _UnverifiedBanner(
                  onVerify: () => Navigator.of(context).push(
                    MaterialPageRoute<void>(
                      builder: (_) => VerifyScreen(
                        contactId: contact.id,
                        name: contact.theirName,
                      ),
                    ),
                  ),
                ),
              if (contact.remoteStorage)
                _RemoteStorageBanner(healthy: contact.remoteStorageHealthy),
              if (contact.peerBackedUp) const _PeerBackupBanner(),
              // Shown to the SENDER, and only when the peer has actually said so. A null here
              // means "they have not told us" and deliberately shows nothing — claiming either
              // answer without evidence is worse than staying quiet.
              if (contact.peerCapturesSilent == true) const _PeerCapturesSilentBanner(),
              // Their "Block screenshots": this app blocks captures while their chat is open
              // (see _syncPeerBlock), or says it cannot where the platform has no way to.
              if (contact.peerBlocksCapture == true)
                _CompactNotice(
                  icon: contact.captureOverride
                      ? Icons.lock_open_outlined
                      : Icons.screenshot_monitor_outlined,
                  summary: theirsOnly
                      ? l10n.peerBlocksCaptureOffSummary
                      : contact.captureOverride && ScreenshotDetector.canBlockCapture
                      ? l10n.captureOverrideSummary
                      : switch (ScreenshotDetector.blockKind) {
                          CaptureBlock.full => l10n.peerBlocksCaptureSummary,
                          CaptureBlock.recordingOnly => l10n.peerBlocksCaptureRecordingSummary,
                          _ => l10n.peerBlocksCaptureUnenforcedSummary,
                        },
                  detail: theirsOnly
                      ? l10n.peerBlocksCaptureOffBanner
                      : contact.captureOverride && ScreenshotDetector.canBlockCapture
                      ? l10n.captureOverrideBanner
                      : switch (ScreenshotDetector.blockKind) {
                          CaptureBlock.full => l10n.peerBlocksCaptureBanner,
                          CaptureBlock.recordingOnly => l10n.peerBlocksCaptureRecordingBanner,
                          CaptureBlock.partial => l10n.peerBlocksCapturePartialBanner,
                          CaptureBlock.none => l10n.peerBlocksCaptureUnenforcedBanner,
                        },
                ),
              // Nearby: a banner whenever either side has it on (docs/design/nearby.md §3).
              if (contact.nearby || contact.peerNearby)
                _CompactNotice(
                  icon: contact.nearbyConnected ? Icons.wifi : Icons.wifi_find,
                  summary: !contact.nearby
                      ? l10n.nearbyAskedSummary
                      : !contact.peerNearby
                          ? l10n.nearbyWaitingSummary
                          : contact.nearbyConnected
                              ? l10n.nearbyConnectedSummary
                              : l10n.nearbyApartSummary,
                  detail: !contact.nearby
                      ? l10n.nearbyAskedBanner
                      : !contact.peerNearby
                          ? l10n.nearbyWaitingBanner
                          : contact.nearbyConnected
                              ? l10n.nearbyConnectedBanner
                              : l10n.nearbyApartBanner,
                ),
              // 0.2 cannot talk to 0.1 at all; that notice replaces the older mailbox one.
              if (contact.peerOutdated)
                _CompactNotice(
                  icon: Icons.system_update_outlined,
                  summary: l10n.chatPeerOutdatedSummary(contact.displayName),
                  detail: l10n.chatPeerOutdated(contact.displayName),
                )
              else if (contact.peerOnOldVersion)
                const _PeerOnOldVersionBanner(),
              // Where messages to them go, when it is not a relay (`optional-relay.md` §3).
              // Unknown is ordinary while a request awaits approval, so said only after.
              if (contact.peerDirectOnly)
                _CompactNotice(
                  icon: Icons.wifi_tethering_off,
                  summary: l10n.chatPeerDirectOnlySummary(contact.displayName),
                  detail: l10n.chatPeerDirectOnly(contact.displayName),
                )
              else if (contact.peerRelayState == 'unknown' && !awaitingApproval)
                _CompactNotice(
                  icon: Icons.hourglass_empty,
                  summary: l10n.chatPeerRelaysUnknownSummary(contact.displayName),
                  detail: l10n.chatPeerRelaysUnknown(contact.displayName),
                ),
              if (_directOnly)
                _CompactNotice(
                  icon: Icons.wifi_tethering_off,
                  summary: l10n.chatSelfDirectOnlySummary,
                  detail: l10n.chatSelfDirectOnly,
                ),
              _SilenceBanner(lastSeenSecs: contact.lastSeenSecs),
              Expanded(
                child: visibleMessages.isEmpty
                    ? Center(child: Text(l10n.sayHi))
                    : ListView.builder(
                        controller: _scroll,
                        padding: const EdgeInsets.all(12),
                        itemCount: visibleMessages.length,
                        itemBuilder: (context, i) {
                          final m = visibleMessages[i];
                          final row = m.system
                              ? _SystemNotice(text: m.text)
                              : _Bubble(
                                  message: m,
                                  senderName: m.fromMe
                                      ? contact.myName
                                      : contact.theirName,
                                  peerName: contact.displayName,
                                  // Right-click (desktop) or long-press (mobile) own recent/
                                  // queued text to edit or unsend it.
                                  onLongPress: m.canEdit
                                      ? () => _showMessageMenu(m)
                                      : null,
                                  onReveal: m.isBurnHidden && !m.fromMe
                                      ? () => NightdropScope.of(context)
                                          .markBurnViewed(
                                              widget.contactId, m.burnId)
                                      : null,
                                );
                          // A day separator above the first message of each calendar day
                          // (skipping messages with no real timestamp — pre-timestamp history).
                          final prev = i > 0 ? visibleMessages[i - 1] : null;
                          final showDay = _hasTime(m.at) &&
                              (prev == null || !_sameDay(prev.at, m.at));
                          if (!showDay) return row;
                          return Column(
                            crossAxisAlignment: CrossAxisAlignment.stretch,
                            children: [_DaySeparator(day: m.at), row],
                          );
                        },
                      ),
              ),
              _Composer(
                controller: _input,
                onSend: _send,
              onBurn: _offerBurn,
              onBurnAttach: _offerBurnMedia,
                onAttach: _attachMedia,
                onPaste: _paste,
              ),
            ],
          ),
        );
      },
    );
  }
}

/// Persistent warning shown to BOTH parties while server storage is active (§6). When
/// [healthy] is false the last send couldn't reach a relay to store its copy, so the banner
/// switches to an error tone and says recent messages weren't stored server-side.
class _RemoteStorageBanner extends StatelessWidget {
  const _RemoteStorageBanner({this.healthy = true});

  final bool healthy;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final bg = healthy ? scheme.tertiaryContainer : scheme.errorContainer;
    final fg = healthy ? scheme.onTertiaryContainer : scheme.onErrorContainer;
    return Container(
      width: double.infinity,
      color: bg,
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
      child: Row(
        children: [
          Icon(healthy ? Icons.cloud : Icons.cloud_off, size: 18, color: fg),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              healthy
                  ? AppLocalizations.of(context)!.remoteStorageBannerHealthy
                  : AppLocalizations.of(context)!.remoteStorageBannerUnhealthy,
              style: TextStyle(color: fg, fontSize: 12.5),
            ),
          ),
        ],
      ),
    );
  }
}

/// Persistent transparency warning that the peer keeps a Full backup of this chat (#7), so
/// messages sent here may persist in the other person's backup. Mirrors the server-storage
/// banner — a signal the invariant treats like remote storage.

/// "No sign of them" — shown when nothing authenticated has arrived from this peer for a fortnight.
///
/// This is what stands in for a duress-wipe notice, which **cannot exist**: the wipe runs with no
/// store key, so there is no ratchet state to authenticate a "chat deleted" frame with
/// (`docs/design/duress-wipe.md` §5). See `docs/design/silence-detection.md`.
///
/// It reports **silence, never a cause.** A wiped identity, a seized phone, a lost phone and a
/// holiday look identical from here. The vagueness is deliberate: a message that said "they wiped"
/// would be a record on this device that someone used an anti-forensics feature. The wording must
/// stay observational for that reason — don't "improve" it into a diagnosis.
class _SilenceBanner extends StatelessWidget {
  const _SilenceBanner({required this.lastSeenSecs});

  /// Unix seconds of the last authenticated contact; 0 = no reading yet (never "silent").
  final int lastSeenSecs;

  /// Clear of ordinary life — a long weekend, a holiday, a few days on a flat phone — while still
  /// arriving long after the relay's 24h store-and-forward horizon has passed.
  static const _threshold = Duration(days: 14);

  @override
  Widget build(BuildContext context) {
    if (lastSeenSecs <= 0) return const SizedBox.shrink();
    final since = DateTime.now().difference(
      DateTime.fromMillisecondsSinceEpoch(lastSeenSecs * 1000),
    );
    if (since < _threshold) return const SizedBox.shrink();

    final scheme = Theme.of(context).colorScheme;
    return Container(
      width: double.infinity,
      color: scheme.surfaceContainerHighest,
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 9),
      child: Row(
        children: [
          Icon(Icons.schedule, size: 18, color: scheme.onSurfaceVariant),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              AppLocalizations.of(context)!.silenceBanner(since.inDays),
              style: TextStyle(color: scheme.onSurfaceVariant, fontSize: 12.5),
            ),
          ),
        ],
      ),
    );
  }
}

/// Subtle, tappable nudge shown on an unverified chat. Verification (comparing the safety number
/// out-of-band) is what actually rules out a MITM on pairing, but it's easy to skip — so we keep a
/// low-key reminder in front of the user until they verify. Tap → [VerifyScreen].
class _UnverifiedBanner extends StatelessWidget {
  const _UnverifiedBanner({required this.onVerify});

  final VoidCallback onVerify;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Material(
      color: scheme.surfaceContainerHighest,
      child: InkWell(
        onTap: onVerify,
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 9),
          child: Row(
            children: [
              Icon(Icons.shield_outlined,
                  size: 18, color: scheme.onSurfaceVariant),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  AppLocalizations.of(context)!.unverifiedBannerBody,
                  style:
                      TextStyle(color: scheme.onSurfaceVariant, fontSize: 12.5),
                ),
              ),
              const SizedBox(width: 8),
              Text(
                AppLocalizations.of(context)!.verify,
                style: TextStyle(
                  color: scheme.primary,
                  fontSize: 12.5,
                  fontWeight: FontWeight.w600,
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// A persistent notice that takes one line until tapped, then shows its full explanation. For the
/// informational peer notices below: they must stay visible for the life of the chat, but two or
/// three full paragraphs stacked above the messages left almost no room to read the chat.
class _CompactNotice extends StatefulWidget {
  const _CompactNotice({
    required this.icon,
    required this.summary,
    required this.detail,
  });

  final IconData icon;
  final String summary;
  final String detail;

  @override
  State<_CompactNotice> createState() => _CompactNoticeState();
}

class _CompactNoticeState extends State<_CompactNotice> {
  bool _open = false;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final color = scheme.onSecondaryContainer;
    return Material(
      color: scheme.secondaryContainer,
      child: InkWell(
        onTap: () => setState(() => _open = !_open),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 6),
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Icon(widget.icon, size: 16, color: color),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  _open ? widget.detail : widget.summary,
                  maxLines: _open ? null : 1,
                  overflow: _open ? null : TextOverflow.ellipsis,
                  style: TextStyle(color: color, fontSize: 12.5),
                ),
              ),
              Icon(_open ? Icons.expand_less : Icons.expand_more,
                  size: 16, color: color),
            ],
          ),
        ),
      ),
    );
  }
}

/// "Screenshots here are silent" — a property of the PEER's device, shown to the person deciding
/// what to send. They already know when they screenshot; what they cannot otherwise know is that
/// the other end raises no notice, which makes the peer's silence meaningless.
class _PeerCapturesSilentBanner extends StatelessWidget {
  const _PeerCapturesSilentBanner();

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    return _CompactNotice(
      icon: Icons.no_photography_outlined,
      summary: l10n.peerCapturesSilentSummary,
      detail: l10n.peerCapturesSilentBanner,
    );
  }
}

/// "This person is on an older version" (`mailbox-handles.md` §5.4). The design wants the notice on
/// both sides, but the side that can act is running a build that cannot show it — so it is shown
/// here, worded to be passed on.
class _PeerOnOldVersionBanner extends StatelessWidget {
  const _PeerOnOldVersionBanner();

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    return _CompactNotice(
      icon: Icons.system_update_outlined,
      summary: l10n.peerOnOldVersionSummary,
      detail: l10n.peerOnOldVersionBanner,
    );
  }
}

class _PeerBackupBanner extends StatelessWidget {
  const _PeerBackupBanner();

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Container(
      width: double.infinity,
      color: scheme.secondaryContainer,
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
      child: Row(
        children: [
          Icon(Icons.inventory_2_outlined,
              size: 18, color: scheme.onSecondaryContainer),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              AppLocalizations.of(context)!.peerBackupBanner,
              style:
                  TextStyle(color: scheme.onSecondaryContainer, fontSize: 12.5),
            ),
          ),
        ],
      ),
    );
  }
}

/// Persistent status shown to the **joiner** after short-code pairing, until the code provider
/// accepts the chat (§5). Driven by the core's `await_approval` notice, which it clears on the
/// approval signal or the first received message — so this banner disappears exactly when the
/// chat goes live. Messages typed meanwhile still send (queued) but aren't delivered until then.
class _AwaitingApprovalBanner extends StatelessWidget {
  const _AwaitingApprovalBanner();

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Container(
      width: double.infinity,
      color: scheme.tertiaryContainer,
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
      child: Row(
        children: [
          SizedBox(
            width: 16,
            height: 16,
            child: CircularProgressIndicator(
              strokeWidth: 2,
              color: scheme.onTertiaryContainer,
            ),
          ),
          const SizedBox(width: 10),
          Expanded(
            child: Text(
              AppLocalizations.of(context)!.awaitingApprovalBanner,
              style:
                  TextStyle(color: scheme.onTertiaryContainer, fontSize: 12.5),
            ),
          ),
        ],
      ),
    );
  }
}

/// A centered, unobtrusive system notice (chat deleted / approved / code reused).
class _SystemNotice extends StatelessWidget {
  const _SystemNotice({required this.text});

  final String text;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Container(
      margin: const EdgeInsets.symmetric(vertical: 8, horizontal: 24),
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
      decoration: BoxDecoration(
        color: scheme.surfaceContainerHighest,
        borderRadius: BorderRadius.circular(12),
      ),
      child: Text(
        text,
        textAlign: TextAlign.center,
        style: TextStyle(
          color: scheme.onSurfaceVariant,
          fontSize: 12.5,
          fontStyle: FontStyle.italic,
        ),
      ),
    );
  }
}

class _Bubble extends StatelessWidget {
  const _Bubble(
      {required this.message,
      required this.senderName,
      required this.peerName,
      this.onLongPress,
      this.onReveal});

  final Message message;
  final String senderName;

  /// The contact, as the user knows them: named in "Waiting for … to come online".
  final String peerName;

  /// Called when the recipient taps a blurred burn message to reveal it. Starts the countdown.
  final VoidCallback? onReveal;

  /// Non-null when this message has long-press actions (own text, within the window or
  /// still queued) — opens the edit / delete menu.
  final VoidCallback? onLongPress;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final l10n = AppLocalizations.of(context)!;
    final mine = message.fromMe;
    return Align(
      alignment: mine ? Alignment.centerRight : Alignment.centerLeft,
      // Faded while the message is still being sent (not delivered yet).
      child: GestureDetector(
        onLongPress: onLongPress,
        child: Opacity(
          opacity: message.sending ? 0.55 : 1,
          child: Container(
            margin: const EdgeInsets.symmetric(vertical: 4),
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
            constraints: const BoxConstraints(maxWidth: 320),
            decoration: BoxDecoration(
              color: mine ? scheme.primary : scheme.surfaceContainerHighest,
              borderRadius: BorderRadius.circular(16),
            ),
            child: Column(
              crossAxisAlignment:
                  mine ? CrossAxisAlignment.end : CrossAxisAlignment.start,
              children: [
                Text(
                  senderName,
                  style: TextStyle(
                    fontSize: 11,
                    color: (mine ? scheme.onPrimary : scheme.onSurfaceVariant)
                        .withValues(alpha: 0.7),
                  ),
                ),
                const SizedBox(height: 2),
                if (message.isDeleted || message.isBurnExpired)
                  Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Icon(
                          message.isBurnExpired
                              ? Icons.local_fire_department_outlined
                              : Icons.block,
                          size: 13,
                          color: (mine ? scheme.onPrimary : scheme.onSurface)
                              .withValues(alpha: 0.6)),
                      const SizedBox(width: 5),
                      // Flexible: the burn marker is long enough to overflow a narrow bubble.
                      Flexible(
                        child: Text(
                          message.isBurnExpired
                              ? l10n.burnExpiredUnopened
                              : l10n.messageDeleted,
                          style: TextStyle(
                            fontStyle: FontStyle.italic,
                            color: (mine ? scheme.onPrimary : scheme.onSurface)
                                .withValues(alpha: 0.6),
                          ),
                        ),
                      ),
                    ],
                  )
                else if (message.burnSecs > 0)
                  _BurnBody(
                    message: message,
                    mine: mine,
                    onReveal: onReveal,
                  )
                else if (message.isText)
                  Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Flexible(
                        child: Text(
                          message.text,
                          style: TextStyle(
                              color:
                                  mine ? scheme.onPrimary : scheme.onSurface),
                        ),
                      ),
                      if (message.sending) ...[
                        const SizedBox(width: 6),
                        Icon(Icons.schedule,
                            size: 12,
                            color: (mine ? scheme.onPrimary : scheme.onSurface)
                                .withValues(alpha: 0.7)),
                      ],
                    ],
                  )
                else
                  _MediaContent(message: message, mine: mine),
                // "edited" tag once a sender edit replaced the text.
                if (message.edited) ...[
                  const SizedBox(height: 2),
                  Text(
                    l10n.editedTag,
                    style: TextStyle(
                      fontSize: 10,
                      fontStyle: FontStyle.italic,
                      color: (mine ? scheme.onPrimary : scheme.onSurfaceVariant)
                          .withValues(alpha: 0.7),
                    ),
                  ),
                ],
                // Sender delivery status: held on the relay, delivered, or expired unread.
                // "sent" is included deliberately: rendering nothing for it made a message only
                // handed to the peer's onion look identical to one they had received, so a message
                // lost in flight could not be told apart. It reads "Sent" until their device
                // confirms that exact message, and only then "Delivered".
                if (mine &&
                    !message.sending &&
                    (message.delivery == 'queued' ||
                        message.delivery == 'waiting' ||
                        message.delivery == 'update' ||
                        message.delivery == 'sent' ||
                        message.delivery == 'delivered' ||
                        message.delivery == 'expired')) ...[
                  const SizedBox(height: 3),
                  Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Icon(
                        switch (message.delivery) {
                          'queued' => Icons.cloud_upload_outlined,
                          'waiting' => Icons.hourglass_empty,
                          'update' => Icons.system_update_outlined,
                          'expired' => Icons.error_outline,
                          // Deliberately not a tick. A tick reads as "done", and this state means
                          // only that the peer's onion answered — the message can still be lost
                          // there. The core puts a relay copy behind it if no receipt names it, so
                          // this resolves on its own to "Held for delivery" and then "Delivered".
                          'sent' => Icons.schedule,
                          _ => Icons.done_all,
                        },
                        size: 12,
                        color: scheme.onPrimary.withValues(alpha: 0.75),
                      ),
                      const SizedBox(width: 4),
                      // Flexible: "Waiting for {name} to come online" is often wider than a short
                      // message, and must wrap rather than overflow the bubble.
                      Flexible(
                          child: Text(
                        switch (message.delivery) {
                          'queued' => l10n.deliveryHeld,
                          'waiting' => l10n.deliveryWaiting(peerName),
                          'update' => l10n.deliveryUpdate(peerName),
                          'expired' => l10n.deliveryExpired,
                          'sent' => l10n.deliverySent,
                          _ => l10n.deliveryDelivered,
                        },
                        style: TextStyle(
                            fontSize: 10.5,
                            color: scheme.onPrimary.withValues(alpha: 0.75)),
                      )),
                    ],
                  ),
                ],
                // Message time (local clock). Omitted for pre-timestamp history (at == 0).
                if (_hasTime(message.at)) ...[
                  const SizedBox(height: 2),
                  Text(
                    _formatTime(message.at),
                    style: TextStyle(
                      fontSize: 10,
                      color: (mine ? scheme.onPrimary : scheme.onSurfaceVariant)
                          .withValues(alpha: 0.6),
                    ),
                  ),
                ],
              ],
            ),
          ),
        ),
      ),
    );
  }
}

/// A centered date chip separating messages from different calendar days.
class _DaySeparator extends StatelessWidget {
  const _DaySeparator({required this.day});

  final DateTime day;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Center(
      child: Container(
        margin: const EdgeInsets.symmetric(vertical: 10),
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 4),
        decoration: BoxDecoration(
          color: scheme.surfaceContainerHighest,
          borderRadius: BorderRadius.circular(12),
        ),
        child: Text(
          _dayLabel(day),
          style: TextStyle(
            fontSize: 11.5,
            color: scheme.onSurfaceVariant,
            fontWeight: FontWeight.w500,
          ),
        ),
      ),
    );
  }
}

/// Messages persisted before timestamps existed carry `at == 0` (epoch); treat those as
/// having no known time so we don't render a "1970" label.
bool _hasTime(DateTime at) => at.toUtc().year > 2000;

bool _sameDay(DateTime a, DateTime b) {
  final la = a.toLocal();
  final lb = b.toLocal();
  return la.year == lb.year && la.month == lb.month && la.day == lb.day;
}

/// A compact label for a disappearing-messages timer, e.g. "1h", "1d", "1w".
String _disappearingLabel(int secs) {
  if (secs <= 0) return 'off';
  if (secs % 604800 == 0) return '${secs ~/ 604800}w';
  if (secs % 86400 == 0) return '${secs ~/ 86400}d';
  if (secs % 3600 == 0) return '${secs ~/ 3600}h';
  if (secs % 60 == 0) return '${secs ~/ 60}m';
  return '${secs}s';
}

/// A 12-hour local clock time, e.g. "3:45 PM" (no `intl` dependency).
String _formatTime(DateTime at) {
  final t = at.toLocal();
  final hour12 = t.hour % 12 == 0 ? 12 : t.hour % 12;
  final minute = t.minute.toString().padLeft(2, '0');
  return '$hour12:$minute ${t.hour < 12 ? 'AM' : 'PM'}';
}

/// "Today" / "Yesterday" / "Jul 8" (adding the year only when it differs from now).
String _dayLabel(DateTime at) {
  const months = [
    'Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun',
    'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec' //
  ];
  final now = DateTime.now();
  final t = at.toLocal();
  final day = DateTime(t.year, t.month, t.day);
  final today = DateTime(now.year, now.month, now.day);
  final diff = today.difference(day).inDays;
  if (diff == 0) return 'Today';
  if (diff == 1) return 'Yesterday';
  final year = t.year == now.year ? '' : ', ${t.year}';
  return '${months[t.month - 1]} ${t.day}$year';
}

/// Renders an attachment inside a bubble: images show as a fixed cropped thumbnail (tap to
/// expand fullscreen); videos/other files show a tappable tile that opens in the system
/// player. While uploading, an optimistic preview is shown with a spinner overlay.
class _MediaContent extends StatelessWidget {
  const _MediaContent({required this.message, required this.mine});

  final Message message;
  final bool mine;

  static const double _thumbW = 220;
  static const double _thumbH = 160;

  // Decrypted bytes/temp-file paths are memoized in the process-wide [MediaCache] so a
  // rebuild (e.g. sending another image) doesn't re-fetch every image and flash its
  // spinner. The cache is wiped on logout so no plaintext outlives the identity.

  /// Bytes for display: the optimistic local copy if present, else decrypted from the core
  /// (memoized by media id). Captures the core, not the BuildContext, so the cached future
  /// stays valid across rebuilds.
  Future<Uint8List> _bytes(BuildContext context) {
    final local = message.localBytes;
    if (local != null) return Future.value(Uint8List.fromList(local));
    final core = NightdropScope.of(context);
    return MediaCache.bytes.putIfAbsent(
      message.mediaId,
      () async => Uint8List.fromList(await core.mediaBytes(message.mediaId)),
    );
  }

  /// Decrypt the attachment to a temp file once; subsequent calls reuse the same future,
  /// so a video pre-warmed when its bubble scrolled into view opens near-instantly on tap.
  Future<String> _fileFuture(BuildContext context) {
    final core = NightdropScope.of(context);
    // No extension from here: the mime is the contact's claim, and naming the file after it let
    // a contact choose how the OS opened it (.bat ran on Windows; .html/.m3u fetched over
    // clearnet). The core names the file from its own bytes and refuses anything that is not a
    // known video container (core/src/node/media_kind.rs).
    return MediaCache.files.putIfAbsent(
      message.mediaId,
      () => core.mediaToFile(message.mediaId, ''),
    );
  }

  Future<void> _openExternally(BuildContext context) async {
    final l10n = AppLocalizations.of(context)!;
    try {
      final path =
          await _fileFuture(context); // usually already decrypted (pre-warmed)
      final result = await OpenFilex.open(path);
      if (result.type != ResultType.done && context.mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
          SnackBar(content: Text(l10n.couldNotOpenFile(result.message))),
        );
      }
    } catch (e) {
      if (context.mounted) {
        ScaffoldMessenger.of(context).showSnackBar(
            SnackBar(content: Text(l10n.couldNotOpen(e.toString()))));
      }
    }
  }

  void _expand(BuildContext context) {
    final bytesFuture = _bytes(context);
    Navigator.of(context).push(MaterialPageRoute<void>(
      builder: (_) => _ImageViewer(
          bytes: bytesFuture, title: formatBytes(message.mediaSize)),
    ));
  }

  /// A video's preview-frame bytes (optimistic local copy, else the sealed thumbnail), or
  /// null if there's no thumbnail to show.
  Future<Uint8List>? _thumbBytes(BuildContext context) {
    final local = message.localBytes;
    if (local != null) return Future.value(Uint8List.fromList(local));
    if (message.thumbId.isEmpty) return null;
    final core = NightdropScope.of(context);
    return MediaCache.bytes.putIfAbsent(
      'thumb:${message.thumbId}',
      () async => Uint8List.fromList(await core.mediaBytes(message.thumbId)),
    );
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final l10n = AppLocalizations.of(context)!;
    final onColor = mine ? scheme.onPrimary : scheme.onSurface;
    final sizeLabel = formatBytes(message.mediaSize);
    final faint = onColor.withValues(alpha: 0.7);

    if (message.isImage) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: [
          ClipRRect(
            borderRadius: BorderRadius.circular(10),
            child: SizedBox(
              width: _thumbW,
              height: _thumbH,
              child: Stack(
                fit: StackFit.expand,
                children: [
                  FutureBuilder<Uint8List>(
                    future: _bytes(context),
                    builder: (context, snap) {
                      if (snap.connectionState != ConnectionState.done) {
                        return const ColoredBox(
                          color: Colors.black26,
                          child: Center(child: CircularProgressIndicator()),
                        );
                      }
                      if (snap.hasError || snap.data == null) {
                        return ColoredBox(
                          color: Colors.black26,
                          child: Center(child: Text(l10n.imageUnavailable)),
                        );
                      }
                      return GestureDetector(
                        onTap: message.sending ? null : () => _expand(context),
                        // Cropped to the thumbnail box so a tall image can't blow up the
                        // bubble. cacheWidth decodes at ~2x the box (crisp on hi-dpi)
                        // instead of rasterizing the full-resolution photo per bubble.
                        child: Image.memory(snap.data!,
                            fit: BoxFit.cover,
                            cacheWidth: (_thumbW * 2).round()),
                      );
                    },
                  ),
                  if (message.sending) const _UploadingOverlay(),
                ],
              ),
            ),
          ),
          const SizedBox(height: 4),
          Text(
            message.sending
                ? l10n.mediaImageSending(sizeLabel)
                : l10n.mediaImage(sizeLabel),
            style: TextStyle(fontSize: 11, color: faint),
          ),
        ],
      );
    }

    // Video. Show its thumbnail (if any) with a play/spinner overlay; while the payload is
    // still in flight (sending or incoming) it can't be opened yet.
    final inFlight = message.sending || message.receiving;
    final arrived = message.mediaId.isNotEmpty;
    final status = message.sending
        ? l10n.mediaStatusSending
        : (message.receiving
            ? l10n.mediaStatusIncoming
            : l10n.mediaStatusTapToPlay);
    final thumbFuture = message.isVideo ? _thumbBytes(context) : null;
    // Pre-warm: start decrypting to a temp file now (the bubble is in view) so the system
    // player launches almost immediately when tapped.
    // A refused (non-video) attachment fails here and again, with a message, on tap.
    if (message.isVideo && arrived && !inFlight) {
      _fileFuture(context).ignore();
    }

    if (message.isVideo && thumbFuture != null) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: [
          ClipRRect(
            borderRadius: BorderRadius.circular(10),
            child: SizedBox(
              width: _thumbW,
              height: _thumbH,
              child: Stack(
                fit: StackFit.expand,
                children: [
                  FutureBuilder<Uint8List>(
                    future: thumbFuture,
                    builder: (context, snap) =>
                        (snap.connectionState == ConnectionState.done &&
                                snap.data != null)
                            ? Image.memory(snap.data!,
                                fit: BoxFit.cover,
                                cacheWidth: (_thumbW * 2).round())
                            : const ColoredBox(color: Colors.black38),
                  ),
                  const DecoratedBox(
                      decoration: BoxDecoration(color: Colors.black26)),
                  Center(
                    child: inFlight
                        ? const SizedBox(
                            width: 34,
                            height: 34,
                            child: CircularProgressIndicator(
                                strokeWidth: 3, color: Colors.white),
                          )
                        : const Icon(Icons.play_circle_fill,
                            color: Colors.white, size: 52),
                  ),
                  Positioned(
                    left: 6,
                    bottom: 6,
                    child: GestureDetector(
                      onTap: (arrived && !inFlight)
                          ? () => _openExternally(context)
                          : null,
                      child: Container(
                        padding: const EdgeInsets.symmetric(
                            horizontal: 6, vertical: 2),
                        decoration: BoxDecoration(
                          color: Colors.black54,
                          borderRadius: BorderRadius.circular(6),
                        ),
                        child: Text('🎬 $sizeLabel • $status',
                            style: const TextStyle(
                                color: Colors.white, fontSize: 11)),
                      ),
                    ),
                  ),
                  if (arrived && !inFlight)
                    Positioned.fill(
                      child: GestureDetector(
                        behavior: HitTestBehavior.translucent,
                        onTap: () => _openExternally(context),
                      ),
                    ),
                ],
              ),
            ),
          ),
        ],
      );
    }

    // Video without a thumbnail, or a generic file: a tappable tile.
    return InkWell(
      onTap: (arrived && !inFlight) ? () => _openExternally(context) : null,
      child: Row(
        mainAxisSize: MainAxisSize.min,
        children: [
          inFlight
              ? SizedBox(
                  width: 36,
                  height: 36,
                  child: Center(
                    child: SizedBox(
                      width: 22,
                      height: 22,
                      child: CircularProgressIndicator(
                          strokeWidth: 2, color: onColor),
                    ),
                  ),
                )
              : Icon(
                  message.isVideo
                      ? Icons.play_circle_fill
                      : Icons.insert_drive_file,
                  color: onColor,
                  size: 36),
          const SizedBox(width: 10),
          Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(message.isVideo ? l10n.video : l10n.file,
                  style:
                      TextStyle(color: onColor, fontWeight: FontWeight.w600)),
              Text('$sizeLabel • $status',
                  style: TextStyle(fontSize: 11, color: faint)),
            ],
          ),
        ],
      ),
    );
  }
}

/// Translucent spinner overlay shown over a media preview while it uploads.
class _UploadingOverlay extends StatelessWidget {
  const _UploadingOverlay();

  @override
  Widget build(BuildContext context) {
    return const DecoratedBox(
      decoration: BoxDecoration(color: Colors.black45),
      child: Center(
        child: SizedBox(
          width: 30,
          height: 30,
          child: CircularProgressIndicator(strokeWidth: 3, color: Colors.white),
        ),
      ),
    );
  }
}

/// Fullscreen, pinch-to-zoom image viewer opened by tapping a thumbnail.
class _ImageViewer extends StatelessWidget {
  const _ImageViewer({required this.bytes, required this.title});

  final Future<Uint8List> bytes;
  final String title;

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      backgroundColor: Colors.black,
      appBar: AppBar(
        backgroundColor: Colors.black,
        foregroundColor: Colors.white,
        title: Text(title),
      ),
      body: Center(
        child: FutureBuilder<Uint8List>(
          future: bytes,
          builder: (context, snap) {
            if (snap.connectionState != ConnectionState.done) {
              return const CircularProgressIndicator();
            }
            if (snap.hasError || snap.data == null) {
              return Text(AppLocalizations.of(context)!.imageUnavailable,
                  style: const TextStyle(color: Colors.white));
            }
            // Decoded at no more than twice the screen's size (never upscaled): a picture is at
            // most 1600 px from a current sender, and this bounds what any older or hostile one
            // can make the decoder allocate.
            final view = MediaQuery.sizeOf(context);
            final dpr = MediaQuery.devicePixelRatioOf(context);
            return InteractiveViewer(
              maxScale: 5,
              child: Image.memory(snap.data!,
                  fit: BoxFit.contain,
                  cacheWidth: (view.longestSide * dpr * 2).round()),
            );
          },
        ),
      ),
    );
  }
}

class _Composer extends StatelessWidget {
  const _Composer({
    required this.controller,
    required this.onSend,
    required this.onBurn,
    required this.onAttach,
    required this.onBurnAttach,
    required this.onPaste,
  });

  final TextEditingController controller;
  final Future<void> Function() onSend;

  /// Long-press (or right-click) the send button: offer to send this one message as a burn
  /// message. Deliberately *not* a mode — a plain tap on send is always an ordinary message, so
  /// nothing can be burned by forgetting that a toggle was left on, and nothing can be sent in
  /// the clear by forgetting it was left off.
  final Future<void> Function(Offset position) onBurn;
  final Future<void> Function() onAttach;

  /// Long-press / right-click the attach button: send the attachment as a burn message.
  final Future<void> Function(Offset position) onBurnAttach;
  final Future<void> Function() onPaste;

  @override
  Widget build(BuildContext context) {
    final l10n = AppLocalizations.of(context)!;
    return SafeArea(
      top: false,
      child: Padding(
        padding: const EdgeInsets.all(8),
        child: Row(
          children: [
            Builder(builder: (context) {
              Future<void> open() async {
                final box = context.findRenderObject() as RenderBox?;
                final origin = box == null
                    ? Offset.zero
                    : box.localToGlobal(box.size.center(Offset.zero));
                await onBurnAttach(origin);
              }

              // The tooltip may not trigger on long-press: a Tooltip wins that gesture on touch,
              // and the burn menu would never open on phones. Manual trigger keeps its hover text
              // and screen-reader label.
              return Tooltip(
                message: l10n.attachImageOrVideo,
                triggerMode: TooltipTriggerMode.manual,
                child: GestureDetector(
                  onLongPress: open,
                  onSecondaryTap: open,
                  child: IconButton(
                    icon: const Icon(Icons.attach_file),
                    onPressed: onAttach,
                  ),
                ),
              );
            }),
            IconButton(
              tooltip: l10n.pasteText,
              icon: const Icon(Icons.content_paste),
              onPressed: onPaste,
            ),
            Expanded(
              child: TextField(
                enableIMEPersonalizedLearning: false,
                controller: controller,
                minLines: 1,
                maxLines: 4,
                textInputAction: TextInputAction.send,
                onSubmitted: (_) => onSend(),
                decoration: InputDecoration(
                  hintText: l10n.messageHint,
                  border: const OutlineInputBorder(),
                  contentPadding:
                      const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
                ),
              ),
            ),
            const SizedBox(width: 8),
            Builder(builder: (context) {
              // Long-press covers touch AND a held mouse button; onSecondaryTap covers the
              // right-click a desktop user will reach for first. Both, because supporting only
              // one leaves half the platforms without a discoverable route to the feature.
              Future<void> open() async {
                final box = context.findRenderObject() as RenderBox?;
                final origin = box == null
                    ? Offset.zero
                    : box.localToGlobal(box.size.center(Offset.zero));
                await onBurn(origin);
              }

              return GestureDetector(
                onLongPress: open,
                onSecondaryTap: open,
                child: IconButton.filled(
                  onPressed: onSend,
                  icon: const Icon(Icons.send),
                ),
              );
            }),
          ],
        ),
      ),
    );
  }
}

/// One row of the chat's overflow menu: an icon beside its label.
PopupMenuItem<String> _menuItem(String value, IconData icon, String label) =>
    PopupMenuItem(
      value: value,
      child: Row(
        children: [
          Icon(icon, size: 20),
          const SizedBox(width: 12),
          Flexible(child: Text(label)),
        ],
      ),
    );

/// The body of a burn message (`docs/design/burn-messages.md`).
///
/// Three states, and the distinction between the first two is the whole feature:
///
/// * **hidden** (recipient, not yet revealed) — blurred, tappable. A **blur, never a padlock**: a
///   lock icon would claim an enforcement this does not have, while a blur says only "not shown
///   yet", which is exactly true.
/// * **burning** (recipient, revealed) — readable, with a circular countdown. The clock is
///   wall-clock and keeps running while the app is backgrounded, so the display recomputes from
///   [Message.viewedAt] on every tick rather than counting down a local integer.
/// * **sender's own copy** — labelled, with a note that it goes after 24h and that they will not
///   be told when it was opened. Said plainly because there is no read receipt by design, and
///   silence that is a deliberate choice looks exactly like silence that is a bug.
class _BurnBody extends StatefulWidget {
  const _BurnBody({required this.message, required this.mine, this.onReveal});

  final Message message;
  final bool mine;
  final VoidCallback? onReveal;

  @override
  State<_BurnBody> createState() => _BurnBodyState();
}

class _BurnBodyState extends State<_BurnBody> {
  Timer? _tick;

  @override
  void initState() {
    super.initState();
    _syncTicker();
  }

  @override
  void didUpdateWidget(covariant _BurnBody old) {
    super.didUpdateWidget(old);
    _syncTicker();
  }

  /// Tick once a second only while a countdown is actually running. A blurred message needs no
  /// ticker, and the sender's copy never counts down at all.
  void _syncTicker() {
    final needed = widget.message.isBurning;
    if (needed && _tick == null) {
      _tick = Timer.periodic(const Duration(seconds: 1), (_) {
        if (mounted) setState(() {});
      });
    } else if (!needed && _tick != null) {
      _tick!.cancel();
      _tick = null;
    }
  }

  @override
  void dispose() {
    _tick?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final l10n = AppLocalizations.of(context)!;
    final m = widget.message;
    final fg = widget.mine ? scheme.onPrimary : scheme.onSurface;

    if (widget.mine) {
      return Column(
        crossAxisAlignment: CrossAxisAlignment.end,
        mainAxisSize: MainAxisSize.min,
        children: [
          if (m.isText)
            Text(m.text, style: TextStyle(color: fg))
          else
            _MediaContent(message: m, mine: widget.mine),
          const SizedBox(height: 4),
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(Icons.local_fire_department,
                  size: 13, color: fg.withValues(alpha: 0.7)),
              const SizedBox(width: 4),
              Text(
                l10n.burnSentLabel,
                style: TextStyle(fontSize: 11, color: fg.withValues(alpha: 0.7)),
              ),
            ],
          ),
          SizedBox(
            width: 220,
            child: Text(
              l10n.burnSenderNote,
              style: TextStyle(fontSize: 10, color: fg.withValues(alpha: 0.6)),
            ),
          ),
        ],
      );
    }

    if (m.isBurnHidden) {
      final expires = m.burnExpiresAt;
      return GestureDetector(
        onTap: widget.onReveal,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            // Placeholder bars, NOT the real text blurred. Blurring the actual content would
            // put it in the widget tree (a screen reader reads it out), in the render tree, and
            // in any screenshot — and a blur over small text is a known de-blurring target. The
            // content must not be present until it is revealed; only its rough length shows.
            //
            // For an attachment the same rule is simpler to honour: nothing is decrypted at all
            // until it is revealed, so the tile shows only the kind and the size.
            ExcludeSemantics(
              child: m.isText
                  ? ImageFiltered(
                      imageFilter: ImageFilter.blur(sigmaX: 4, sigmaY: 4),
                      child: _redactedBars(m.text.length, fg),
                    )
                  : _hiddenMediaTile(m, fg),
            ),
            const SizedBox(height: 6),
            Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(Icons.visibility_outlined,
                    size: 13, color: fg.withValues(alpha: 0.75)),
                const SizedBox(width: 4),
                Text(
                  l10n.burnTapToReveal,
                  style:
                      TextStyle(fontSize: 11, color: fg.withValues(alpha: 0.75)),
                ),
              ],
            ),
            // An unopened burn message is deleted at 24h regardless. Shown as it approaches, so a
            // message does not simply disappear unexplained while someone is deciding.
            if (expires != null)
              Text(
                l10n.burnExpiresIn(_shortDuration(expires.difference(DateTime.now()))),
                style: TextStyle(fontSize: 10, color: fg.withValues(alpha: 0.6)),
              ),
          ],
        ),
      );
    }

    final left = m.burnRemaining ?? Duration.zero;
    final fraction =
        m.burnSecs == 0 ? 0.0 : left.inMilliseconds / (m.burnSecs * 1000);
    return Row(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.end,
      children: [
        Flexible(
          child: m.isText
              ? Text(m.text, style: TextStyle(color: fg))
              : _MediaContent(message: m, mine: widget.mine),
        ),
        const SizedBox(width: 8),
        SizedBox(
          width: 16,
          height: 16,
          child: CircularProgressIndicator(
            value: fraction.clamp(0.0, 1.0),
            strokeWidth: 2,
            color: fg.withValues(alpha: 0.8),
            backgroundColor: fg.withValues(alpha: 0.2),
          ),
        ),
      ],
    );
  }
}

/// A hidden attachment: its kind and size, and nothing else. The sealed bytes are never
/// decrypted for this view, so there is no preview to leak and no thumbnail to strip.
Widget _hiddenMediaTile(Message m, Color fg) {
  return Container(
    width: 180,
    height: 110,
    decoration: BoxDecoration(
      color: fg.withValues(alpha: 0.12),
      borderRadius: BorderRadius.circular(10),
      border: Border.all(color: fg.withValues(alpha: 0.25)),
    ),
    child: Column(
      mainAxisAlignment: MainAxisAlignment.center,
      children: [
        Icon(
          m.kind == 'video' ? Icons.videocam_outlined : Icons.image_outlined,
          size: 30,
          color: fg.withValues(alpha: 0.6),
        ),
        if (m.mediaSize > 0) ...[
          const SizedBox(height: 4),
          Text(
            formatBytes(m.mediaSize),
            style: TextStyle(fontSize: 10, color: fg.withValues(alpha: 0.6)),
          ),
        ],
      ],
    ),
  );
}

/// Stand-in bars for an unrevealed burn message: enough to show roughly how much text is
/// waiting, while the text itself stays out of the widget tree entirely.
Widget _redactedBars(int length, Color fg) {
  // Coarse, and deliberately so — bucketing to whole lines avoids turning the bar layout into a
  // precise character count of a message nobody has opened.
  final lines = (length / 28).ceil().clamp(1, 3);
  return Column(
    crossAxisAlignment: CrossAxisAlignment.start,
    mainAxisSize: MainAxisSize.min,
    children: [
      for (var i = 0; i < lines; i++) ...[
        if (i > 0) const SizedBox(height: 5),
        Container(
          height: 10,
          width: i == lines - 1 ? 96 : 150,
          decoration: BoxDecoration(
            color: fg.withValues(alpha: 0.45),
            borderRadius: BorderRadius.circular(5),
          ),
        ),
      ],
    ],
  );
}

/// "3h", "12m", "45s" — a coarse remaining-time label for an unopened burn message.
String _shortDuration(Duration d) {
  if (d.isNegative) return '0s';
  if (d.inHours > 0) return '${d.inHours}h';
  if (d.inMinutes > 0) return '${d.inMinutes}m';
  return '${d.inSeconds}s';
}
