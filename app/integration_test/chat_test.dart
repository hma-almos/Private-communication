// Drives the real app against a second, command-line peer on this machine.
// Run with tools/e2e.sh, which sets DCHAT_DIR, DCHAT_LOOPBACK and DCHAT_CLI.
import 'dart:convert';
import 'dart:io';

import 'package:direct_chat/core.dart';
import 'package:direct_chat/main.dart' as app;
import 'package:direct_chat/stickers.dart';
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

Future<void> until(WidgetTester t, Finder f, {int seconds = 40}) async {
  final end = DateTime.now().add(Duration(seconds: seconds));
  while (f.evaluate().isEmpty) {
    if (DateTime.now().isAfter(end)) {
      final seen = find.byType(Text).evaluate().map((e) => (e.widget as Text).data).toList();
      fail('timed out waiting for $f\non screen: $seen');
    }
    await t.pump(const Duration(milliseconds: 200));
  }
}

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('create account, add a contact, chat both ways', (t) async {
    final cli = Platform.environment['DCHAT_CLI']!;
    final peerDir = '${Platform.environment['DCHAT_DIR']}-peer';
    final env = {'DCHAT_LOOPBACK': '1'};
    final init = await Process.run(cli, [peerDir, 'init', 'Peer'], environment: env);
    expect(init.exitCode, 0, reason: '${init.stdout}${init.stderr}');
    final peer = await Process.start(cli, [peerDir, 'run'], environment: env);
    final out = StringBuffer();
    peer.stdout.transform(utf8.decoder).listen(out.write);
    addTearDown(() => peer.kill());

    app.main();
    await until(t, find.text('Create account'));
    await t.enterText(find.byType(TextField), 'Tester');
    await t.tap(find.text('Create account'));
    await until(t, find.text('No chats yet'));

    // The peer makes a one-time code; the app adds it.
    peer.stdin.writeln('invite');
    final link = RegExp(r'"link": "(dchat:[^"]+)"');
    while (!link.hasMatch(out.toString())) {
      await t.pump(const Duration(milliseconds: 200));
    }
    await t.tap(find.text('Add contact'));
    await until(t, find.text('Their code'));
    await t.enterText(find.byType(TextField), link.firstMatch(out.toString())!.group(1)!);
    await t.pump();
    await t.tap(find.widgetWithText(FilledButton, 'Add contact'));
    await until(t, find.text('Peer'));
    await until(t, find.text('Online'));

    // App -> peer, with the status reaching Delivered then Read.
    await t.tap(find.text('Peer'));
    await until(t, find.byTooltip('Stickers'));
    await t.enterText(find.byType(TextField), 'hello from the app');
    await t.pump();
    await t.tap(find.byTooltip('Send'));
    await until(t, find.textContaining('Delivered'));
    peer.stdin.writeln('read 1');
    await until(t, find.textContaining('· Read'));

    // Peer -> app.
    peer.stdin.writeln('send 1 hi back');
    await until(t, find.text('hi back'));

    // Peer sends a picture; it arrives over the file channel and is shown.
    const png = 'iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAAl0lEQVR4nO3QoREAIBDAsJfMimJ/A2NEUBHf66yz789GB2gN0AFaA3SA1gAdoDVAB2gN0AFaA3SA1gAdoDVAB2gN0AFaA3SA1gAdoDVAB2gN0AFaA3SA1gAdoDVAB2gN0AFaA3SA1gAdoDVAB2gN0AFaA3SA1gAdoDVAB2gN0AFaA3SA1gAdoDVAB2gN0AFaA3SA1gAdoD3gjRHDZKjlYwAAAABJRU5ErkJggg==';
    final pic = File('${Platform.environment['DCHAT_DIR']}-pic.png')..writeAsBytesSync(base64Decode(png));
    peer.stdin.writeln('file 1 ${pic.path}');
    await until(t, find.byType(Image));

    // Make a pack, then send a sticker from the picker.
    final pack = Core.I.call('pack_create', {'name': 'Test pack'}) as int;
    final sticker = Core.I.call('sticker_add', {'pack': pack, 'data': png}) as int;
    while (find.byType(SnackBar).evaluate().isNotEmpty) {
      await t.pump(const Duration(milliseconds: 200)); // let the "Contact added" notice go
    }
    await t.tap(find.byTooltip('Stickers'));
    await until(t, find.text('Test pack'));
    await until(t, find.byKey(ValueKey('sticker-$sticker')));
    await t.tap(find.byKey(ValueKey('sticker-$sticker')));
    await until(t, find.textContaining('· Delivered'));
    expect(find.byType(Image), findsNWidgets(2));

    // The sticker maker: frame, style (background removal runs off-thread),
    // add text, save. The core must accept the result as a valid sticker.
    t.state<NavigatorState>(find.byType(Navigator).first).push(
        MaterialPageRoute<void>(builder: (_) => StickerEditor(pack: pack, photo: base64Decode(png))));
    await until(t, find.text('Next'));
    await t.pump(const Duration(milliseconds: 500));
    await t.tap(find.text('Next'));
    await until(t, find.text('Save sticker'));
    await t.enterText(find.byType(TextField), 'Hi');
    await t.pump();
    await t.tap(find.text('Save sticker'));
    while (((Core.I.call('packs') as List).first['stickers'] as List).length < 2) {
      await t.pump(const Duration(milliseconds: 200));
    }
    await until(t, find.byTooltip('Contact details'));

    // The safety number screen shows twelve groups of five digits.
    await t.pump(const Duration(milliseconds: 500)); // the sticker editor is still fading out
    await t.tap(find.byTooltip('Contact details'));
    await until(t, find.text('Safety number'));
    expect(find.byWidgetPredicate((w) => w is Text && RegExp(r'^\d{5}$').hasMatch(w.data ?? '')), findsNWidgets(12));

    // A group with the peer: made in the app, message delivered to everyone.
    t.state<NavigatorState>(find.byType(Navigator).first).popUntil((r) => r.isFirst);
    await until(t, find.byTooltip('New group'));
    await t.pump(const Duration(milliseconds: 500)); // the details panel is still closing over the list
    await t.tap(find.byTooltip('New group'));
    await until(t, find.text('Create group'));
    await t.pump(const Duration(seconds: 1)); // let the earlier screens finish closing
    // The new-group panel opens over the chat, whose message box is still behind it.
    await t.enterText(find.byType(TextField).last, 'Family');
    await t.tap(find.widgetWithText(CheckboxListTile, 'Peer'));
    await t.pump();
    await t.tap(find.text('Create group'));
    await until(t, find.byTooltip('Group details'));
    await t.pump(const Duration(seconds: 2));
    peer.stdin.writeln('join -1'); // the peer accepts the invitation
    await t.enterText(find.byType(TextField), 'hello group');
    await t.pump();
    await t.tap(find.byTooltip('Send'));
    await until(t, find.textContaining('· Delivered'));
    await t.tap(find.byTooltip('Group details'));
    await until(t, find.text('Manages the group'));
    expect(find.text('2 members'), findsWidgets);
  });
}
