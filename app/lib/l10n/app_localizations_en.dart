// ignore: unused_import
import 'package:intl/intl.dart' as intl;
import 'app_localizations.dart';

// ignore_for_file: type=lint

/// The translations for English (`en`).
class AppLocalizationsEn extends AppLocalizations {
  AppLocalizationsEn([String locale = 'en']) : super(locale);

  @override
  String get appTitle => 'Night Drop';

  @override
  String get newChat => 'New chat';

  @override
  String get pairInvite => 'Invite';

  @override
  String get pairJoin => 'Join';

  @override
  String get connect => 'Connect';

  @override
  String get connecting => 'Connecting…';

  @override
  String get scanInviteQr => 'Scan invite QR';

  @override
  String get pasteInviteLink => 'Paste invite link';

  @override
  String get shortCodeOrInviteLink => 'Short code or invite link';

  @override
  String get clipboardEmpty =>
      'Clipboard is empty — copy the invite link first.';

  @override
  String get inviteScanPreAuth => 'Have them scan this QR (pre-authorized):';

  @override
  String get inviteScanOrCode =>
      'Have them scan this QR — or enter the code below:';

  @override
  String get inviteLinkCopied => 'Invite link copied';

  @override
  String get shareInviteLink => 'Share invite link';

  @override
  String get copyInviteLink => 'Copy invite link';

  @override
  String get cantScanHint =>
      'Can’t scan? Send this link over a trusted channel; they paste it under Join.';

  @override
  String get orReadOutCode => '…or read out this code and your secret words:';

  @override
  String get secretWordsExplanation =>
      'The first number is just a meeting slot. The words are your shared secret — say them in person or over a trusted channel. They are never sent to any server, and they’re what stops an imposter.';

  @override
  String get supportNightDrop => 'Support Night Drop';

  @override
  String get copyAddress => 'Copy address';

  @override
  String addressCopied(String ticker) {
    return '$ticker address copied';
  }

  @override
  String donationQrLabel(String name) {
    return '$name donation address QR code';
  }

  @override
  String verifyTitle(String name) {
    return 'Verify $name';
  }

  @override
  String verifyIntro(String name) {
    return 'Compare this safety number with $name over a channel you trust (in person or a call). If both of you see the same number, no one is intercepting this chat. You can also scan their code, or show them yours.';
  }

  @override
  String get verifiedMatch => 'Verified — the codes match.';

  @override
  String verifiedNoMatch(String name) {
    return 'No match — this is not $name’s code.';
  }

  @override
  String get safetyQrLabel => 'Safety number verification QR code';

  @override
  String get yourSafetyCodeHint => 'Your safety code — let them scan it';

  @override
  String get scanTheirCode => 'Scan their code';

  @override
  String get scanTheirSafetyCode => 'Scan their safety code';

  @override
  String get markAsUnverified => 'Mark as unverified';

  @override
  String get markAsVerified => 'Mark as verified';

  @override
  String get verified => 'Verified';

  @override
  String get notVerified => 'Not verified';

  @override
  String peerVerifiedNote(String name) {
    return '$name marked this chat verified on their device. That’s only what they told you — compare the safety number yourself to be sure.';
  }

  @override
  String get cameraUnavailable =>
      'Camera scanning isn’t available on this device.\n\nOn the other device, tap “Copy invite link” and paste it here instead.';

  @override
  String get cameraDidntStart =>
      'The camera didn’t start.\n\nThis is usually temporary — another app may have just been using it. Try again.';

  @override
  String get retryCamera => 'Retry camera';

  @override
  String get cameraErrorFallback =>
      'Still not working? Have them copy the invite link and paste it under Join.';

  @override
  String get cameraPermissionPermanent =>
      'Night Drop needs camera access to scan an invite QR, but it’s been turned off. Enable Camera for Night Drop in Settings.';

  @override
  String get cameraPermissionNeeded =>
      'Night Drop needs camera access to scan an invite QR.';

  @override
  String get openSettings => 'Open settings';

  @override
  String get allowCamera => 'Allow camera';

  @override
  String get cameraPermissionFallback =>
      'Prefer not to? Have them copy the invite link and paste it under Join.';

  @override
  String get qrDetectedConnecting => 'QR code detected — connecting…';

  @override
  String get pointCameraHint => 'Point the camera at your contact’s invite QR.';

  @override
  String get qrNotRecognised =>
      'That QR isn’t a Night Drop invite. Ask them to open New chat → Invite.';

  @override
  String get qrNoneFound =>
      'Couldn’t read a QR code. Try more light, hold steadier, or move a little closer.';

  @override
  String get qrTryAgain => 'Try again';

  @override
  String get cancel => 'Cancel';

  @override
  String get restore => 'Restore';

  @override
  String get onboardingTagline =>
      'Anonymous, end-to-end encrypted, no accounts.\nYour identity lives only on this device.';

  @override
  String get createMyIdentity => 'Create my identity';

  @override
  String get restoreFromBackupFile => 'Restore from a backup file';

  @override
  String get restoreFromBackup => 'Restore from backup';

  @override
  String get restoreFromServerBackup => 'Restore from server backup';

  @override
  String get recoveryPassword => 'Recovery password';

  @override
  String enterRecoveryPasswordFor(String path) {
    return 'Enter the recovery password for:\n$path';
  }

  @override
  String get enterServerRecoveryPassword =>
      'Enter the recovery password you recorded when you enabled server backup. The encrypted copy is fetched from the server; only your password can open it.';

  @override
  String couldNotRestoreBackup(String error) {
    return 'Could not restore backup — check the password and file. ($error)';
  }

  @override
  String couldNotRestoreBackupFailed(String error) {
    return 'Could not restore backup. ($error)';
  }

  @override
  String couldNotRestoreServerFailed(String error) {
    return 'Could not restore from server. ($error)';
  }

  @override
  String couldNotRestoreServer(String error) {
    return 'Could not restore from server — check the password. ($error)';
  }

  @override
  String get stageGeneratingIdentity => 'Generating your anonymous identity…';

  @override
  String get stageConnectingTor => 'Connecting to the Tor network…';

  @override
  String get stageBuildingCircuit => 'Building a private circuit…';

  @override
  String get stagePublishingOnion => 'Publishing your onion address…';

  @override
  String get stageAlmostReady => 'Almost ready — this can take up to a minute…';

  @override
  String get splashRestoringSession => 'Restoring your secure session…';

  @override
  String get splashReconnectingTor => 'Reconnecting to the Tor network…';

  @override
  String get splashRebuildingCircuit => 'Rebuilding your private circuit…';

  @override
  String get splashAlmostThere =>
      'Almost there — this can take up to a minute…';

  @override
  String get loadErrorTitle => 'Couldn’t open your saved session';

  @override
  String get loadErrorBody =>
      'Night Drop found data saved on this device but couldn’t open it. Two common, fixable causes: Tor hasn’t connected yet, or your system keyring/wallet (e.g. KDE Wallet or GNOME Keyring) is locked — unlock it, then tap Try again. Your existing data is preserved and won’t be overwritten automatically.';

  @override
  String get loadErrorBodyWindows =>
      'Night Drop found data saved on this device but couldn’t open it. Usually Tor simply hasn’t connected yet — tap Try again. If it keeps failing, Windows can no longer unlock the key that protects this data: this happens when the Windows account’s password was reset (not changed), or when the data was copied from another PC or account. In that case only a backup can bring it back. Your existing data is preserved and won’t be overwritten automatically.';

  @override
  String get loadErrorBodyMobile =>
      'Night Drop found data saved on this device but couldn’t open it. Usually Tor simply hasn’t connected yet — tap Try again. If it keeps failing, the key that unlocks this data is no longer on the device, which can happen after clearing the app’s storage or moving to a new phone; in that case only a backup can bring it back. Your existing data is preserved and won’t be overwritten automatically.';

  @override
  String get tryAgain => 'Try again';

  @override
  String get setUpNewIdentity => 'Set up a new identity or restore a backup';

  @override
  String get loadErrorFootnote =>
      'Setting up won’t delete the preserved copy of your old data.';

  @override
  String get backupWhatTitle => 'What to back up';

  @override
  String get backupWhatSubtitle =>
      'Lite keeps you reachable without copying your messages.';

  @override
  String get backupLiteTitle => 'Lite — identity & contacts only';

  @override
  String get backupLiteSubtitle => 'No message history or media';

  @override
  String get backupFullTitle => 'Full — everything';

  @override
  String get backupFullSubtitle => 'Includes message history and media';

  @override
  String get passwordMismatch =>
      'That doesn’t match. Check what you wrote down.';

  @override
  String get yourRecoveryPassword => 'Your recovery password';

  @override
  String get writtenItDown => 'I’ve written it down';

  @override
  String get confirmRecoveryPassword => 'Confirm your recovery password';

  @override
  String get typeItBack =>
      'Type it back to make sure it’s saved correctly. There’s no way to recover it later if it’s wrong.';

  @override
  String get showItAgain => 'Show it again';

  @override
  String get confirm => 'Confirm';

  @override
  String get preparingBackup => 'Preparing backup…';

  @override
  String couldNotPrepareBackup(String error) {
    return 'Could not prepare backup: $error';
  }

  @override
  String get backupIntroFile =>
      'Write this down and keep it safe. It is shown only once and is the only way to restore this backup — we cannot recover it for you.';

  @override
  String backupSavedTo(String path) {
    return 'Backup saved to $path';
  }

  @override
  String couldNotSaveBackup(String error) {
    return 'Could not save backup: $error';
  }

  @override
  String get mergeChatBackupTitle => 'Merge a chat backup';

  @override
  String get merge => 'Merge';

  @override
  String get restoringBackup => 'Restoring backup…';

  @override
  String mergedChatBackup(int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other: '$count messages added.',
      one: '1 message added.',
    );
    return 'Merged chat backup — $_temp0';
  }

  @override
  String couldNotMergeBackup(String error) {
    return 'Could not merge backup — check the password and file. ($error)';
  }

  @override
  String get save => 'Save';

  @override
  String get close => 'Close';

  @override
  String get later => 'Later';

  @override
  String get relaysShort => 'Relays';

  @override
  String get decline => 'Decline';

  @override
  String get approve => 'Approve';

  @override
  String get enabled => 'Enabled';

  @override
  String get chats => 'Chats';

  @override
  String get backUp => 'Back up';

  @override
  String get saveBackupFile => 'Save backup file';

  @override
  String get backUpToServer24h => 'Back up to server (24h)';

  @override
  String get mergeChatBackupMenu => 'Merge a chat backup…';

  @override
  String get myIdentity => 'My identity';

  @override
  String get backgroundDeliveryMenu => 'Background delivery…';

  @override
  String get myRelaysMenu => 'My relays…';

  @override
  String get resetTorMenu => 'Reset Tor connection…';

  @override
  String get resetTorTitle => 'Reset Tor connection?';

  @override
  String get resetTorBody =>
      'If messages keep being held for delivery instead of arriving directly, this device\'s route into Tor may be stuck. This picks a fresh route and reconnects.\n\nYour identity, your address and your chats are not affected. Reconnecting takes a minute or two.';

  @override
  String get resetTorConfirm => 'Reset';

  @override
  String get resetTorRunning =>
      'Reconnecting to Tor — this takes a minute or two.';

  @override
  String get aboutUpdateChecks =>
      'Update checks: this build asks the Night Drop onion site, over Tor, at most once a day whether a newer version exists, and only ever tells you — it never installs anything. Copies installed from F-Droid don’t do this at all, because F-Droid updates them.';

  @override
  String get aboutMenu => 'About Night Drop';

  @override
  String get exitMenu => 'Exit';

  @override
  String get exitTitle => 'Exit Night Drop?';

  @override
  String get exitBody =>
      'Disconnects from Tor and closes the app. Your identity and chats stay on this device.\n\nMessages sent to you while it’s closed wait on the relay for up to 24 hours. Open Night Drop within that time to receive them — after that they expire, and the sender sees them as not delivered.';

  @override
  String get exitConfirm => 'Exit';

  @override
  String get exitDisconnecting => 'Disconnecting from Tor…';

  @override
  String get logoutDeleteMenu => 'Log out / delete identity';

  @override
  String get noChatsYet =>
      'No chats yet.\nTap “New chat” to pair by QR or short code.';

  @override
  String get noChatsYetQrOnly =>
      'No chats yet.\nTap “New chat” to pair by QR code.';

  @override
  String get storedOnServer24h => 'Stored on server (24h)';

  @override
  String get storedOnThisDevice => 'Stored on this device';

  @override
  String get publishingAddressTor =>
      'Publishing your address to Tor. This can take several minutes. Others can’t pair with you until it finishes — keep the app open.';

  @override
  String relayOfflineOne(String names) {
    return 'Your relay $names looks offline. ';
  }

  @override
  String relayOfflineMany(String names) {
    return 'Your relays $names look offline. ';
  }

  @override
  String get relayAdviceHasBackup =>
      'Contacts can still reach you through your other relay for now.';

  @override
  String get relayAdviceNoBackup =>
      'Add a backup relay so people can still reach you while it’s down.';

  @override
  String get backupReminderBody =>
      'Back up your identity so you don’t lose your chats. There’s no account to recover from — if you lose this device without a backup, it’s gone.';

  @override
  String get protocolBreakNotice =>
      'Night Drop 0.2 is coming, and it won’t be able to message 0.1 apps. Update when it arrives, and ask your contacts to update too.';

  @override
  String get gotIt => 'Got it';

  @override
  String updateAvailableBody(String version) {
    return 'Version $version is available. This build is out of date.';
  }

  @override
  String aboutVersion(String version) {
    return 'Version $version';
  }

  @override
  String get updateChecking => 'Checking for updates…';

  @override
  String get updateCheckFailed =>
      'Could not reach the update site. Try again later.';

  @override
  String get updateUpToDate => 'Night Drop is up to date.';

  @override
  String get updateDownload => 'Download';

  @override
  String get updateHide => 'Hide';

  @override
  String get backgroundStoppedBySystem =>
      'Android stopped background delivery, so messages may not have arrived. Reopen Night Drop to start it again.';

  @override
  String get peerCapturesSilentSummary =>
      'Their screenshots aren\'t reported to you';

  @override
  String get peerCapturesSilentBanner =>
      'This person\'s device can\'t tell them about screenshots, so it won\'t tell you either. If they capture what you send, you won\'t hear about it.';

  @override
  String get peerOnOldVersionSummary =>
      'They\'re on an older version — ask them to update';

  @override
  String get peerOnOldVersionBanner =>
      'This person is using an older version of Night Drop, so messages that wait on a relay for either of you are addressed less privately. Their app can\'t tell them — ask them to update. Support for their version will end in a future release.';

  @override
  String get updateDownloading => 'Downloading over Tor…';

  @override
  String updateDownloadingPercent(String percent) {
    return 'Downloading over Tor…$percent';
  }

  @override
  String get updateDownloaded => 'Downloaded and verified. Open it to install.';

  @override
  String get updateFailed => 'Could not download the update.';

  @override
  String get updateApp => 'Update app';

  @override
  String get updateHow => 'How';

  @override
  String get deleteThisChat => 'Delete this chat?';

  @override
  String deleteChatBody(String name) {
    return 'This permanently deletes your conversation with $name. $name will be told the chat was deleted. To talk again you will both need to create a new chat.';
  }

  @override
  String get deleteChat => 'Delete chat';

  @override
  String get backgroundDelivery => 'Background delivery';

  @override
  String get backgroundDeliveryBody =>
      'Keep receiving messages while Night Drop is closed. It checks over Tor and shows a permanent notification. No Google push service. To tuck the notification away, long-press it and choose “Minimize” (or turn off “Background delivery status”); messages keep arriving.\n\nTo keep receiving right after a restart, set Night Drop’s battery use to “Unrestricted” in Android’s app settings. On “Optimized”, it can take about 15 minutes.';

  @override
  String get setupTitle => 'Before you start';

  @override
  String get setupIntro =>
      'These change what Night Drop does on the network. Each option says what it costs.';

  @override
  String get setupCoverTitle => 'Cover traffic';

  @override
  String get setupChangeLater => 'You can change these later in the menu.';

  @override
  String get onboardingBackgroundTitle => 'Receive messages in the background?';

  @override
  String get onboardingBackgroundBody =>
      'Without this, Android pauses Night Drop when it’s off screen, and messages arrive only when you open it.\n\nWhen on, Night Drop keeps checking over Tor and shows a permanent notification. No Google push service. Uses some battery. To tuck the notification away, long-press it and choose “Minimize” (or turn off “Background delivery status”); messages keep arriving.\n\nTo keep receiving right after a restart, set Night Drop’s battery use to “Unrestricted” in Android’s app settings. On “Optimized”, it can take about 15 minutes.';

  @override
  String get onboardingBackgroundEnable => 'Turn on';

  @override
  String get onboardingBackgroundSkip => 'Not now';

  @override
  String get notificationPermissionRequired =>
      'Notification permission is required for background delivery.';

  @override
  String get backgroundDeliveryOn => 'Background delivery on';

  @override
  String get backgroundDeliveryOff => 'Background delivery off';

  @override
  String get myRelays => 'My relays';

  @override
  String couldNotSaveRelays(String error) {
    return 'Could not save relays: $error';
  }

  @override
  String get backingUpToServer => 'Backing up to server…';

  @override
  String couldNotBackUpToServer(String error) {
    return 'Could not back up to server: $error';
  }

  @override
  String get serverBackupIntro =>
      'An encrypted copy is now stored on the server. Write this password down — it is shown only once, never leaves your device, and is the ONLY way to restore. We cannot recover it for you.';

  @override
  String serverBackupFooter(String expiry) {
    return 'The server copy is deleted at $expiry. After that, only your recorded password + a local or file backup can restore this identity.';
  }

  @override
  String get myIdentityBody =>
      'This is your anonymous, device-held identity — no name, no account. Others see this id once you pair.';

  @override
  String get logoutTitle => 'Log out & delete this identity?';

  @override
  String get logoutBody =>
      'This permanently erases your identity, all contacts, and all messages from this device. There is no undo.\n\n• The ONLY way back into these chats is restoring a backup — so make one first if you haven’t.\n• Everyone you chat with will have to pair with you again.\n\nContinue?';

  @override
  String get logoutDelete => 'Log out & delete';

  @override
  String logoutNotNotified(int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other:
          '$count contacts may not have been notified that these chats are gone.',
      one: '1 contact may not have been notified that this chat is gone.',
    );
    return '$_temp0';
  }

  @override
  String get chatRequest => 'Chat request';

  @override
  String get approvingOverTor =>
      'Approving over Tor — this can take a few seconds…';

  @override
  String requestFrom(String id) {
    return 'From $id. Approve to start chatting.';
  }

  @override
  String couldNotApprove(String error) {
    return 'Could not approve: $error';
  }

  @override
  String couldNotDecline(String error) {
    return 'Could not decline: $error';
  }

  @override
  String get delete => 'Delete';

  @override
  String get edit => 'Edit';

  @override
  String get verify => 'Verify';

  @override
  String get video => 'Video';

  @override
  String get file => 'File';

  @override
  String get more => 'More';

  @override
  String get cantSendUntilAccepted =>
      'They haven’t accepted the chat yet. Your message hasn’t been sent — it’s still in the box, so you can send it once they accept.';

  @override
  String get couldntSendOffline =>
      'Couldn’t send — they’re offline and no relay could hold the message. Check your relay settings and try again; your message is still here.';

  @override
  String couldntSend(String error) {
    return 'Couldn’t send: $error';
  }

  @override
  String fileTooLarge(String size, String limit) {
    return 'That file is $size — the limit is $limit.';
  }

  @override
  String get nothingToPaste => 'Nothing to paste.';

  @override
  String get imageUnreadable =>
      'This picture couldn\'t be read, so it wasn\'t sent. Save it as JPEG or PNG and try again.';

  @override
  String get networkChangedReconnecting =>
      'Network changed — reconnecting to Tor. Messages and new chats can take a minute or two.';

  @override
  String get blockCaptureMenu => 'Block screenshots';

  @override
  String get blockCaptureTitle => 'Block screenshots';

  @override
  String get blockCaptureBody =>
      'When on, a chat is blocked from screenshots, screen recording and casting if your contact has this on too. Your chat list is always blocked, and Recent apps never show Night Drop\'s contents.\n\nOn by default. Turn it off to allow screenshots in your chats: your contacts are then told when you screenshot a chat or record your screen with it open (Android 15 and later). A photo of the screen gets past any block.';

  @override
  String get captureOverrideOnMenu => 'Allow screenshots in this chat';

  @override
  String get captureOverrideOffMenu => 'Block screenshots in this chat again';

  @override
  String get captureOverrideTitle => 'Allow screenshots here?';

  @override
  String get captureOverrideBody =>
      'This person asked that this chat not be captured. You can still allow screenshots and screen recording of it on this device — to keep evidence of abuse, for instance. They will be told that you did, and told about each screenshot you take.';

  @override
  String get captureOverrideConfirm => 'Allow and tell them';

  @override
  String get nearbyOnMenu => 'Also connect on the same Wi-Fi';

  @override
  String get nearbyOffMenu => 'Stop connecting on the same Wi-Fi';

  @override
  String get nearbyTitle => 'Also connect on the same Wi-Fi?';

  @override
  String get nearbyBody =>
      'When you are both on the same Wi-Fi, messages go straight between your devices instead of through Tor: faster, and it works without the internet.\n\nIt is not anonymous. Your contact learns your device\'s address on that network, and anyone on the network can see that your two devices are talking (never what you say). For two minutes after joining a network, your device also sends a short signal there so your contact can find it without the internet: only your contact can tell it is you (on any network where they have a device), and others can tell that a Night Drop with this setting on is present. Messages stay end-to-end encrypted.\n\nIt is used only once they turn it on too. Turn it off at any time from this menu.';

  @override
  String get nearbyConfirm => 'Turn on';

  @override
  String get nearbyAskedSummary =>
      'They\'d like to also connect on the same Wi-Fi';

  @override
  String get nearbyAskedBanner =>
      'This person turned on \"Also connect on the same Wi-Fi\" for this chat. If you turn it on too, messages go straight between your devices whenever you share a network. Your contact would learn your device\'s address on that network, and anyone on it could see that your devices are talking, and, for two minutes after you join a network, that a Night Drop with this setting on is present. It stays off unless you turn it on from the chat menu.';

  @override
  String get nearbyWaitingSummary =>
      'Same Wi-Fi: waiting for them to turn it on';

  @override
  String get nearbyWaitingBanner =>
      'You turned on \"Also connect on the same Wi-Fi\". It is used once they turn it on too. Until then everything goes through Tor as usual.';

  @override
  String get nearbyApartSummary =>
      'Same Wi-Fi: on, not on the same network now';

  @override
  String get nearbyApartBanner =>
      'You both turned on \"Also connect on the same Wi-Fi\", but your devices are not on the same network right now, so messages go through Tor. When you share a network, they go straight between your devices. Anyone on that network can see that your devices are talking, never what you say.';

  @override
  String get nearbyConnectedSummary => 'Same Wi-Fi: connected directly';

  @override
  String get nearbyConnectedBanner =>
      'Messages in this chat are going straight between your devices over the Wi-Fi you share, not through Tor. They stay end-to-end encrypted, but anyone on this network can see that your devices are talking. Turn it off from the chat menu to go back to Tor only.';

  @override
  String get captureOverrideSummary =>
      'You allow screenshots here; they were told';

  @override
  String get captureOverrideBanner =>
      'This person blocks screenshots, but you allowed them in this chat on this device. They were told, and they are told about each screenshot you take. Block them again from the chat menu.';

  @override
  String get peerBlocksCaptureOffSummary =>
      'They block screenshots; yours is off';

  @override
  String get peerBlocksCaptureOffBanner =>
      'This person turned on Block screenshots, but yours is off, so this chat is not blocked on this device. They are told about each screenshot this device can detect. Turn yours on to block it on both sides.';

  @override
  String get peerBlocksCaptureSummary => 'They block screenshots of this chat';

  @override
  String get peerBlocksCaptureBanner =>
      'This person turned on Block screenshots, so Night Drop blocks screenshots, screen recording, casting and screen sharing here too while this chat is open. A photo of the screen still gets past it.';

  @override
  String get peerBlocksCaptureUnenforcedSummary =>
      'They asked that this chat not be captured';

  @override
  String get peerBlocksCaptureUnenforcedBanner =>
      'This person turned on Block screenshots. This device can\'t block screenshots or screen recording, so it\'s up to you to respect that: don\'t capture this chat.';

  @override
  String get blockCaptureBodyWindows =>
      'When on, a chat in Night Drop\'s window is left out of every screenshot, screen recording, screen share and stream on this computer (OBS, Discord, Teams, the Snipping Tool and the like): they show what is behind it instead. You still see it as usual. This applies to a chat only when your contact has it on too; your chat list is always left out.\n\nOn by default. Turn it off to show the window when you share or stream your screen. Windows can\'t tell Night Drop about a capture, so your contacts are not told. A photo of the screen gets past any block.';

  @override
  String get blockCaptureBodyMac =>
      'When on, Night Drop asks macOS to leave its window out of screenshots, screen recordings and screen sharing on this Mac. Many capture tools respect that, but recent versions of macOS let some screen recorders and sharing apps capture it anyway, so treat it as a request, not a guarantee. This applies to a chat only when your contact has it on too; your chat list is always left out.\n\nOn by default. Your contacts are not told about captures on a Mac. A photo of the screen gets past any block.';

  @override
  String get blockCaptureBodyIos =>
      'iOS doesn\'t let apps block screenshots. When this is on, Night Drop hides its contents while the screen is being recorded, mirrored or shared over AirPlay. Screenshots still work, and your contacts are told about each one. The app switcher never shows its contents either way. This applies to a chat only when your contact has it on too; your chat list is always hidden from recording.\n\nOn by default. Turn it off to allow recording: your contacts are then told when you record with a chat open. A photo of the screen gets past any block.';

  @override
  String get blockCaptureOnLimited =>
      'Turned on, within what this device allows.';

  @override
  String get peerBlocksCaptureRecordingSummary =>
      'They block recording of this chat';

  @override
  String get peerBlocksCaptureRecordingBanner =>
      'This person turned on Block screenshots. iOS can\'t block screenshots, so Night Drop hides this chat while the screen is recorded, mirrored or shared, and tells them about each screenshot you take. A photo of the screen still gets past it.';

  @override
  String get peerBlocksCapturePartialBanner =>
      'This person turned on Block screenshots. Night Drop asks macOS to leave this chat out of screen captures while it is open, but recent macOS versions let some recorders and sharing apps capture it anyway, so it\'s up to you to respect that: don\'t capture this chat.';

  @override
  String get blockCaptureOn =>
      'On. Chats are blocked when your contact has this on too.';

  @override
  String get blockCaptureOff => 'Off. Screenshots of your chats are allowed.';

  @override
  String couldNotSendAttachment(String error) {
    return 'Could not send attachment: $error';
  }

  @override
  String get editMessageTitle => 'Edit message';

  @override
  String couldNotEdit(String error) {
    return 'Could not edit: $error';
  }

  @override
  String get deleteForEveryone => 'Delete for everyone';

  @override
  String get deleteForEveryoneTitle => 'Delete for everyone?';

  @override
  String get unsendBody =>
      'This removes the message from both devices. If it hasn’t been delivered yet, the other person never receives it.';

  @override
  String couldNotDelete(String error) {
    return 'Could not delete: $error';
  }

  @override
  String get yourNameInChat => 'Your name in this chat';

  @override
  String get disappearingOff => 'Off';

  @override
  String get disappearing1Hour => '1 hour';

  @override
  String get disappearing1Day => '1 day';

  @override
  String get disappearing1Week => '1 week';

  @override
  String get disappearingMessages => 'Disappearing messages';

  @override
  String get disappearingSubtitle =>
      'New messages are deleted on both devices after this long. Messages already here stay.';

  @override
  String couldNotSetTimer(String error) {
    return 'Could not set timer: $error';
  }

  @override
  String get verifySafetyNumber => 'Verify safety number';

  @override
  String get renameYourselfTooltip => 'Rename yourself in this chat';

  @override
  String get storedServerTooltipOn => 'Stored on server (24h) — tap to disable';

  @override
  String get storedServerTooltipOff =>
      'Stored on this device — tap to enable 24h server storage';

  @override
  String disappearingTooltipOn(String label) {
    return 'Disappearing messages: $label — tap to change';
  }

  @override
  String get disappearingTooltipOff =>
      'Disappearing messages: off — tap to set';

  @override
  String get deleteThisChatTooltip => 'Delete this chat';

  @override
  String get backUpThisChat => 'Back up this chat…';

  @override
  String get sayHi => 'Say hi 👻';

  @override
  String get remoteStorageBannerHealthy =>
      'Messages in this chat are stored on the server (encrypted) for up to 24 hours so both devices use less space.';

  @override
  String get remoteStorageBannerUnhealthy =>
      'Server storage is on, but the relay couldn’t be reached — recent messages were delivered but not stored on the server. They’ll be stored again once a relay is reachable.';

  @override
  String get unverifiedBannerBody =>
      'Not verified — confirm this contact’s safety number to be sure no one’s in the middle.';

  @override
  String get peerBackupBanner =>
      'The other person keeps a backup of this chat, so your messages may persist in their backup.';

  @override
  String get awaitingApprovalBanner =>
      'Waiting for the other person to accept the chat. Messages you send won’t be delivered until they do.';

  @override
  String get messageDeleted => 'Message deleted';

  @override
  String get burnExpiredUnopened => 'Burn message expired unopened';

  @override
  String get editedTag => 'edited';

  @override
  String get deliveryHeld => 'Held for delivery';

  @override
  String deliveryWaiting(String name) {
    return 'Waiting for $name to come online';
  }

  @override
  String get deliveryExpired => 'Not delivered (expired)';

  @override
  String get deliveryDelivered => 'Delivered';

  @override
  String get deliverySent => 'Not confirmed yet';

  @override
  String get imageUnavailable => 'Image unavailable';

  @override
  String mediaImage(String size) {
    return 'Image • $size';
  }

  @override
  String mediaImageSending(String size) {
    return 'Image • $size • sending…';
  }

  @override
  String couldNotOpenFile(String error) {
    return 'Could not open the file: $error';
  }

  @override
  String couldNotOpen(String error) {
    return 'Could not open: $error';
  }

  @override
  String get mediaStatusSending => 'sending…';

  @override
  String get mediaStatusIncoming => 'incoming…';

  @override
  String get mediaStatusTapToPlay => 'tap to play';

  @override
  String get attachImageOrVideo => 'Attach image or video';

  @override
  String get pasteText => 'Paste text';

  @override
  String get messageHint => 'Message';

  @override
  String get appLockMenu => 'App lock';

  @override
  String get lockedTitle => 'Night Drop is locked';

  @override
  String get lockedBody =>
      'Enter your PIN or passphrase to open your messages.';

  @override
  String get lockedField => 'PIN or passphrase';

  @override
  String get lockedFailed => 'That didn\'t unlock it. Try again.';

  @override
  String lockedWait(String time) {
    return 'Too many wrong tries. Try again in $time.';
  }

  @override
  String get lockedUnlock => 'Unlock';

  @override
  String get lockedNoRecovery =>
      'There is no way to recover this. Without it, the messages on this device stay encrypted for good.';

  @override
  String get appLockOffTitle => 'App lock is off';

  @override
  String get appLockOffBody =>
      'Your messages are unlocked whenever the app opens. Turn on a lock to require a PIN or passphrase first.';

  @override
  String get appLockOnTitle => 'App lock is on';

  @override
  String get appLockOnBody =>
      'Your messages need your PIN or passphrase before they can be opened.';

  @override
  String get appLockChoosePin => 'Use a PIN';

  @override
  String get appLockChoosePinBody =>
      'Quick to type. Stops someone who picks up your unlocked phone — but a short PIN can be broken by someone who copies the data off your device.';

  @override
  String get appLockChoosePassphrase => 'Use a passphrase';

  @override
  String get appLockChoosePassphraseBody =>
      'Longer to type. The only option that also protects your messages if someone copies the data off your device.';

  @override
  String get appLockEnable => 'Turn on app lock';

  @override
  String get appLockDisable => 'Turn off app lock';

  @override
  String get appLockNewSecret => 'New PIN or passphrase';

  @override
  String get appLockConfirmSecret => 'Enter it again';

  @override
  String get appLockMismatch => 'Those don\'t match.';

  @override
  String get appLockTooShortPin => 'Use at least 6 digits.';

  @override
  String get appLockTooShortPassphrase => 'Use at least 12 characters.';

  @override
  String get appLockWarnNoRecovery =>
      'If you forget this, your messages are gone. There is no reset and no recovery — not by us, not by anyone.';

  @override
  String get appLockIUnderstand => 'I understand — turn it on';

  @override
  String get appLockEnabled => 'App lock is on.';

  @override
  String get appLockDisabled => 'App lock is off.';

  @override
  String get appLockWrongSecret => 'That didn\'t match. Nothing was changed.';

  @override
  String get appLockCurrentSecret => 'Current PIN or passphrase';

  @override
  String get appLockBgNote =>
      'Background delivery is on, so your key stays in memory while the app is locked — otherwise messages couldn\'t arrive. Turn background delivery off if you\'d rather the key be forgotten each time you lock.';

  @override
  String get duressSet => 'Set a wipe code';

  @override
  String get duressReplace => 'Replace it';

  @override
  String get duressRemove => 'Remove the wipe code';

  @override
  String get duressSkip => 'Not now';

  @override
  String get duressMenu => 'Wipe code';

  @override
  String get duressOnBody =>
      'A wipe code is set. Entering it at the lock screen deletes your identity and messages instead of opening them.';

  @override
  String get duressOffBody =>
      'No wipe code is set. You can add a second code that deletes your identity and messages instead of opening them.';

  @override
  String get duressOfferBody =>
      'You can also set a second code that wipes instead of unlocking. Entering it at the lock screen deletes your identity and messages and leaves the app looking freshly installed. You can add one later under “Wipe code”.';

  @override
  String get duressNeedsLock =>
      'Set an app lock first. The wipe code is a second code for the same lock screen.';

  @override
  String get duressTitle => 'Wipe code';

  @override
  String get duressBody =>
      'A second code for the lock screen. Entering it does not open your messages — it deletes them, along with your identity, and leaves the app looking like it was just installed.';

  @override
  String get duressNew => 'New wipe code';

  @override
  String get duressConfirm => 'Enter it again';

  @override
  String get duressSame =>
      'This must be different from the code that opens your messages.';

  @override
  String get duressWarnTitle => 'Before you set this';

  @override
  String get duressWarnBody =>
      'You cannot practise this. Entering the wipe code destroys everything on this device, every time, with no confirmation and no undo — that is what makes it work under pressure.\n\nNight Drop checks that the code works when it sets it. You will not be reminded that a wipe code is set: showing it anywhere would tell whoever picks up your phone that it exists.\n\nYour contacts are not told anything. The wipe code deliberately gives the app no way to read your messages, which also leaves it no way to send on your behalf — so your contacts simply stop hearing from you. Agree on another way to reach each other before you need it.';

  @override
  String get duressUnderstand => 'I understand — set it';

  @override
  String get duressDone => 'Wipe code set.';

  @override
  String get duressCancelled => 'Cancelled — your wipe code was not changed.';

  @override
  String get duressCleared => 'Wipe code removed.';

  @override
  String get duressCurrentSecret => 'Your normal PIN or passphrase';

  @override
  String get onboardingTorBlocked => 'Tor blocked? Set up a bridge';

  @override
  String get bridgesMenu => 'Tor bridges';

  @override
  String get bridgesTitle => 'Tor bridges';

  @override
  String get bridgesBody =>
      'If your network blocks Tor, a bridge is an unlisted way in. Paste the bridge lines you were given — one per line, exactly as they came.';

  @override
  String get bridgesLimit =>
      'Bridges get past a network that blocks the public list of Tor relays. Getting past one that inspects traffic and blocks Tor by how it looks needs a WebTunnel bridge, which carries Tor inside ordinary HTTPS — Night Drop will say so if this build cannot use one. Even then it is not a guarantee: we have tested it against blocked networks and against intrusion-detection tools, never against a national firewall, and the amount of data a chat moves is not disguised. If being identified as a Tor user is itself dangerous where you are, do not rely on this alone.';

  @override
  String get bridgesHint => '203.0.113.5:9001 A1B2C3…';

  @override
  String get bridgesWhereToGet =>
      'Get bridges from bridges.torproject.org — add ?transport=webtunnel for a WebTunnel bridge, which looks like ordinary HTTPS traffic. Or email bridges@torproject.org with \"get transport none\" in the body.';

  @override
  String get bridgesFetchButton => 'Get WebTunnel bridges from the Tor Project';

  @override
  String get bridgesFetchTitle => 'Get bridges from the Tor Project?';

  @override
  String get bridgesFetchBody =>
      'Night Drop will ask the Tor Project\'s bridge service for WebTunnel bridges.\n\nThis request does not go through Tor — it\'s meant for when Tor can\'t connect. Your network sees a connection to a content-delivery network. That network and the Tor Project see your IP address; the Tor Project uses it to choose bridges for your country.\n\nThe request contains nothing about you, and nothing is sent to Night Drop. Once you save the bridges, your Tor connection goes through them.';

  @override
  String get bridgesFetchCountryLabel => 'Country (optional)';

  @override
  String get bridgesFetchCountryHint =>
      'Two letters, e.g. ir. Leave empty to let the Tor Project detect it.';

  @override
  String get bridgesFetchGo => 'Get bridges';

  @override
  String get bridgesFetching => 'Contacting the Tor Project…';

  @override
  String bridgesFetchAdded(int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other: 'Added $count WebTunnel bridges. Tap Save to use them.',
      one: 'Added 1 WebTunnel bridge. Tap Save to use it.',
    );
    return '$_temp0';
  }

  @override
  String bridgesFetchFailed(String reason) {
    return 'Couldn\'t get bridges: $reason\n\nIf this network blocks that too, use one of the other ways below.';
  }

  @override
  String bridgesSaved(int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other: '$count bridges saved',
      one: '1 bridge saved',
      zero: 'No bridges saved',
    );
    return '$_temp0';
  }

  @override
  String bridgesRejected(int count) {
    String _temp0 = intl.Intl.pluralLogic(
      count,
      locale: localeName,
      other: '$count lines were not understood',
      one: '1 line was not understood',
    );
    return '$_temp0';
  }

  @override
  String get bridgesRestartTitle => 'Reconnect now?';

  @override
  String get bridgesRestartBody =>
      'Bridges are used when Night Drop connects to Tor, so they take effect on the next connection. Reconnecting now takes a minute or two.';

  @override
  String get bridgesRestartNow => 'Reconnect';

  @override
  String get desktopRunMenu => 'Keep running when closed…';

  @override
  String get desktopRunTitle => 'Keep running when closed';

  @override
  String get desktopRunBody =>
      'Night Drop can only receive messages while it is running. Closing the window normally ends it, and messages wait (on the relay, for up to 24 hours) until you open it again.';

  @override
  String get desktopCloseToTray => 'Close to the tray';

  @override
  String get desktopCloseToTrayHint =>
      'Closing the window leaves Night Drop running in the system tray, so messages keep arriving and you are notified. Click the tray icon to open it; quit with Exit in the menu. If you set an app lock, your key stays in memory while Night Drop runs in the tray, so it can decrypt what arrives.';

  @override
  String get desktopNoTray =>
      'Your desktop does not show tray icons, so a closed window would have no way back. On GNOME, the AppIndicator extension adds them.';

  @override
  String get desktopStartAtLogin => 'Start when you log in';

  @override
  String get desktopStartAtLoginHint =>
      'With close to the tray on, it starts in the tray without opening a window.';

  @override
  String get desktopRunSaved => 'Saved.';

  @override
  String desktopRunFailed(String error) {
    return 'Could not save: $error';
  }

  @override
  String get coverTrafficMenu => 'Cover traffic';

  @override
  String get coverTrafficTitle => 'Cover traffic';

  @override
  String get coverTrafficBody =>
      'Sends dummy messages to yourself now and then, so the relay can’t tell when you’re really active.';

  @override
  String get coverTrafficLimit =>
      'It makes watching you harder but does not stop it, and costs battery and data.';

  @override
  String get coverTrafficOn => 'Cover traffic is on.';

  @override
  String get coverTrafficOff => 'Cover traffic is off.';

  @override
  String get turnOn => 'Turn on';

  @override
  String get turnOff => 'Turn off';

  @override
  String get nameContactTitle => 'Name this contact';

  @override
  String get nameContactTooltip => 'Name this contact (only you see it)';

  @override
  String nameContactBody(String tag) {
    return 'A name only you see — it is never sent, and they can’t see or change it. Until you set one, this contact shows as $tag, which comes from their key: it changes if their identity does. It is not proof of who they are — compare the safety number for that.';
  }

  @override
  String silenceBanner(int days) {
    return 'No sign of this person for $days days. Your messages are still being held for them. There are many reasons someone goes quiet — if it matters, reach them another way.';
  }

  @override
  String get burnMenuTitle => 'Burn after reading';

  @override
  String get burnCaveat =>
      'Hidden until opened, then deleted. A screenshot or a photo of the screen still works.';

  @override
  String burnSeconds(int count) {
    return '$count seconds';
  }

  @override
  String burnMinutes(int count) {
    return '$count minutes';
  }

  @override
  String get burnOneMinute => '1 minute';

  @override
  String get burnUnsupported =>
      'This contact\'s app version can\'t burn messages — it would keep this one. Ask them to update.';

  @override
  String get burnTapToReveal => 'Tap to reveal';

  @override
  String get burnSentLabel => 'Burn message';

  @override
  String get burnSenderNote =>
      'Deleted from your device after 24 hours. You won\'t be told when it\'s opened.';

  @override
  String burnExpiresIn(String time) {
    return 'Disappears in $time';
  }

  @override
  String get burnServerStorageCaveat =>
      'Server storage is on, so a copy sits on the relay until their app next collects it — up to 24 hours if it never does.';

  @override
  String get burnReceiptsMenu => 'Burn read receipts';

  @override
  String get burnReceiptsTitle => 'Tell senders when you open a burn message';

  @override
  String get burnReceiptsBody =>
      'Off by default. When on, opening a burn message tells the sender, so their copy disappears at that moment instead of waiting out its 24 hours.';

  @override
  String get burnReceiptsLimit =>
      'This tells them WHEN you read it. Their copy vanishing is itself the signal, so there is no way to have the early deletion without them learning the time you opened it. With this off, their copy simply lives its full 24 hours.';

  @override
  String get burnReceiptsOn =>
      'Senders will be told when you open a burn message.';

  @override
  String get burnReceiptsOff =>
      'Senders are no longer told when you open a burn message.';

  @override
  String get relaysIntro =>
      'Where messages wait for you while you\'re offline. Your contacts are told this list automatically, end-to-end encrypted. Relays can\'t read your messages.';

  @override
  String get relayNightDropName => 'Night Drop relay';

  @override
  String get relayNightDropBody =>
      'Run by the Night Drop project. Encrypted messages wait up to 24 hours.';

  @override
  String get relayOwnBody => 'A relay you added';

  @override
  String get relayAddHint => 'Relay address (…onion)';

  @override
  String get relayAdd => 'Add';

  @override
  String get relayAddNightDrop => 'Add the Night Drop relay';

  @override
  String get relayRemove => 'Remove';

  @override
  String get relayAccessKey => 'Access key';

  @override
  String get relayAccessKeyBody =>
      'If this relay is private, give its operator this key. They allow it with \"nightdrop-relay authorize-client\". A public relay doesn\'t need it.';

  @override
  String get relayAccessKeyCopied => 'Access key copied';

  @override
  String get copy => 'Copy';

  @override
  String relayLimitReached(String max) {
    return 'You can have up to $max relays.';
  }

  @override
  String get relayInvalidOnion =>
      'That isn\'t an onion address. It should be 56 letters and digits ending in .onion.';

  @override
  String get relayRemovedStillChecked =>
      'A relay you remove is still checked for messages for 24 hours.';

  @override
  String get relaysSaved => 'Saved. Your contacts are being told.';

  @override
  String get directOnlyName => 'Direct only';

  @override
  String get directOnlyListEmpty =>
      'No relays: direct only. You receive messages only while Night Drop is online.';

  @override
  String get directOnlyConfirmTitle => 'Remove your last relay?';

  @override
  String get directOnlyConfirmBody =>
      'With no relay, this device never talks to a server:\n• messages reach you only while your app is online, and wait on your contacts\' devices until then\n• new contacts can be added by QR code only\n• no server backup and no server storage\n• no cover traffic\n\nYou can add a relay again at any time.';

  @override
  String get directOnlyConfirm => 'Use direct only';

  @override
  String get homeDirectOnlyNote =>
      'Direct only: you receive messages only while Night Drop is online.';

  @override
  String chatPeerDirectOnly(String name) {
    return '$name receives messages only while their app is online. Messages wait on this device until you\'re both online.';
  }

  @override
  String chatPeerRelaysUnknown(String name) {
    return '$name hasn\'t shared where they receive messages yet. Messages wait on this device until they do.';
  }

  @override
  String get chatSelfDirectOnly =>
      'You\'re on direct only: messages reach you only while your app is online.';

  @override
  String get serverStorageNeedsRelaySelf =>
      'Server storage needs a relay, and you\'re on direct only.';

  @override
  String serverStorageNeedsRelayPeer(String name) {
    return 'Server storage needs a relay on both sides, and $name doesn\'t use one.';
  }

  @override
  String get serverBackupUnavailable =>
      'Server backup is kept on the Night Drop relay, which isn\'t in your list. Save a backup file instead, or add the Night Drop relay in My relays.';

  @override
  String get coverTrafficUnavailable =>
      'Cover traffic hides your activity on a relay. You\'re on direct only, so there\'s no relay to cover.';

  @override
  String get shortCodesUnavailable =>
      'Short codes need a relay. On direct only, add contacts by QR code.';

  @override
  String get openMyRelays => 'My relays';

  @override
  String get setupRelayTitle =>
      'How should messages reach you while you\'re offline?';

  @override
  String get setupRelayNightDrop => 'Night Drop relay';

  @override
  String get setupRecommended => 'Recommended';

  @override
  String get setupRelayNightDropBody =>
      'Encrypted messages wait up to 24 hours on our relay. It can\'t read them.';

  @override
  String get setupRelayOwn => 'My own relay';

  @override
  String get setupRelayOwnBody => 'A relay you or someone you trust runs.';

  @override
  String get setupRelayDirect => 'Direct only';

  @override
  String get setupRelayDirectBody =>
      'No server at all. You receive messages only while the app is online, and you can add contacts by QR code only.';

  @override
  String get relayNotAnswering =>
      'Not answering. Messages to you may be delayed.';

  @override
  String chatPeerDirectOnlySummary(String name) {
    return '$name receives only while online';
  }

  @override
  String chatPeerRelaysUnknownSummary(String name) {
    return 'Messages to $name wait on this device';
  }

  @override
  String get chatSelfDirectOnlySummary => 'You\'re on direct only';

  @override
  String chatPeerOutdatedSummary(String name) {
    return '$name needs to update Night Drop';
  }

  @override
  String chatPeerOutdated(String name) {
    return '$name is on an older version of Night Drop (0.1), which can\'t talk to yours. Your messages wait on this device and go out by themselves once they update. Ask them to update.';
  }

  @override
  String deliveryUpdate(String name) {
    return 'Waiting for $name to update';
  }
}
