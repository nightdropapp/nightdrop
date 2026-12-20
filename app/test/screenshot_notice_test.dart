import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:night_drop/l10n/app_localizations.dart';
import 'package:night_drop/src/app.dart';
import 'package:night_drop/src/core/models.dart';
import 'package:night_drop/src/core/mock_nightdrop_core.dart';
import 'package:night_drop/src/core/screenshot_detector.dart';
import 'package:night_drop/src/features/chat/chat_screen.dart';
import 'package:night_drop/src/features/home/home_screen.dart';

/// Records what the platform screenshot callback caused, so the wiring can be asserted without a
/// real device.
class _RecordingCore extends MockNightdropCore {
  final List<String> reported = [];
  final List<String> recordings = [];

  @override
  Future<void> reportScreenshot(String contactId) async {
    reported.add(contactId);
  }

  @override
  Future<void> reportScreenRecording(String contactId) async {
    recordings.add(contactId);
  }

  /// Stand in for a `Captures` frame arriving from the peer.
  void peerSaysCapturesSilent(bool? silent) {
    contacts.first.peerCapturesSilent = silent;
    notifyListeners();
  }
}

/// Pretend Android fired `ScreenCaptureCallback` — i.e. the user took a screenshot.
Future<void> _fireScreenshot() async {
  await TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
      .handlePlatformMessage(
    'app.nightdrop/screenshots',
    const StandardMethodCodec().encodeMethodCall(const MethodCall('screenshot')),
    (_) {},
  );
}

/// Pretend Android 15's screen-recording callback changed state.
Future<void> _setRecording(bool on) async {
  await TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
      .handlePlatformMessage(
    'app.nightdrop/screenshots',
    const StandardMethodCodec().encodeMethodCall(MethodCall('recording', on)),
    (_) {},
  );
}

void main() {
  Future<(_RecordingCore, Contact)> pumpChat(WidgetTester tester) async {
    final core = _RecordingCore();
    late final Contact contact;
    await tester.runAsync(() async {
      await core.createIdentity();
      contact = await core.joinWithShortCode('4-cedar-lantern-river');
    });
    await tester.pumpWidget(
      NightdropScope(
        core: core,
        child: MaterialApp(
          localizationsDelegates: AppLocalizations.localizationsDelegates,
          supportedLocales: AppLocalizations.supportedLocales,
          home: ChatScreen(contactId: contact.id),
        ),
      ),
    );
    await tester.pump();
    return (core, contact);
  }

  // #1: screenshots are allowed, but not silent — the open chat reports them so the core can log it
  // locally and tell the peer.
  testWidgets('a screenshot while a chat is open is reported for that chat', (tester) async {
    final (core, contact) = await pumpChat(tester);

    await _fireScreenshot();
    await tester.pump();

    expect(core.reported, [contact.id]);
  });

  // A screen recording is reported like a screenshot, but once per recording: the platform says
  // "recording" on every start of the app's window, and a notice per frame would be noise.
  testWidgets('a screen recording is reported once per recording, and again for a new one',
      (tester) async {
    final (core, contact) = await pumpChat(tester);

    await _setRecording(true);
    await tester.pump();
    await _setRecording(true); // the same recording, said again
    await tester.pump();
    expect(core.recordings, [contact.id]);
    expect(core.reported, isEmpty, reason: 'a recording is not a screenshot');

    await _setRecording(false);
    await _setRecording(true);
    await tester.pump();
    expect(core.recordings, [contact.id, contact.id]);
    await _setRecording(false);
  });

  testWidgets('a chat opened while a recording runs reports it', (tester) async {
    await _setRecording(true);
    final (core, contact) = await pumpChat(tester);
    await tester.pump();
    expect(core.recordings, [contact.id]);
    await _setRecording(false);
  });

  // A recording already running when the app comes forward is signalled before any chat listens,
  // and Android does not repeat it: the chat must ask (S25, 2026-10-18 — no notice was sent).
  testWidgets('a chat asks whether a recording is already running', (tester) async {
    ScreenshotDetector.recordingChanged(false);
    ScreenshotDetector.supportedForTest = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('app.nightdrop/screenshots'), (call) async {
      if (call.method == 'isRecording') return true;
      return null;
    });
    final (core, contact) = await pumpChat(tester);
    await tester.pump();
    expect(core.recordings, [contact.id]);
    ScreenshotDetector.supportedForTest = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('app.nightdrop/screenshots'), null);
    ScreenshotDetector.recordingChanged(false);
  });

  // A contact with "Block screenshots" on: this app blocks captures while their chat is open, says
  // so, and lets go when the chat closes.
  testWidgets('a contact who blocks screenshots has them blocked in their chat too',
      (tester) async {
    final holds = <bool>[];
    ScreenshotDetector.canBlockForTest = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('app.nightdrop/screenshots'), (call) async {
      if (call.method == 'holdBlock') holds.add(call.arguments as bool);
      return null;
    });
    final (core, _) = await pumpChat(tester);
    final l10n = await AppLocalizations.delegate.load(const Locale('en'));
    expect(holds, isEmpty, reason: 'nothing held until the contact asks');
    expect(find.text(l10n.peerBlocksCaptureSummary), findsNothing);

    core.contacts.first.peerBlocksCapture = true;
    core.notifyListeners();
    await tester.pump();
    expect(holds, [true]);
    expect(find.text(l10n.peerBlocksCaptureSummary), findsOneWidget);

    // The activity may have been rebuilt while away: coming forward says it again.
    for (final st in [
      AppLifecycleState.inactive,
      AppLifecycleState.hidden,
      AppLifecycleState.paused,
      AppLifecycleState.hidden,
      AppLifecycleState.inactive,
      AppLifecycleState.resumed,
    ]) {
      tester.binding.handleAppLifecycleStateChanged(st);
    }
    await tester.pump();
    expect(holds, [true, true], reason: 'the hold is restated on resume');

    await tester.pumpWidget(const MaterialApp(home: Scaffold()));
    await tester.pump();
    expect(holds, [true, true, false], reason: 'released when the chat closes');

    ScreenshotDetector.canBlockForTest = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('app.nightdrop/screenshots'), null);
  });

  testWidgets('allowing screenshots in a blocking contact\'s chat releases the hold', (tester) async {
    final holds = <bool>[];
    ScreenshotDetector.canBlockForTest = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('app.nightdrop/screenshots'), (call) async {
      if (call.method == 'holdBlock') holds.add(call.arguments as bool);
      return null;
    });
    final (core, _) = await pumpChat(tester);
    final l10n = await AppLocalizations.delegate.load(const Locale('en'));
    core.contacts.first.peerBlocksCapture = true;
    core.notifyListeners();
    await tester.pump();
    expect(holds, [true]);

    core.contacts.first.captureOverride = true;
    core.notifyListeners();
    await tester.pump();
    expect(holds, [true, false], reason: 'the user chose to allow it here');
    expect(find.text(l10n.captureOverrideSummary), findsOneWidget);

    ScreenshotDetector.canBlockForTest = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('app.nightdrop/screenshots'), null);
  });

  // Both sides have to block: theirs alone holds nothing while ours is off.
  testWidgets('with our own blocking off, a blocking contact holds nothing', (tester) async {
    final holds = <bool>[];
    ScreenshotDetector.canBlockForTest = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('app.nightdrop/screenshots'), (call) async {
      if (call.method == 'holdBlock') holds.add(call.arguments as bool);
      if (call.method == 'getBlockCapture') return false;
      return null;
    });
    final (core, _) = await pumpChat(tester);
    await tester.pump();
    final l10n = await AppLocalizations.delegate.load(const Locale('en'));
    core.contacts.first.peerBlocksCapture = true;
    core.notifyListeners();
    await tester.pump();
    expect(holds, isEmpty);
    expect(find.text(l10n.peerBlocksCaptureOffSummary), findsOneWidget);
    expect(find.text(l10n.peerBlocksCaptureSummary), findsNothing);

    ScreenshotDetector.canBlockForTest = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('app.nightdrop/screenshots'), null);
  });

  testWidgets('the chat list is blocked while it is the page on top', (tester) async {
    final holds = <bool>[];
    ScreenshotDetector.canBlockForTest = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('app.nightdrop/screenshots'), (call) async {
      if (call.method == 'holdBlock') holds.add(call.arguments as bool);
      return null;
    });
    final nav = GlobalKey<NavigatorState>();
    await tester.pumpWidget(NightdropScope(
      core: MockNightdropCore(),
      child: MaterialApp(
        navigatorKey: nav,
        navigatorObservers: [listRouteObserver],
        localizationsDelegates: AppLocalizations.localizationsDelegates,
        supportedLocales: AppLocalizations.supportedLocales,
        home: const HomeScreen(),
      ),
    ));
    await tester.pump();
    expect(holds.last, isTrue);

    showDialog<void>(context: nav.currentContext!, builder: (_) => const AlertDialog());
    await tester.pump(const Duration(seconds: 1));
    expect(holds.last, isTrue, reason: 'a dialog leaves the list on screen');
    nav.currentState!.pop();
    await tester.pump(const Duration(seconds: 1));

    nav.currentState!.push(MaterialPageRoute<void>(builder: (_) => const Scaffold()));
    await tester.pump(const Duration(seconds: 1));
    expect(holds.last, isFalse, reason: 'another page covers the list');

    nav.currentState!.pop();
    await tester.pump(const Duration(seconds: 1));
    expect(holds.last, isTrue);

    await tester.pumpWidget(const SizedBox());
    ScreenshotDetector.canBlockForTest = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('app.nightdrop/screenshots'), null);
  });

  testWidgets('where captures cannot be blocked, the chat says it is up to you', (tester) async {
    ScreenshotDetector.canBlockForTest = false;
    final (core, _) = await pumpChat(tester);
    final l10n = await AppLocalizations.delegate.load(const Locale('en'));
    core.contacts.first.peerBlocksCapture = true;
    core.notifyListeners();
    await tester.pump();
    expect(find.text(l10n.peerBlocksCaptureUnenforcedSummary), findsOneWidget);
    ScreenshotDetector.canBlockForTest = null;
  });

  // iOS: no screenshot block, but the chat is hidden while recorded, and the banner says only that.
  testWidgets('on iOS a contact\'s block is held and described as recording-only', (tester) async {
    final holds = <bool>[];
    ScreenshotDetector.blockKindForTest = CaptureBlock.recordingOnly;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('app.nightdrop/screenshots'), (call) async {
      if (call.method == 'holdBlock') holds.add(call.arguments as bool);
      return null;
    });
    final (core, _) = await pumpChat(tester);
    final l10n = await AppLocalizations.delegate.load(const Locale('en'));
    core.contacts.first.peerBlocksCapture = true;
    core.notifyListeners();
    await tester.pump();
    expect(holds, [true]);
    expect(find.text(l10n.peerBlocksCaptureRecordingSummary), findsOneWidget);
    expect(find.text(l10n.peerBlocksCaptureSummary), findsNothing,
        reason: 'must not claim screenshots are blocked');
    ScreenshotDetector.blockKindForTest = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('app.nightdrop/screenshots'), null);
  });

  // macOS: the block is held (best effort) but the chat still says it is up to the reader.
  testWidgets('on macOS a contact\'s block is held but not claimed', (tester) async {
    final holds = <bool>[];
    ScreenshotDetector.blockKindForTest = CaptureBlock.partial;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('app.nightdrop/screenshots'), (call) async {
      if (call.method == 'holdBlock') holds.add(call.arguments as bool);
      return null;
    });
    final (core, _) = await pumpChat(tester);
    final l10n = await AppLocalizations.delegate.load(const Locale('en'));
    core.contacts.first.peerBlocksCapture = true;
    core.notifyListeners();
    await tester.pump();
    expect(holds, [true]);
    expect(find.text(l10n.peerBlocksCaptureUnenforcedSummary), findsOneWidget);
    ScreenshotDetector.blockKindForTest = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('app.nightdrop/screenshots'), null);
  });

  // The honesty default: where the platform cannot report screenshots — desktop, Android below 14,
  // and this test host — `canDetect` must be false, so no UI can claim a protection that isn't
  // there. A silent capture is the normal case, not an error case.
  test('canDetect is false where the platform cannot report screenshots', () async {
    expect(ScreenshotDetector.supported, isFalse, reason: 'test host is not Android');
    expect(await ScreenshotDetector.canDetect(), isFalse);
  });

  // Attribution matters: after the chat closes, a screenshot taken on the chat list (or anywhere
  // else) must not be blamed on the conversation the user happened to be in last.
  testWidgets('a screenshot after the chat closes is not attributed to it', (tester) async {
    final (core, _) = await pumpChat(tester);

    // Replace the chat with a bare screen, disposing ChatScreen.
    await tester.pumpWidget(const MaterialApp(home: Scaffold()));
    await tester.pump();

    await _fireScreenshot();
    await tester.pump();

    expect(core.reported, isEmpty);
  });

  // The peer-capability banner (#1) is shown to the SENDER — the person deciding what to send —
  // because on a device that cannot report captures the peer's silence proves nothing.
  testWidgets('the chat warns when the peer cannot report screenshots', (tester) async {
    final (core, contact) = await pumpChat(tester);
    final l10n = await AppLocalizations.delegate.load(const Locale('en'));

    // Nothing said yet: unknown must render as nothing at all. Showing the warning here would cry
    // wolf; showing a reassurance would be the false guarantee the signal exists to remove.
    expect(core.contacts.first.peerCapturesSilent, isNull);
    expect(find.text(l10n.peerCapturesSilentSummary), findsNothing);

    core.peerSaysCapturesSilent(true);
    await tester.pump();
    // One line until tapped, then the full explanation.
    expect(find.text(l10n.peerCapturesSilentSummary), findsOneWidget);
    await tester.tap(find.text(l10n.peerCapturesSilentSummary));
    await tester.pump();
    expect(find.text(l10n.peerCapturesSilentBanner), findsOneWidget);

    // A peer that *can* report is the quiet case — no banner, since the ordinary notice covers it.
    core.peerSaysCapturesSilent(false);
    await tester.pump();
    expect(find.text(l10n.peerCapturesSilentBanner), findsNothing);
    expect(find.text(l10n.peerCapturesSilentSummary), findsNothing);

    expect(contact.id, isNotEmpty);
  });
}
