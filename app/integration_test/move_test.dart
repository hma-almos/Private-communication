// Phase 4: this app, as a brand-new device, takes over an account from an
// "old device" (the command-line client). Both must show the same check code
// before anything moves. Run with: tools/e2e.sh integration_test/move_test.dart
import 'dart:convert';
import 'dart:io';

import 'package:direct_chat/core.dart';
import 'package:direct_chat/main.dart' as app;
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('account moves from the old device into this app', (t) async {
    Future<void> until(bool Function() ok, String what) async {
      final end = DateTime.now().add(const Duration(seconds: 40));
      while (!ok()) {
        if (DateTime.now().isAfter(end)) {
          final seen = find.byType(Text).evaluate().map((e) => (e.widget as Text).data).toList();
          fail('timed out waiting for $what\non screen: $seen');
        }
        await t.pump(const Duration(milliseconds: 100));
      }
    }

    final cli = Platform.environment['DCHAT_CLI']!;
    final oldDir = '${Platform.environment['DCHAT_DIR']}-old';
    final env = {'DCHAT_LOOPBACK': '1'};
    expect((await Process.run(cli, [oldDir, 'init', 'Mover'], environment: env)).exitCode, 0);
    final old = await Process.start(cli, [oldDir, 'run'], environment: env);
    final out = StringBuffer();
    old.stdout.transform(utf8.decoder).listen(out.write);
    addTearDown(old.kill);
    String? field(String name) => RegExp('"$name": "([^"]*)"').allMatches(out.toString()).lastOrNull?.group(1);
    await until(() => field('fingerprint') != null, 'the old device to start');
    final oldKey = field('fingerprint');

    app.main();
    await until(() => find.text('Move from another device').evaluate().isNotEmpty, 'welcome screen');
    await t.tap(find.text('Move from another device'));
    final linkText = find.byKey(const ValueKey('move-link'), skipOffstage: false);
    await until(() => linkText.evaluate().isNotEmpty, 'the transfer code');
    old.stdin.writeln('move ${(linkText.evaluate().first.widget as Text).data}');

    // Both sides show the same six digits before anything is sent.
    final codeOnScreen = find.byKey(const ValueKey('check-code'));
    await until(() => codeOnScreen.evaluate().isNotEmpty, 'the check code');
    final shown = (codeOnScreen.evaluate().first.widget as Text).data;
    old.stdin.writeln('status');
    await until(() => field('code')?.isNotEmpty == true, 'the old device to report its code');
    expect(field('code'), shown);
    expect((Core.I.call('exists') as Map)['exists'], false);

    // Both devices must be confirmed: the old one alone moves nothing.
    old.stdin.writeln('confirm');
    await t.pump(const Duration(seconds: 2));
    expect((Core.I.call('exists') as Map)['exists'], false);
    await t.tap(find.text('Codes match'));
    await until(() => find.text('No chats yet').evaluate().isNotEmpty, 'the account to arrive');
    final profile = Core.I.call('profile') as Map<String, dynamic>;
    expect(profile['name'], 'Mover');
    expect(profile['fingerprint'], isNot(oldKey)); // a new identity key on the new device
  });
}
