// Bridge to the Rust core (dc_core). Every call is JSON text in, JSON text out.
import 'dart:async';
import 'dart:convert';
import 'dart:ffi';
import 'dart:io';
import 'dart:isolate';
import 'dart:math';

import 'package:ffi/ffi.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';
import 'package:path_provider/path_provider.dart';

typedef _CallC = Pointer<Utf8> Function(Pointer<Utf8>);
typedef _PollC = Pointer<Utf8> Function();
typedef _FreeC = Void Function(Pointer<Utf8>);
typedef _FreeDart = void Function(Pointer<Utf8>);

DynamicLibrary _open() =>
    DynamicLibrary.open(Platform.isWindows ? 'dc_core.dll' : 'libdc_core.so');

/// Safe to run on any isolate: the core keeps its state inside the library.
String _rawCall(String request) {
  final lib = _open();
  final call = lib.lookupFunction<_CallC, _CallC>('dc_call');
  final free = lib.lookupFunction<_FreeC, _FreeDart>('dc_free');
  final req = request.toNativeUtf8();
  final res = call(req);
  malloc.free(req);
  if (res == nullptr) return '{"err":"no reply from the core"}';
  final text = res.toDartString();
  free(res);
  return text;
}

/// Test-only switches (a separate data folder, loopback addresses, a plain
/// key file, auto-answer) exist only in debug builds, or in a build made on
/// purpose with --dart-define=DCHAT_TEST=true. A release build ignores them.
const bool testSwitches = kDebugMode || bool.fromEnvironment('DCHAT_TEST');

String? testEnv(String name) => testSwitches ? Platform.environment[name] : null;

class CoreError implements Exception {
  CoreError(this.message);
  final String message;
  @override
  String toString() => message;
}

class Core {
  Core._();
  static final Core I = Core._();

  late final String dir;
  late final String _secret;
  late final bool _loopback;

  /// Test mode for two copies on one computer (DCHAT_LOOPBACK is set).
  bool get loopback => _loopback;
  late final _PollC _poll;
  late final _FreeDart _free;
  Timer? _timer;
  final _events = StreamController<Map<String, dynamic>>.broadcast();

  /// Events from the core: {t: contact|message|status|net, ...}
  Stream<Map<String, dynamic>> get events => _events.stream;

  bool _started = false;

  Future<void> init() async {
    // Start-up runs again after an account is moved in or restored.
    if (_started) return;
    _started = true;
    // DCHAT_DIR lets a second copy run on one computer for testing.
    final override = testEnv('DCHAT_DIR');
    dir = override ?? (await getApplicationSupportDirectory()).path;
    _loopback = testEnv('DCHAT_LOOPBACK') != null;

    // The device secret lives in the system key store (Android Keystore,
    // Windows Credential Locker). Without it the data folder cannot be opened.
    const storage = FlutterSecureStorage();
    final key = override == null
        ? 'device_secret'
        : 'device_secret_${override.codeUnits.fold<int>(0x811c9dc5, (h, c) => ((h ^ c) * 0x01000193) & 0xffffffff)}';
    // DCHAT_DEVKEY (testing only) shares the plain key file the command-line
    // client uses, so a test can prepare an account for a second copy.
    final keyFile = File('$dir/device.key');
    var secret = testEnv('DCHAT_DEVKEY') != null && keyFile.existsSync()
        ? keyFile.readAsStringSync().trim()
        : await storage.read(key: key);
    if (secret == null) {
      final rnd = Random.secure();
      secret = List.generate(32, (_) => rnd.nextInt(256).toRadixString(16).padLeft(2, '0')).join();
      await storage.write(key: key, value: secret);
    }
    _secret = secret;

    final lib = _open();
    _poll = lib.lookupFunction<_PollC, _PollC>('dc_poll');
    _free = lib.lookupFunction<_FreeC, _FreeDart>('dc_free');
    _timer ??= Timer.periodic(const Duration(milliseconds: 120), (_) => _drain());
  }

  void _drain() {
    while (true) {
      final p = _poll();
      if (p == nullptr) return;
      final text = p.toDartString();
      _free(p);
      _events.add(jsonDecode(text) as Map<String, dynamic>);
    }
  }

  String _request(String cmd, Map<String, dynamic> args) => jsonEncode({
        'cmd': cmd,
        'dir': dir,
        'secret': _secret,
        'loopback': _loopback,
        ...args,
      });

  dynamic _reply(String text) {
    final v = jsonDecode(text) as Map<String, dynamic>;
    if (v.containsKey('err')) throw CoreError(v['err'] as String);
    return v['ok'];
  }

  /// Quick calls (database reads, queueing a message).
  dynamic call(String cmd, [Map<String, dynamic> args = const {}]) =>
      _reply(_rawCall(_request(cmd, args)));

  /// Slow calls (anything that checks a passcode) run off the UI thread.
  Future<dynamic> callSlow(String cmd, [Map<String, dynamic> args = const {}]) async {
    final request = _request(cmd, args);
    return _reply(await Isolate.run(() => _rawCall(request)));
  }
}
