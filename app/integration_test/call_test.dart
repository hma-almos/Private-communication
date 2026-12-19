// Phase 3 exit test: this app calls a second copy of the app on the same
// computer, voice then video, and the time from answer to connected media
// must be under the SRS target of 2 seconds.
// Run with: tools/e2e.sh integration_test/call_test.dart
import 'dart:convert';
import 'dart:io';

import 'package:direct_chat/calls.dart';
import 'package:direct_chat/core.dart';
import 'package:direct_chat/main.dart' as app;
import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';

Future<void> until(WidgetTester t, bool Function() ok, String what, {int seconds = 40}) async {
  final end = DateTime.now().add(Duration(seconds: seconds));
  while (!ok()) {
    if (DateTime.now().isAfter(end)) {
      final seen = find.byType(Text).evaluate().map((e) => (e.widget as Text).data).toList();
      fail('timed out waiting for $what\non screen: $seen');
    }
    await t.pump(const Duration(milliseconds: 100));
  }
}

bool shown(Finder f) => f.evaluate().isNotEmpty;

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  test('only direct IPv6 addresses are offered for calls', () {
    const host6 = '1 1 udp 2122260223 2001:db8:a1::7 50000 typ host generation 0';
    expect(candidateAllowed(host6), isTrue);
    expect(candidateAllowed('1 1 udp 2122260223 fd12:3456::7 50000 typ host'), isTrue);
    expect(candidateAllowed('1 1 udp 2122260223 192.168.1.5 50000 typ host'), isFalse); // IPv4
    expect(candidateAllowed('1 1 udp 1686052607 2001:db8::9 50000 typ srflx raddr :: rport 0'), isFalse); // via STUN
    expect(candidateAllowed('1 1 udp 41885439 2001:db8::9 50000 typ relay'), isFalse); // via TURN
    expect(candidateAllowed('1 1 udp 2122260223 fe80::1 50000 typ host'), isFalse); // link-local
    expect(candidateAllowed('1 1 udp 2122260223 4f1c-88.local 50000 typ host'), isFalse); // hidden name
    expect(candidateAllowed('garbage'), isFalse);
    final sdp = ['v=0', 'a=candidate:$host6', 'a=candidate:1 1 udp 1 10.0.0.2 9 typ host', 'a=fingerprint:sha-256 AA'].join('\r\n');
    expect(filterSdp(sdp), ['v=0', 'a=candidate:$host6', 'a=fingerprint:sha-256 AA'].join('\r\n'));
  });

  testWidgets('voice call and video call connect within the target', (t) async {
    final cli = Platform.environment['DCHAT_CLI']!;
    final dirB = '${Platform.environment['DCHAT_DIR']}-b';
    final env = {'DCHAT_LOOPBACK': '1'};

    // Prepare the other side: an account and a one-time code...
    expect((await Process.run(cli, [dirB, 'init', 'Bea'], environment: env)).exitCode, 0);
    final setup = await Process.start(cli, [dirB, 'run'], environment: env);
    final out = StringBuffer();
    setup.stdout.transform(utf8.decoder).listen(out.write);
    setup.stdin.writeln('invite');
    final link = RegExp(r'"link": "(dchat:[^"]+)"');
    while (!link.hasMatch(out.toString())) {
      await Future<void>.delayed(const Duration(milliseconds: 100));
    }
    setup.stdin.writeln('quit');
    await setup.exitCode;
    // ...then run it as a second copy of the app that answers by itself.
    final other = await Process.start(Platform.environment['DCHAT_APP']!, [],
        environment: {...env, 'DCHAT_DIR': dirB, 'DCHAT_DEVKEY': '1', 'DCHAT_AUTO_ANSWER': '1'});
    addTearDown(other.kill);

    app.main();
    await until(t, () => shown(find.text('Create account')), 'welcome screen');
    await t.enterText(find.byType(TextField), 'Tester');
    await t.tap(find.text('Create account'));
    await until(t, () => shown(find.text('No chats yet')), 'home');
    Core.I.call('add_contact', {'link': link.firstMatch(out.toString())!.group(1)!});
    await until(t, () => shown(find.text('Bea')) && shown(find.text('Online')), 'the other app to connect');
    await t.tap(find.text('Bea'));
    await until(t, () => shown(find.byTooltip('Voice call')), 'chat screen');

    for (final video in [false, true]) {
      await t.tap(find.byTooltip(video ? 'Video call' : 'Voice call'));
      await until(t, () => shown(find.text('Direct and encrypted')), '${video ? 'video' : 'voice'} call to connect');
      final ms = CallManager.I.setupMs!;
      // ignore: avoid_print
      print('CALL SETUP ${video ? 'video' : 'voice'}: $ms ms from answer to connected');
      expect(ms, lessThan(2000));
      await t.pump(const Duration(seconds: 3)); // let media run a little
      expect(CallManager.I.phase, CallPhase.active);
      await t.tap(find.byTooltip('End call'));
      await until(t, () => !CallManager.I.busy, 'call to end');
      await t.pump(const Duration(seconds: 1));
    }

    final log = Core.I.call('calls') as List<dynamic>;
    expect(log.length, 2);
    expect(log.every((c) => c['answered'] == true && c['out'] == true && (c['dur'] as int) >= 2500), isTrue);
    expect(log.first['video'], true);
  });
}
