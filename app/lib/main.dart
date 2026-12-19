import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'calls.dart';
import 'core.dart';
import 'media.dart';
import 'screens.dart';
import 'theme.dart';

export 'theme.dart';

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  runApp(const DirectChatApp());
}

enum Stage { loading, failed, welcome, unlock, ready }

/// For short notices from anywhere in the app.
final messengerKey = GlobalKey<ScaffoldMessengerState>();

/// App-wide state: where we are in start-up, the lock, and preferences.
class AppState extends ChangeNotifier {
  static final AppState I = AppState();

  Stage stage = Stage.loading;
  String? error;
  bool locked = false;
  bool hasPasscode = false;
  ThemeMode theme = ThemeMode.system;
  int autoLockMinutes = 5;
  Map<String, dynamic> profile = {};
  Timer? _idle;
  DateTime? _pausedAt;

  Future<void> boot() async {
    try {
      await Core.I.init();
      final e = Core.I.call('exists') as Map<String, dynamic>;
      if (e['exists'] != true) {
        stage = Stage.welcome;
      } else if (e['passcode'] == true) {
        stage = Stage.unlock;
      } else {
        await open(null);
        return;
      }
    } catch (e) {
      stage = Stage.failed;
      error = '$e';
    }
    notifyListeners();
  }

  Future<void> createAccount(String name) async {
    Core.I.call('create', {'name': name});
    await open(null);
  }

  Future<void> open(String? passcode) async {
    profile = await Core.I.callSlow('open', {'passcode': passcode}) as Map<String, dynamic>;
    hasPasscode = profile['passcode'] == true;
    final t = Core.I.call('setting', {'key': 'theme'});
    theme = ThemeMode.values.firstWhere((m) => m.name == t, orElse: () => ThemeMode.system);
    autoLockMinutes = (Core.I.call('setting', {'key': 'autolock'}) as int?) ?? 5;
    await CallManager.I.init();
    stage = Stage.ready;
    locked = false;
    touch();
    notifyListeners();
  }

  void refreshProfile() {
    profile = Core.I.call('profile') as Map<String, dynamic>;
    hasPasscode = profile['passcode'] == true;
    touch();
    notifyListeners();
  }

  void setTheme(ThemeMode m) {
    theme = m;
    Core.I.call('set_setting', {'key': 'theme', 'value': m.name});
    notifyListeners();
  }

  void setAutoLock(int minutes) {
    autoLockMinutes = minutes;
    Core.I.call('set_setting', {'key': 'autolock', 'value': minutes});
    touch();
    notifyListeners();
  }

  /// Any tap or key press restarts the auto-lock countdown.
  void touch() {
    _idle?.cancel();
    if (stage == Stage.ready && hasPasscode && !locked) {
      _idle = Timer(Duration(minutes: autoLockMinutes), lock);
    }
  }

  void say(String text) => messengerKey.currentState?.showSnackBar(SnackBar(content: Text(text), duration: const Duration(seconds: 8)));

  void lock() {
    if (stage == Stage.ready && hasPasscode && !locked) {
      locked = true;
      messengerKey.currentState?.clearSnackBars(); // nothing readable stays on the lock screen
      notifyListeners();
    }
  }

  // ---- wrong passcodes are slowed down, and the count survives a restart ----

  File get _triesFile => File('${Core.I.dir}/tries.json');

  Map<String, dynamic> _tries() {
    try {
      return jsonDecode(_triesFile.readAsStringSync()) as Map<String, dynamic>;
    } catch (_) {
      return {'fails': 0, 'until': 0};
    }
  }

  /// Seconds still to wait before another passcode may be tried.
  int passcodeWait() {
    final left = ((_tries()['until'] as int) - DateTime.now().millisecondsSinceEpoch) / 1000;
    return left > 0 ? left.ceil() : 0;
  }

  void passcodeResult(bool ok) {
    try {
      if (ok) {
        if (_triesFile.existsSync()) _triesFile.deleteSync();
        return;
      }
      final fails = (_tries()['fails'] as int) + 1;
      // Five free tries, then 5 s, 10 s, 20 s ... up to an hour.
      final wait = fails < 5 ? 0 : (5 * (1 << (fails - 5).clamp(0, 10))).clamp(0, 3600);
      _triesFile.writeAsStringSync(jsonEncode({'fails': fails, 'until': DateTime.now().millisecondsSinceEpoch + wait * 1000}));
    } catch (_) {}
  }

  Future<bool> unlock(String passcode) async {
    final ok = await Core.I.callSlow('check_passcode', {'passcode': passcode}) == true;
    passcodeResult(ok);
    if (ok) {
      locked = false;
      touch();
      notifyListeners();
    }
    return ok;
  }

  void paused() => _pausedAt ??= DateTime.now();

  void resumed() {
    final at = _pausedAt;
    _pausedAt = null;
    if (at != null && DateTime.now().difference(at) >= Duration(minutes: autoLockMinutes)) lock();
  }

  Future<void> wipe() async {
    await Core.I.callSlow('wipe');
    MediaCache.clear();
    profile = {};
    hasPasscode = false;
    locked = false;
    stage = Stage.welcome;
    notifyListeners();
  }
}


class DirectChatApp extends StatefulWidget {
  const DirectChatApp({super.key});
  @override
  State<DirectChatApp> createState() => _DirectChatAppState();
}

class _DirectChatAppState extends State<DirectChatApp> with WidgetsBindingObserver {
  final app = AppState.I;
  final call = CallManager.I;
  final messenger = messengerKey;

  void _callChanged() {
    // Say once why a call ended ("No answer", "not online", ...).
    final note = call.notice;
    if (note != null && !call.busy) {
      call.notice = null;
      if (app.locked) return; // names stay off the lock screen
      messenger.currentState?.showSnackBar(SnackBar(content: Text(note)));
    }
  }

  @override
  void initState() {
    super.initState();
    call.addListener(_callChanged);
    WidgetsBinding.instance.addObserver(this);
    HardwareKeyboard.instance.addHandler(_key);
    app.boot();
  }

  bool _key(KeyEvent e) {
    app.touch();
    return false;
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState s) {
    if (s == AppLifecycleState.paused || s == AppLifecycleState.hidden) app.paused();
    if (s == AppLifecycleState.resumed) app.resumed();
  }

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: Listenable.merge([app, call]),
      builder: (context, _) => MaterialApp(
        title: 'Direct chat',
        scaffoldMessengerKey: messenger,
        debugShowCheckedModeBanner: false,
        theme: buildTheme(Brightness.light),
        darkTheme: buildTheme(Brightness.dark),
        themeMode: app.theme,
        // The lock sits above every screen, so nothing shows through it.
        builder: (context, child) => Listener(
          behavior: HitTestBehavior.translucent,
          onPointerDown: (_) => app.touch(),
          child: Stack(children: [
            // While locked the app underneath is neither drawn nor exposed
            // to screen readers or keyboard focus.
            Offstage(
              offstage: app.locked,
              child: ExcludeSemantics(
                excluding: app.locked,
                child: ExcludeFocus(excluding: app.locked || call.busy, child: child!),
              ),
            ),
            if (app.locked) const Positioned.fill(child: UnlockScreen(overlay: true)),
            if (call.busy) const Positioned.fill(child: CallOverlay()),
          ]),
        ),
        home: switch (app.stage) {
          Stage.loading => const Scaffold(body: Center(child: CircularProgressIndicator())),
          Stage.failed => Scaffold(
              body: Center(
                child: Padding(
                  padding: const EdgeInsets.all(24),
                  child: Text('Direct chat could not start.\n\n${app.error}', textAlign: TextAlign.center),
                ),
              ),
            ),
          Stage.welcome => const WelcomeScreen(),
          Stage.unlock => const UnlockScreen(overlay: false),
          Stage.ready => const HomeScreen(),
        },
      ),
    );
  }
}
