// Moving the account between devices, and backup files.
import 'dart:async';

import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:qr_flutter/qr_flutter.dart';

import 'core.dart';
import 'main.dart';
import 'media.dart';
import 'screens.dart';

/// Follows a running transfer by asking the core twice a second.
mixin TransferWatcher<T extends StatefulWidget> on State<T> {
  Map<String, dynamic> status = {'stage': 'waiting'};
  Timer? _poll;

  void watch() {
    _poll?.cancel();
    _poll = Timer.periodic(const Duration(milliseconds: 500), (_) {
      final s = Core.I.call('transfer_status') as Map<String, dynamic>?;
      if (s == null || !mounted) return;
      final changed = s['stage'] != status['stage'];
      setState(() => status = s);
      if (changed) onStage(s['stage'] as String);
    });
  }

  void onStage(String stage) {}

  String get stage => status['stage'] as String;

  @override
  void dispose() {
    _poll?.cancel();
    if (stage != 'done') {
      try {
        Core.I.call('transfer_cancel');
      } catch (_) {}
    }
    super.dispose();
  }
}

class CheckCode extends StatelessWidget {
  const CheckCode(this.code, {super.key});
  final String code;
  @override
  Widget build(BuildContext context) => Text(
        code,
        key: const ValueKey('check-code'),
        textAlign: TextAlign.center,
        style: const TextStyle(fontSize: 44, fontWeight: FontWeight.w700, letterSpacing: 4, fontFamily: 'Consolas', fontFamilyFallback: ['monospace']),
      );
}

class _Progress extends StatelessWidget {
  const _Progress(this.status);
  final Map<String, dynamic> status;
  @override
  Widget build(BuildContext context) {
    final total = (status['total'] as int?) ?? 0, moved = (status['moved'] as int?) ?? 0;
    return Column(children: [
      LinearProgressIndicator(value: total == 0 ? null : moved / total),
      const SizedBox(height: 8),
      Text(total == 0 ? 'Packing your account…' : '${fmtSize(moved)} of ${fmtSize(total)}'),
    ]);
  }
}

// --------------------------------------------------------------- new device

/// On the new device: show a code, wait for the old device, compare digits.
class ReceiveAccountScreen extends StatefulWidget {
  const ReceiveAccountScreen({super.key});
  @override
  State<ReceiveAccountScreen> createState() => _ReceiveAccountScreenState();
}

class _ReceiveAccountScreenState extends State<ReceiveAccountScreen> with TransferWatcher {
  String? link;
  String? problem;
  bool confirmed = false;

  @override
  void initState() {
    super.initState();
    begin();
  }

  void begin() {
    confirmed = false;
    try {
      link = (Core.I.call('transfer_receive') as Map<String, dynamic>)['link'] as String;
      problem = null;
      status = {'stage': 'waiting'};
      watch();
    } catch (e) {
      problem = '$e';
    }
    if (mounted) setState(() {});
  }

  @override
  void onStage(String stage) {
    if (stage == 'done') {
      Navigator.of(context).popUntil((r) => r.isFirst);
      AppState.I.boot().then((_) => AppState.I.say('Your account is on this device now. The passcode did not move with it: set one again in Settings.'));
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return Scaffold(
      appBar: AppBar(title: const Text('Move from another device')),
      body: Centered(
        width: 440,
        child: ListView(padding: const EdgeInsets.fromLTRB(24, 8, 24, 32), children: [
          if (problem != null) ...[
            Note(problem!, icon: Icons.wifi_off),
            const SizedBox(height: 16),
            FilledButton(onPressed: begin, child: const Text('Try again')),
          ] else if (stage == 'waiting') ...[
            const Text('On your old device, open Settings, choose "Move to a new device" and scan or paste this code.',
                style: TextStyle(fontSize: 16, height: 1.4)),
            const SizedBox(height: 20),
            Center(
              child: Container(
                color: Colors.white,
                padding: const EdgeInsets.all(10),
                child: QrImageView(data: link!, size: 230, backgroundColor: Colors.white),
              ),
            ),
            const SizedBox(height: 12),
            Center(
              child: OutlinedButton.icon(
                icon: const Icon(Icons.copy, size: 18),
                label: const Text('Copy code'),
                onPressed: () {
                  Clipboard.setData(ClipboardData(text: link!));
                  toast(context, 'Code copied.');
                },
              ),
            ),
            // Not shown to the eye; lets tests and screen readers get the code.
            Offstage(child: Text(link!, key: const ValueKey('move-link'))),
            const SizedBox(height: 16),
            Text('Both devices must be online, with IPv6. Keep this screen open.',
                textAlign: TextAlign.center, style: TextStyle(color: c.onSurfaceVariant)),
          ] else if (stage == 'code') ...[
            const SizedBox(height: 24),
            const Text('Check code', textAlign: TextAlign.center, style: TextStyle(fontSize: 16)),
            const SizedBox(height: 8),
            CheckCode(status['code'] as String),
            const SizedBox(height: 16),
            Text('Your old device shows a check code too. Confirm on both devices, and only if the numbers are the same. If they differ, go back: someone may be interfering.',
                textAlign: TextAlign.center, style: TextStyle(height: 1.4, color: c.onSurfaceVariant)),
            const SizedBox(height: 20),
            FilledButton(
              onPressed: confirmed
                  ? null
                  : () {
                      Core.I.call('transfer_confirm');
                      setState(() => confirmed = true);
                    },
              child: Text(confirmed ? 'Waiting for the old device…' : 'Codes match'),
            ),
          ] else if (stage == 'moving') ...[
            const SizedBox(height: 32),
            _Progress(status),
          ] else if (stage == 'failed') ...[
            Note('The move did not finish: ${status['error']}', icon: Icons.error_outline),
            const SizedBox(height: 16),
            FilledButton(onPressed: begin, child: const Text('Try again')),
          ] else
            const Center(child: Padding(padding: EdgeInsets.all(32), child: CircularProgressIndicator())),
        ]),
      ),
    );
  }
}

/// On a new device: open a backup file with its recovery phrase.
class RestoreScreen extends StatefulWidget {
  const RestoreScreen({super.key});
  @override
  State<RestoreScreen> createState() => _RestoreScreenState();
}

class _RestoreScreenState extends State<RestoreScreen> {
  final phrase = TextEditingController();
  XFile? file;
  bool busy = false;
  String? error;

  Future<void> restore() async {
    setState(() {
      busy = true;
      error = null;
    });
    try {
      await Core.I.callSlow('restore', {'file': file!.path, 'phrase': phrase.text});
      if (!mounted) return;
      Navigator.of(context).popUntil((r) => r.isFirst);
      await AppState.I.boot();
      AppState.I.say('Your account is restored. The passcode is not part of a backup: set one again in Settings.');
    } catch (e) {
      if (mounted) {
        setState(() {
          busy = false;
          error = '$e' == 'wrong recovery phrase' ? 'That recovery phrase does not open this file.' : '$e';
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    return Scaffold(
      appBar: AppBar(title: const Text('Restore from a backup')),
      body: Centered(
        width: 440,
        child: ListView(padding: const EdgeInsets.fromLTRB(24, 8, 24, 32), children: [
          OutlinedButton.icon(
            style: OutlinedButton.styleFrom(minimumSize: const Size(0, 48)),
            icon: const Icon(Icons.folder_open),
            label: Text(file == null ? 'Choose the backup file' : file!.name),
            onPressed: () async {
              final f = await openFile();
              if (f != null) setState(() => file = f);
            },
          ),
          const SizedBox(height: 16),
          TextField(
            controller: phrase,
            minLines: 2,
            maxLines: 3,
            textCapitalization: TextCapitalization.characters,
            decoration: InputDecoration(labelText: 'Recovery phrase', hintText: 'Ten groups of five letters and digits', errorText: error),
            onChanged: (_) => setState(() {}),
          ),
          const SizedBox(height: 16),
          FilledButton(
            onPressed: busy || file == null || phrase.text.trim().isEmpty ? null : restore,
            child: Text(busy ? 'Restoring…' : 'Restore'),
          ),
          const SizedBox(height: 20),
          const Note('After restoring, your contacts are told that you moved, and the device the backup came from stops working as you. '
              'Messages sent after the backup was made are not in it.'),
        ]),
      ),
    );
  }
}

// --------------------------------------------------------------- old device

/// On the old device: connect to the new one, compare digits, send, erase.
class SendAccountScreen extends StatefulWidget {
  const SendAccountScreen({super.key});
  @override
  State<SendAccountScreen> createState() => _SendAccountScreenState();
}

class _SendAccountScreenState extends State<SendAccountScreen> with TransferWatcher {
  final link = TextEditingController();
  bool started = false;
  bool confirmed = false;

  void start() {
    try {
      Core.I.call('transfer_send', {'link': link.text});
      setState(() {
        started = true;
        confirmed = false;
        status = {'stage': 'waiting'};
      });
      watch();
    } catch (e) {
      toast(context, '$e');
    }
  }

  @override
  Future<void> onStage(String stage) async {
    if (stage != 'done') return;
    // The account now lives on the new device: this one is switched off.
    try {
      await AppState.I.wipe();
    } catch (_) {}
    if (!mounted) return;
    Navigator.of(context).popUntil((r) => r.isFirst);
    toast(context, 'Your account moved to the new device. This device was erased.');
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return Scaffold(
      appBar: AppBar(title: const Text('Move to a new device')),
      body: Centered(
        width: 440,
        child: ListView(padding: const EdgeInsets.fromLTRB(24, 8, 24, 32), children: [
          if (!started || stage == 'failed') ...[
            if (stage == 'failed') ...[
              Note('${status['error']}', icon: Icons.error_outline),
              const SizedBox(height: 16),
            ],
            const Text('On the new device, install Direct chat and choose "Move from another device". Then paste the code it shows here.',
                style: TextStyle(fontSize: 16, height: 1.4)),
            const SizedBox(height: 16),
            TextField(
              controller: link,
              minLines: 1,
              maxLines: 3,
              decoration: InputDecoration(
                hintText: 'Code from the new device (dchat-move:…)',
                suffixIcon: IconButton(
                  tooltip: 'Paste',
                  icon: const Icon(Icons.content_paste),
                  onPressed: () async {
                    final d = await Clipboard.getData(Clipboard.kTextPlain);
                    if (d?.text != null) setState(() => link.text = d!.text!.trim());
                  },
                ),
              ),
              onChanged: (_) => setState(() {}),
            ),
            const SizedBox(height: 16),
            FilledButton(onPressed: link.text.trim().isEmpty ? null : start, child: const Text('Connect')),
            const SizedBox(height: 20),
            const Note('Everything moves: your identity, contacts, chats, files and stickers. '
                'When it is done, this device is erased and your contacts are told you have a new device.'),
          ] else if (stage == 'waiting') ...[
            const SizedBox(height: 32),
            const Center(child: CircularProgressIndicator()),
            const SizedBox(height: 16),
            const Text('Connecting to the new device…', textAlign: TextAlign.center),
          ] else if (stage == 'code') ...[
            const SizedBox(height: 16),
            const Text('Check code', textAlign: TextAlign.center, style: TextStyle(fontSize: 16)),
            const SizedBox(height: 8),
            CheckCode(status['code'] as String),
            const SizedBox(height: 16),
            Text('The new device shows a check code too. Only continue if the numbers are the same.',
                textAlign: TextAlign.center, style: TextStyle(height: 1.4, color: c.onSurfaceVariant)),
            const SizedBox(height: 20),
            FilledButton(
              onPressed: confirmed
                  ? null
                  : () {
                      Core.I.call('transfer_confirm');
                      setState(() => confirmed = true);
                    },
              child: Text(confirmed ? 'Starting…' : 'Codes match'),
            ),
            const SizedBox(height: 8),
            TextButton(onPressed: () => Navigator.pop(context), child: const Text('They are different: cancel')),
          ] else ...[
            const SizedBox(height: 32),
            _Progress(status),
            const SizedBox(height: 12),
            const Text('Keep both devices open and close together on the network.', textAlign: TextAlign.center),
          ],
        ]),
      ),
    );
  }
}

/// Writes a backup file and shows its recovery phrase, once.
Future<void> makeBackup(BuildContext context) async {
  final where = await getSaveLocation(suggestedName: 'direct-chat-backup.dcbak');
  if (where == null || !context.mounted) return;
  showDialog<void>(
    context: context,
    barrierDismissible: false,
    builder: (_) => const AlertDialog(content: Row(children: [CircularProgressIndicator(), SizedBox(width: 16), Text('Writing the backup…')])),
  );
  try {
    final r = await Core.I.callSlow('backup', {'path': where.path}) as Map<String, dynamic>;
    if (!context.mounted) return;
    Navigator.pop(context);
    await showDialog<void>(context: context, barrierDismissible: false, builder: (_) => _PhraseDialog(r['phrase'] as String));
  } catch (e) {
    if (!context.mounted) return;
    Navigator.pop(context);
    toast(context, '$e');
  }
}

class _PhraseDialog extends StatelessWidget {
  const _PhraseDialog(this.phrase);
  final String phrase;
  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final groups = phrase.split('-');
    return AlertDialog(
      title: const Text('Your recovery phrase'),
      content: SizedBox(
        width: 360,
        child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
          Container(
            width: double.infinity,
            padding: const EdgeInsets.all(14),
            decoration: BoxDecoration(color: c.primaryContainer, borderRadius: BorderRadius.circular(12)),
            child: SelectableText(
              '${groups.take(5).join('  ')}\n${groups.skip(5).join('  ')}',
              key: const ValueKey('recovery-phrase'),
              textAlign: TextAlign.center,
              style: const TextStyle(fontFamily: 'Consolas', fontFamilyFallback: ['monospace'], fontSize: 16, height: 1.8, fontWeight: FontWeight.w600),
            ),
          ),
          const SizedBox(height: 14),
          const Text('Write this down and keep it away from the backup file. It is the only thing that opens the file, '
              'and it is not stored anywhere. If you lose your device and have no backup with its phrase, the account is gone.',
              style: TextStyle(height: 1.4)),
        ]),
      ),
      actions: [
        TextButton(
          onPressed: () {
            Clipboard.setData(ClipboardData(text: phrase));
            toast(context, 'Phrase copied. Clear your clipboard after saving it.');
          },
          child: const Text('Copy'),
        ),
        FilledButton(onPressed: () => Navigator.pop(context), child: const Text('I wrote it down')),
      ],
    );
  }
}
