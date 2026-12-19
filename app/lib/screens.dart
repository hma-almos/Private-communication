import 'dart:async';
import 'dart:ui' show ImageFilter;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:qr_flutter/qr_flutter.dart';

import 'account.dart';
import 'calls.dart';
import 'core.dart';
import 'groups.dart';
import 'main.dart';
import 'media.dart';

// ------------------------------------------------------------------ helpers

void toast(BuildContext context, String text) {
  ScaffoldMessenger.of(context)
    ..hideCurrentSnackBar()
    // On a desktop window a notice is a small card, not a bar across everything.
    ..showSnackBar(SnackBar(content: Text(text), width: isWide(context) ? 440 : null));
}

/// Keeps content readable on wide desktop windows.
class Centered extends StatelessWidget {
  const Centered({super.key, required this.child, this.width = 640, this.left = false});
  final Widget child;
  final double width;

  /// Hang from the left edge instead of the middle (pages beside the rail).
  final bool left;
  @override
  Widget build(BuildContext context) => Align(
        alignment: left ? Alignment.topLeft : Alignment.topCenter,
        child: ConstrainedBox(constraints: BoxConstraints(maxWidth: width), child: child),
      );
}

/// Opens a secondary page. A phone gets a full screen; a desktop window gets
/// the same page as a panel over the app, so the chat behind stays in view.
Future<T?> openPage<T>(BuildContext context, Widget page) {
  if (!isWide(context)) return Navigator.push<T>(context, MaterialPageRoute(builder: (_) => page));
  return showDialog<T>(
    context: context,
    barrierDismissible: false, // a stray click must not close a half-done step
    barrierColor: const Color(0x33000000),
    // The app behind goes out of focus, like looking through frosted glass.
    builder: (context) => BackdropFilter(
      filter: ImageFilter.blur(sigmaX: 14, sigmaY: 14),
      child: Dialog(
        clipBehavior: Clip.antiAlias,
        insetPadding: const EdgeInsets.all(28),
        backgroundColor: Theme.of(context).brightness == Brightness.dark ? const Color(0xF0241C19) : const Color(0xF0FFEFDF),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(28),
          side: BorderSide(color: Theme.of(context).brightness == Brightness.dark ? const Color(0x1FFFFFFF) : const Color(0xD9FFFFFF)),
        ),
        child: SizedBox(width: 540, height: 780, child: page),
      ),
    ),
  );
}

/// The chat shown beside the list on a desktop window: (id, name).
final selectedChat = ValueNotifier<(int, String)?>(null);

/// Opens a chat: beside the list on a desktop window, as its own screen on a phone.
/// With `replace`, the chat takes the place of the screen it was opened from.
void openChat(BuildContext context, int id, String name, {bool replace = false}) {
  final nav = Navigator.of(context);
  if (isWide(context)) {
    nav.popUntil((r) => r.isFirst);
    selectedChat.value = (id, name);
  } else {
    final route = MaterialPageRoute<void>(builder: (_) => ChatScreen(contact: id, name: name));
    replace ? nav.pushReplacement(route) : nav.push(route);
  }
}

class Avatar extends StatelessWidget {
  const Avatar(this.name, {super.key, this.online = false, this.size = 46, this.icon});
  final String name;
  final bool online;
  final double size;

  /// Shown instead of the initial, for groups.
  final IconData? icon;
  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return Stack(clipBehavior: Clip.none, children: [
      Container(
        width: size,
        height: size,
        alignment: Alignment.center,
        decoration: BoxDecoration(color: c.primaryContainer, borderRadius: BorderRadius.circular(size * .34)),
        child: icon != null
            ? Icon(icon, color: c.secondary, size: size * .5)
            : Text(
                name.isEmpty ? '?' : name.characters.first.toUpperCase(),
                style: display(size * .46, color: c.secondary),
              ),
      ),
      if (online)
        Positioned(
          right: -3,
          bottom: -3,
          child: Container(
            width: 14,
            height: 14,
            decoration: BoxDecoration(
              color: onlineGreen,
              shape: BoxShape.circle,
              border: Border.all(color: c.surface, width: 2.5),
            ),
          ),
        ),
    ]);
  }
}

class Note extends StatelessWidget {
  const Note(this.text, {super.key, this.icon = Icons.info_outline});
  final String text;
  final IconData icon;
  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return Container(
      padding: const EdgeInsets.fromLTRB(14, 12, 16, 12),
      decoration: BoxDecoration(color: c.tertiaryContainer, borderRadius: BorderRadius.circular(16)),
      child: Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Padding(padding: const EdgeInsets.only(top: 1), child: Icon(icon, size: 19, color: c.tertiary)),
        const SizedBox(width: 10),
        Expanded(child: Text(text, style: TextStyle(height: 1.45, fontSize: 13.5, color: c.onTertiaryContainer))),
      ]),
    );
  }
}

class Panel extends StatelessWidget {
  const Panel({super.key, required this.children, this.title});
  final String? title;
  final List<Widget> children;
  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      if (title != null)
        Padding(
          padding: const EdgeInsets.fromLTRB(6, 28, 6, 10),
          child: Text(title!, style: display(18, color: c.onSurface)),
        ),
      Glass(
        radius: 22,
        child: SizedBox(
          width: double.infinity,
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: children),
        ),
      ),
    ]);
  }
}

String statusWord(int s) => switch (s) { 0 => 'Waiting', 1 => 'Sent', 2 => 'Delivered', 3 => 'Read', _ => '' };

String clock(int ms) {
  final t = DateTime.fromMillisecondsSinceEpoch(ms);
  final now = DateTime.now();
  final hm = '${t.hour.toString().padLeft(2, '0')}:${t.minute.toString().padLeft(2, '0')}';
  if (t.year == now.year && t.month == now.month && t.day == now.day) return hm;
  return '${t.day}/${t.month} $hm';
}

/// Rebuilds its data whenever the core reports a change.
mixin CoreListener<T extends StatefulWidget> on State<T> {
  StreamSubscription<Map<String, dynamic>>? _sub;
  Timer? _soon;
  void onCore(Map<String, dynamic> event);

  /// Runs `f` shortly, once, however many events arrive in a burst.
  void soon(VoidCallback f) {
    _soon?.cancel();
    _soon = Timer(const Duration(milliseconds: 80), () {
      if (mounted) f();
    });
  }
  @override
  void initState() {
    super.initState();
    _sub = Core.I.events.listen((e) {
      if (mounted) onCore(e);
    });
  }

  @override
  void dispose() {
    _sub?.cancel();
    _soon?.cancel();
    super.dispose();
  }
}

// ------------------------------------------------------------------ welcome

class WelcomeScreen extends StatefulWidget {
  const WelcomeScreen({super.key});
  @override
  State<WelcomeScreen> createState() => _WelcomeScreenState();
}

class _WelcomeScreenState extends State<WelcomeScreen> {
  final name = TextEditingController();
  bool busy = false;

  Future<void> create() async {
    if (name.text.trim().isEmpty) {
      toast(context, 'Type a name first.');
      return;
    }
    setState(() => busy = true);
    try {
      await AppState.I.createAccount(name.text.trim());
    } catch (e) {
      if (mounted) toast(context, '$e');
    }
    if (mounted) setState(() => busy = false);
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final wide = isWide(context);
    final form = <Widget>[
      if (wide)
        Text('Create your account', style: display(30, color: c.onSurface))
      else ...[
        const Align(alignment: Alignment.centerLeft, child: DirectMark(width: 84)),
        const SizedBox(height: 28),
        Text('Direct chat', style: display(48, color: c.onSurface)),
        const SizedBox(height: 14),
        Text(_pitch, style: TextStyle(fontSize: 17, height: 1.5, color: c.onSurfaceVariant)),
      ],
      const SizedBox(height: 28),
      TextField(
        controller: name,
        autofocus: true,
        maxLength: 40,
        textCapitalization: TextCapitalization.words,
        decoration: const InputDecoration(labelText: 'Your name', counterText: ''),
        onSubmitted: (_) => create(),
      ),
      const SizedBox(height: 6),
      Text('Only people you add will see it. No phone number or email is needed.',
          style: TextStyle(color: c.onSurfaceVariant, fontSize: 13)),
      const SizedBox(height: 22),
      FilledButton(onPressed: busy ? null : create, child: Text(busy ? 'Creating…' : 'Create account')),
      const SizedBox(height: 28),
      const Divider(),
      const SizedBox(height: 18),
      Text('Already have an account?', style: display(16, color: c.onSurface)),
      const SizedBox(height: 4),
      Wrap(spacing: 4, children: [
        TextButton(
          style: TextButton.styleFrom(padding: const EdgeInsets.symmetric(horizontal: 8)),
          onPressed: () => openPage(context, const ReceiveAccountScreen()),
          child: const Text('Move from another device'),
        ),
        TextButton(
          style: TextButton.styleFrom(padding: const EdgeInsets.symmetric(horizontal: 8)),
          onPressed: () => openPage(context, const RestoreScreen()),
          child: const Text('Restore from a backup'),
        ),
      ]),
      const SizedBox(height: 20),
      const Note(
        'Good to know: messages arrive only while both of you are online, and people you add can see your IP address. '
        'Your account lives on this device alone. If you lose the device, the account is gone.',
      ),
    ];
    if (!wide) {
      return Scaffold(
        body: SafeArea(
          child: Centered(
            width: 440,
            child: ListView(padding: const EdgeInsets.fromLTRB(24, 72, 24, 24), children: form),
          ),
        ),
      );
    }
    // Desktop: the name of the app sits in a sunset half, the form in the other.
    final ink = c.onPrimary;
    return Scaffold(
      body: Row(children: [
        Expanded(
          flex: 11,
          child: Container(
            margin: const EdgeInsets.all(14),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(32),
              gradient: const LinearGradient(
                  begin: Alignment.topLeft, end: Alignment.bottomRight, colors: sunset, stops: [0, .4, .72, 1]),
              boxShadow: const [BoxShadow(color: Color(0x40E2682B), blurRadius: 40, spreadRadius: -12, offset: Offset(0, 20))],
            ),
            child: Padding(
              padding: const EdgeInsets.fromLTRB(56, 48, 48, 48),
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                // The mark is drawn in light on the warm pane.
                const DirectMark(width: 96, you: Color(0xFFFFF3E4), ink: Color(0xFFFFF3E4)),
                const Spacer(),
                Text('Direct\nchat', style: display(104, color: ink).copyWith(height: .92)),
                const SizedBox(height: 28),
                ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 460),
                  child: Text(_pitch, style: TextStyle(fontSize: 19, height: 1.5, color: ink.withValues(alpha: .86))),
                ),
              ]),
            ),
          ),
        ),
        Expanded(
          flex: 10,
          child: Center(
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 460),
              child: ListView(shrinkWrap: true, padding: const EdgeInsets.all(32), children: form),
            ),
          ),
        ),
      ]),
    );
  }
}

const _pitch =
    'Your device talks straight to your friend\'s device. No company in the middle, and nothing stored anywhere else.';

// ------------------------------------------------------------------- unlock

class UnlockScreen extends StatefulWidget {
  const UnlockScreen({super.key, required this.overlay});

  /// true: the app is running and was locked. false: first unlock at start.
  final bool overlay;
  @override
  State<UnlockScreen> createState() => _UnlockScreenState();
}

class _UnlockScreenState extends State<UnlockScreen> {
  final code = TextEditingController();
  bool busy = false;
  String? error;

  Future<void> submit() async {
    if (code.text.isEmpty || busy) return;
    final wait = AppState.I.passcodeWait();
    if (wait > 0) {
      setState(() => error = 'Too many wrong tries. Wait $wait seconds.');
      code.clear();
      return;
    }
    setState(() {
      busy = true;
      error = null;
    });
    try {
      if (widget.overlay) {
        if (!await AppState.I.unlock(code.text)) error = 'That passcode is not right.';
      } else {
        await AppState.I.open(code.text);
        AppState.I.passcodeResult(true);
      }
    } catch (e) {
      final wrong = '$e' == 'wrong passcode';
      if (wrong && !widget.overlay) AppState.I.passcodeResult(false);
      error = wrong ? 'That passcode is not right.' : '$e';
    }
    if (mounted) {
      setState(() => busy = false);
      if (error != null) code.clear();
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final body = Scaffold(
      body: Center(
        child: SingleChildScrollView(
          padding: const EdgeInsets.all(24),
          child: ConstrainedBox(
            constraints: const BoxConstraints(maxWidth: 340),
            child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
              const DirectMark(width: 64),
              const SizedBox(height: 22),
              Text('Direct chat is locked', style: display(28, color: c.onSurface)),
              const SizedBox(height: 22),
              TextField(
                controller: code,
                autofocus: true,
                obscureText: true,
                enabled: !busy,
                decoration: InputDecoration(labelText: 'Passcode', errorText: error),
                onSubmitted: (_) => submit(),
              ),
              const SizedBox(height: 14),
              SizedBox(
                width: double.infinity,
                child: FilledButton(onPressed: busy ? null : submit, child: Text(busy ? 'Checking…' : 'Unlock')),
              ),
            ]),
          ),
        ),
      ),
    );
    if (!widget.overlay) return body;
    // Above the navigator there is no Overlay; text fields need one.
    return Overlay(initialEntries: [OverlayEntry(builder: (_) => Backdrop(child: body))]);
  }
}

// --------------------------------------------------------------------- home

class HomeScreen extends StatefulWidget {
  const HomeScreen({super.key});
  @override
  State<HomeScreen> createState() => _HomeScreenState();
}

class _HomeScreenState extends State<HomeScreen> {
  int tab = 0;
  final tabsKey = GlobalKey(); // the tabs keep their state when the window is resized

  static const _tabs = [
    (Icons.chat_bubble_outline, Icons.chat_bubble, 'Chats'),
    (Icons.call_outlined, Icons.call, 'Calls'),
    (Icons.settings_outlined, Icons.settings, 'Settings'),
  ];

  @override
  void initState() {
    super.initState();
    selectedChat.value = null;
  }

  @override
  Widget build(BuildContext context) {
    final tabs = IndexedStack(key: tabsKey, index: tab, children: const [ChatsTab(), CallsTab(), SettingsTab()]);
    if (!isWide(context)) {
      // Phone: one screen at a time, tabs along the bottom.
      return Scaffold(
        body: SafeArea(bottom: false, child: tabs),
        floatingActionButton: tab == 0
            ? FloatingActionButton.extended(
                onPressed: () => openPage(context, const AddContactScreen()),
                icon: const Icon(Icons.person_add_alt_1),
                label: const Text('Add contact'),
              )
            : null,
        bottomNavigationBar: NavigationBar(
          selectedIndex: tab,
          onDestinationSelected: (i) => setState(() => tab = i),
          destinations: [for (final t in _tabs) NavigationDestination(icon: Icon(t.$1), selectedIcon: Icon(t.$2), label: t.$3)],
        ),
      );
    }
    // Desktop: three frosted panes floating on the glow: a rail, then the
    // page. On Chats the page is the list with the open conversation beside it.
    return Scaffold(
      body: Padding(
        padding: const EdgeInsets.all(14),
        child: Row(children: [
          SizedBox(
            width: 88,
            child: Glass(
              radius: 28,
              child: Column(children: [
                const SizedBox(height: 26),
                const DirectMark(width: 44),
                const SizedBox(height: 24),
                for (var i = 0; i < _tabs.length; i++)
                  _RailItem(
                    icon: tab == i ? _tabs[i].$2 : _tabs[i].$1,
                    label: _tabs[i].$3,
                    selected: tab == i,
                    onTap: () => setState(() => tab = i),
                  ),
              ]),
            ),
          ),
          const SizedBox(width: 14),
          if (tab == 0) ...[
            SizedBox(width: 356, child: Glass(radius: 28, child: tabs)),
            const SizedBox(width: 14),
            Expanded(
              child: Glass(
                radius: 28,
                faint: true,
                child: ValueListenableBuilder(
                  valueListenable: selectedChat,
                  builder: (context, chat, _) => chat == null
                      ? const _NoChatOpen()
                      : ChatScreen(key: ValueKey(chat.$1), contact: chat.$1, name: chat.$2, embedded: true),
                ),
              ),
            ),
          ] else
            Expanded(child: tabs),
        ]),
      ),
    );
  }
}

class _RailItem extends StatelessWidget {
  const _RailItem({required this.icon, required this.label, required this.selected, required this.onTap});
  final IconData icon;
  final String label;
  final bool selected;
  final VoidCallback onTap;
  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final fg = selected ? c.onSurface : c.onSurfaceVariant;
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 5),
      child: Semantics(
        button: true,
        selected: selected,
        child: InkWell(
          onTap: onTap,
          borderRadius: BorderRadius.circular(16),
          hoverColor: c.primary.withValues(alpha: .08),
          focusColor: c.primary.withValues(alpha: .16),
          child: SizedBox(
            width: 68,
            child: Padding(
              padding: const EdgeInsets.symmetric(vertical: 6),
              child: Column(mainAxisSize: MainAxisSize.min, children: [
                AnimatedContainer(
                  duration: const Duration(milliseconds: 140),
                  width: 50,
                  height: 38,
                  // The tab you are on is lit from inside.
                  decoration: BoxDecoration(
                    gradient: selected ? yoursGradient(context) : null,
                    borderRadius: BorderRadius.circular(14),
                    boxShadow: selected
                        ? [BoxShadow(color: c.primary.withValues(alpha: .45), blurRadius: 16, spreadRadius: -4, offset: const Offset(0, 8))]
                        : null,
                  ),
                  child: Icon(icon, size: 21, color: selected ? c.onPrimary : fg),
                ),
                const SizedBox(height: 5),
                Text(label, style: TextStyle(fontSize: 11.5, fontWeight: selected ? FontWeight.w700 : FontWeight.w500, color: fg)),
              ]),
            ),
          ),
        ),
      ),
    );
  }
}

/// The right-hand side of the desktop window while no chat is open.
class _NoChatOpen extends StatelessWidget {
  const _NoChatOpen();
  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return Center(
      child: Column(mainAxisSize: MainAxisSize.min, children: [
        const DirectMark(width: 92),
        const SizedBox(height: 26),
        Text('Open a chat', style: display(26, color: c.onSurface)),
        const SizedBox(height: 8),
        Text('Choose someone from the list to read and write here.', style: TextStyle(color: c.onSurfaceVariant, fontSize: 15)),
      ]),
    );
  }
}

class TabTitle extends StatelessWidget {
  const TabTitle(this.text, {super.key});
  final String text;
  @override
  Widget build(BuildContext context) => Padding(
        padding: const EdgeInsets.fromLTRB(22, 26, 20, 12),
        child: Text(text, style: display(36, color: Theme.of(context).colorScheme.onSurface)),
      );
}

class ChatsTab extends StatefulWidget {
  const ChatsTab({super.key});
  @override
  State<ChatsTab> createState() => _ChatsTabState();
}

class _ChatsTabState extends State<ChatsTab> with CoreListener {
  List<dynamic> contacts = [];

  void load() => setState(() => contacts = Core.I.call('contacts') as List<dynamic>);

  @override
  void initState() {
    super.initState();
    load();
  }

  @override
  void onCore(Map<String, dynamic> event) => soon(load);

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final wide = isWide(context);
    return Centered(
      child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Row(children: [
          const Expanded(child: TabTitle('Chats')),
          Padding(
            padding: const EdgeInsets.only(right: 14, top: 14),
            child: IconButton.filledTonal(
              tooltip: 'New group',
              icon: const Icon(Icons.group_add_outlined),
              onPressed: () => openPage(context, const NewGroupScreen()),
            ),
          ),
        ]),
        if (contacts.isEmpty)
          Expanded(
            child: Center(
              child: Padding(
                padding: const EdgeInsets.all(32),
                child: ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 360),
                  child: Column(mainAxisSize: MainAxisSize.min, children: [
                    const DirectMark(width: 76),
                    const SizedBox(height: 22),
                    Text('No chats yet', style: display(24, color: c.onSurface)),
                    const SizedBox(height: 8),
                    Text('Add a contact to start. You swap codes once, in person or over a channel you trust.',
                        textAlign: TextAlign.center, style: TextStyle(color: c.onSurfaceVariant, height: 1.45)),
                  ]),
                ),
              ),
            ),
          )
        else
          Expanded(
            // Rebuilt when another chat is opened, to move the highlight.
            child: ValueListenableBuilder(
              valueListenable: selectedChat,
              builder: (context, _, _) => ListView.builder(
                padding: EdgeInsets.only(top: 4, bottom: wide ? 8 : 96),
                itemCount: contacts.length,
                itemBuilder: (context, i) => _row(context, contacts[i] as Map<String, dynamic>),
              ),
            ),
          ),
        if (wide)
          // On the desktop the main action sits at the foot of the list, not over the conversation.
          Padding(
            padding: const EdgeInsets.fromLTRB(14, 8, 14, 16),
            child: SizedBox(
              width: double.infinity,
              height: 46,
              child: FloatingActionButton.extended(
                heroTag: null,
                onPressed: () => openPage(context, const AddContactScreen()),
                icon: const Icon(Icons.person_add_alt_1),
                label: const Text('Add contact'),
              ),
            ),
          ),
      ]),
    );
  }

  Widget _row(BuildContext context, Map<String, dynamic> k) {
    final c = Theme.of(context).colorScheme;
    final last = k['last'] as Map<String, dynamic>?;
    final waiting = k['waiting'] as int;
    final unread = k['unread'] as int;
    final online = k['online'] == true;
    String line;
    Color lineColor = c.onSurfaceVariant;
    if (waiting > 0) {
      line = 'Waiting to send ($waiting)';
      lineColor = c.tertiary;
    } else if (last != null) {
      final what = switch (last['kind']) {
        'file' => 'File: ${last['file']?['name'] ?? ''}',
        'voice' => 'Voice message ${fmtDuration(last['dur'] as int)}',
        'sticker' => 'Sticker',
        'pack' => 'Sticker pack: ${last['text']}',
        _ => (last['text'] as String).replaceAll('\n', ' '),
      };
      line = (last['out'] == true ? 'You: ' : '') + what;
    } else if (k['connected_once'] != true) {
      line = 'Not connected yet';
    } else {
      line = online ? 'Online' : 'Offline';
    }
    final isGroup = k['group'] == true;
    if (isGroup) {
      if (k['pending'] == true) {
        line = 'Invitation to join';
        lineColor = c.tertiary;
      } else if (last == null) {
        line = '${k['members']} members';
      } else if (last['out'] != true && last['kind'] == 'text' && waiting == 0) {
        line = '${last['from']}: ${(last['text'] as String).replaceAll('\n', ' ')}';
      }
    }
    // Unread chats stand out twice: the name goes heavier and the orange count appears.
    final wide = isWide(context);
    final open = wide && selectedChat.value?.$1 == k['id'];
    return Padding(
      padding: EdgeInsets.symmetric(horizontal: wide ? 10 : 0, vertical: wide ? 1 : 0),
      child: Material(
      color: open ? c.primaryContainer : Colors.transparent,
      borderRadius: BorderRadius.circular(wide ? 14 : 0),
      clipBehavior: Clip.antiAlias,
      child: InkWell(
      onTap: () => openChat(context, k['id'] as int, k['name'] as String),
      child: Padding(
        padding: EdgeInsets.symmetric(horizontal: wide ? 12 : 22, vertical: 11),
        child: Row(children: [
          Avatar(k['name'] as String, online: !isGroup && online, size: 46, icon: isGroup ? Icons.group : null),
          const SizedBox(width: 14),
          Expanded(
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Row(children: [
                Expanded(
                  child: Row(children: [
                    Flexible(
                      child: Text(k['name'] as String,
                          overflow: TextOverflow.ellipsis,
                          style: display(16, color: c.onSurface, weight: unread > 0 ? FontWeight.w700 : FontWeight.w600)),
                    ),
                    if (k['verified'] == true)
                      Padding(
                        padding: const EdgeInsets.only(left: 5),
                        child: Tooltip(message: 'Verified', child: Icon(Icons.verified, size: 16, color: c.secondary)),
                      ),
                  ]),
                ),
                if (last != null)
                  Padding(
                    padding: const EdgeInsets.only(left: 10),
                    child: Text(clock(last['ts'] as int), style: TextStyle(fontSize: 12, color: c.onSurfaceVariant)),
                  ),
              ]),
              const SizedBox(height: 4),
              Row(children: [
                Expanded(
                  child: Text(line,
                      maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(color: lineColor, fontSize: 14, height: 1.3)),
                ),
                if (unread > 0)
                  Container(
                    margin: const EdgeInsets.only(left: 10),
                    constraints: const BoxConstraints(minWidth: 22),
                    padding: const EdgeInsets.symmetric(horizontal: 7, vertical: 2),
                    alignment: Alignment.center,
                    decoration: BoxDecoration(color: c.primary, borderRadius: BorderRadius.circular(99)),
                    child: Text('$unread', style: TextStyle(color: c.onPrimary, fontSize: 12, fontWeight: FontWeight.w700)),
                  ),
              ]),
            ]),
          ),
        ]),
      ),
      ),
      ),
    );
  }
}

class CallsTab extends StatelessWidget {
  const CallsTab({super.key});
  @override
  Widget build(BuildContext context) => Centered(
        left: isWide(context),
        width: isWide(context) ? 760 : 640,
        child: const Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          TabTitle('Calls'),
          Expanded(child: CallHistory()),
        ]),
      );
}

// --------------------------------------------------------------- add contact

class AddContactScreen extends StatefulWidget {
  const AddContactScreen({super.key});
  @override
  State<AddContactScreen> createState() => _AddContactScreenState();
}

class _AddContactScreenState extends State<AddContactScreen> {
  final link = TextEditingController();
  String? myLink;
  String? problem;
  bool reachable = true;

  @override
  void initState() {
    super.initState();
    try {
      final v = Core.I.call('invite') as Map<String, dynamic>;
      myLink = v['link'] as String;
      reachable = v['reachable'] == true;
    } catch (e) {
      problem = '$e';
    }
  }

  void add() {
    try {
      Core.I.call('add_contact', {'link': link.text});
      Navigator.pop(context);
      toast(context, 'Contact added. Connecting…');
    } catch (e) {
      toast(context, '$e');
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return Scaffold(
      appBar: AppBar(title: const Text('Add contact')),
      body: Centered(
        width: 480,
        child: ListView(padding: const EdgeInsets.fromLTRB(20, 0, 20, 32), children: [
          Panel(title: 'Their code', children: [
            Padding(
              padding: const EdgeInsets.all(14),
              child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                TextField(
                  controller: link,
                  minLines: 1,
                  maxLines: 3,
                  decoration: InputDecoration(
                    hintText: 'Paste the code your friend sent (dchat:…)',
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
                const SizedBox(height: 12),
                FilledButton(onPressed: link.text.trim().isEmpty ? null : add, child: const Text('Add contact')),
              ]),
            ),
          ]),
          Panel(title: 'Your code', children: [
            Padding(
              padding: const EdgeInsets.all(14),
              child: myLink == null
                  ? Text(problem ?? 'Could not make a code.')
                  : Column(children: [
                      Container(
                        decoration: BoxDecoration(
                          color: Colors.white, // always white, so it scans in the dark theme too
                          borderRadius: BorderRadius.circular(16),
                          border: Border.all(color: c.outline),
                        ),
                        padding: const EdgeInsets.all(12),
                        child: QrImageView(data: myLink!, size: 220, backgroundColor: Colors.white),
                      ),
                      const SizedBox(height: 12),
                      OutlinedButton.icon(
                        icon: const Icon(Icons.copy, size: 18),
                        label: const Text('Copy code'),
                        onPressed: () {
                          Clipboard.setData(ClipboardData(text: myLink!));
                          toast(context, 'Code copied. It works once, for 24 hours.');
                        },
                      ),
                      const SizedBox(height: 10),
                      Text(
                        'Give this to one person. It works once and stops working after 24 hours. '
                        'Send it only over a channel you trust: whoever uses it first becomes your contact.',
                        style: TextStyle(color: c.onSurfaceVariant, fontSize: 13, height: 1.4),
                      ),
                    ]),
            ),
          ]),
          const SizedBox(height: 16),
          if (!reachable)
            const Note('This network has no IPv6, so nobody can reach this device from here. '
                'Try mobile data or another Wi-Fi, then open this screen again.',
                icon: Icons.wifi_off)
          else
            const Note('If you do not connect within a minute, add each other\'s codes on both devices. '
                'Then both try at the same moment, which gets through most home routers.'),
        ]),
      ),
    );
  }
}

// --------------------------------------------------------------------- chat

class ChatScreen extends StatefulWidget {
  const ChatScreen({super.key, required this.contact, required this.name, this.embedded = false});
  final int contact;
  final String name;

  /// true: shown beside the chat list on a desktop window, not as its own screen.
  final bool embedded;
  @override
  State<ChatScreen> createState() => _ChatScreenState();
}

class _ChatScreenState extends State<ChatScreen> with CoreListener {
  List<dynamic> messages = [];
  Map<String, dynamic> info = {};
  final progress = <String, int>{}; // message id -> bytes moved so far
  bool get isGroup => widget.contact < 0;

  void load() {
    try {
      final m = Core.I.call('messages', {'contact': widget.contact}) as List<dynamic>;
      final i = isGroup
          ? {...Core.I.call('group', {'id': widget.contact}) as Map<String, dynamic>, 'verified': false, 'connected_once': true}
          : Core.I.call('contact', {'id': widget.contact}) as Map<String, dynamic>;
      setState(() {
        messages = m;
        info = i;
      });
      // Looking at the chat counts as reading it.
      if (m.any((x) => x['out'] != true && x['status'] == 10) && !AppState.I.locked) {
        Core.I.call('read', {'contact': widget.contact});
      }
    } catch (_) {
      if (mounted) close(); // contact was deleted
    }
  }

  void close() {
    if (!widget.embedded) {
      Navigator.maybePop(context);
    } else if (selectedChat.value?.$1 == widget.contact) {
      // Not during a build: this can run from initState.
      Future.microtask(() => selectedChat.value = null);
    }
  }

  @override
  void initState() {
    super.initState();
    load();
    AppState.I.addListener(_lockChanged);
  }

  void _lockChanged() {
    if (mounted && !AppState.I.locked) load();
  }

  @override
  void dispose() {
    AppState.I.removeListener(_lockChanged);
    super.dispose();
  }

  @override
  void onCore(Map<String, dynamic> e) {
    if (e['t'] == 'file') {
      if (e['contact'] != widget.contact) return;
      // Progress ticks arrive often: only redraw, reload when it finishes.
      final moving = e['done'] != true && e['failed'] != true || (e['out'] == true && e['have'] != e['size']);
      if (moving) {
        setState(() => progress[e['mid'] as String] = e['have'] as int);
      } else {
        progress.remove(e['mid']);
        load();
      }
      return;
    }
    if (e['t'] == 'net' || e['contact'] == widget.contact || e['id'] == widget.contact) soon(load);
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final name = (info['name'] ?? widget.name) as String;
    final online = info['online'] == true;
    return Scaffold(
      appBar: AppBar(
        automaticallyImplyLeading: !widget.embedded,
        titleSpacing: widget.embedded ? 14 : 0,
        toolbarHeight: widget.embedded ? 68 : null,
        shape: Border(bottom: BorderSide(color: c.outline)),
        title: InkWell(
          borderRadius: BorderRadius.circular(8),
          onTap: openInfo,
          child: Padding(
            padding: const EdgeInsets.symmetric(vertical: 4, horizontal: 4),
            child: Row(children: [
              Avatar(name, online: online, size: 38, icon: isGroup ? Icons.group : null),
              const SizedBox(width: 12),
              Flexible(
                child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                  Row(mainAxisSize: MainAxisSize.min, children: [
                    Flexible(child: Text(name, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 18))),
                    if (info['verified'] == true)
                      Padding(
                        padding: const EdgeInsets.only(left: 4),
                        child: Icon(Icons.verified, size: 16, color: c.secondary),
                      ),
                  ]),
                  Text(
                      isGroup
                          ? (info['left'] == true ? 'You are no longer in this group' : '${(info['members'] as List?)?.length ?? 0} members')
                          : (online ? 'Online · direct and encrypted' : 'Offline · messages wait on this device'),
                      overflow: TextOverflow.ellipsis,
                      // Back to the plain system face under the serif name.
                      style: Theme.of(context)
                          .textTheme
                          .bodySmall
                          ?.copyWith(fontSize: 12.5, letterSpacing: 0, color: c.onSurfaceVariant)),
                ]),
              ),
            ]),
          ),
        ),
        actions: [
          if (!isGroup)
            IconButton(
                tooltip: 'Voice call',
                icon: const Icon(Icons.call_outlined),
                onPressed: () => placeCall(context, widget.contact, name, video: false)),
          if (!isGroup)
            IconButton(
                tooltip: 'Video call',
                icon: const Icon(Icons.videocam_outlined),
                onPressed: () => placeCall(context, widget.contact, name, video: true)),
          IconButton(
              tooltip: isGroup ? 'Group details' : 'Contact details', icon: const Icon(Icons.info_outline), onPressed: openInfo),
          const SizedBox(width: 8),
        ],
      ),
      body: Centered(
        width: 760,
        child: Column(children: [
          if (!isGroup && info['verified'] != true && info['connected_once'] == true)
            Padding(
              padding: const EdgeInsets.fromLTRB(12, 4, 12, 4),
              child: InkWell(
                onTap: openInfo,
                child: Note('Not verified yet. Tap to compare safety numbers with $name.', icon: Icons.shield_outlined),
              ),
            ),
          Expanded(
            child: messages.isEmpty
                ? Center(
                    child: Padding(
                      padding: const EdgeInsets.all(32),
                      child: Text(
                        info['connected_once'] == true
                            ? 'No messages yet. Say hello.'
                            : 'Not connected yet. Both devices need to be online. You can write now; it will send when the connection is made.',
                        textAlign: TextAlign.center,
                        style: TextStyle(color: c.onSurfaceVariant),
                      ),
                    ),
                  )
                : ListView.builder(
                    reverse: true,
                    padding: const EdgeInsets.fromLTRB(12, 8, 12, 8),
                    itemCount: messages.length,
                    itemBuilder: (context, i) => _bubble(context, messages[messages.length - 1 - i] as Map<String, dynamic>),
                  ),
          ),
          if (isGroup && info['pending'] == true)
            // An invitation: nothing is shared with the group until "Join".
            Padding(
              padding: const EdgeInsets.fromLTRB(16, 4, 16, 16),
              child: Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
                Note('${info['invited_by']} invited you to this group. If you join, the other members can see your name and '
                    'IP address, and their devices can connect to yours.'),
                const SizedBox(height: 10),
                Row(children: [
                  Expanded(
                    child: OutlinedButton(
                      style: OutlinedButton.styleFrom(minimumSize: const Size(0, 48)),
                      onPressed: () {
                        Core.I.call('group_delete', {'id': widget.contact});
                        close();
                      },
                      child: const Text('Decline'),
                    ),
                  ),
                  const SizedBox(width: 12),
                  Expanded(
                    child: FilledButton(
                      onPressed: () {
                        Core.I.call('group_accept', {'id': widget.contact});
                        load();
                      },
                      child: const Text('Join'),
                    ),
                  ),
                ]),
              ]),
            )
          else if (isGroup && info['left'] == true)
            Padding(
              padding: const EdgeInsets.all(16),
              child: Text('You can no longer write in this group.', style: TextStyle(color: c.onSurfaceVariant)),
            )
          else
            Composer(contact: widget.contact, onSent: load, textOnly: isGroup),
        ]),
      ),
    );
  }

  void openInfo() => openPage(context, isGroup ? GroupScreen(chat: widget.contact) : ContactScreen(contact: widget.contact));

  Widget _bubble(BuildContext context, Map<String, dynamic> m) {
    final c = Theme.of(context).colorScheme;
    final me = m['out'] == true;
    final status = m['status'] as int;
    final meta = me ? '${clock(m['ts'] as int)} · ${statusWord(status)}' : clock(m['ts'] as int);
    final kind = (m['kind'] ?? 'text') as String;
    if (kind == 'system') {
      // A notice from the app itself, such as "moved to a new device".
      return Padding(
        padding: const EdgeInsets.symmetric(vertical: 8, horizontal: 24),
        child: Text(m['text'] as String,
            textAlign: TextAlign.center, style: TextStyle(fontSize: 13, height: 1.35, color: c.onSurfaceVariant)),
      );
    }
    final from = (m['from'] ?? '') as String;
    // Stickers stand on their own, without a bubble behind them.
    final bare = kind == 'sticker' && (m['file']?['done'] == true);
    return Align(
      alignment: me ? Alignment.centerRight : Alignment.centerLeft,
      child: Container(
        constraints: BoxConstraints(maxWidth: MediaQuery.sizeOf(context).width.clamp(0, 760) * .78),
        margin: const EdgeInsets.symmetric(vertical: 3),
        padding: bare ? const EdgeInsets.symmetric(vertical: 2) : const EdgeInsets.fromLTRB(15, 10, 15, 7),
        // Yours are orange; theirs are plain sheets. The square corner points at the sender.
        decoration: BoxDecoration(
          color: bare || me ? null : c.surfaceContainerLow,
          gradient: me && !bare ? yoursGradient(context) : null,
          boxShadow: bare
              ? null
              : [
                  BoxShadow(
                    color: me ? c.primary.withValues(alpha: .32) : const Color(0x14000000),
                    blurRadius: 18,
                    spreadRadius: -8,
                    offset: const Offset(0, 10),
                  ),
                ],
          borderRadius: BorderRadius.only(
            topLeft: const Radius.circular(20),
            topRight: const Radius.circular(20),
            bottomLeft: Radius.circular(me ? 20 : 5),
            bottomRight: Radius.circular(me ? 5 : 20),
          ),
        ),
        child: Column(crossAxisAlignment: CrossAxisAlignment.end, mainAxisSize: MainAxisSize.min, children: [
          if (!me && from.isNotEmpty)
            Align(
              alignment: Alignment.centerLeft,
              widthFactor: 1,
              child: Padding(
                padding: const EdgeInsets.only(bottom: 2),
                child: Text(from, style: display(12.5, color: me ? c.onPrimary : c.secondary)),
              ),
            ),
          if (kind == 'text')
            SelectableText(m['text'] as String,
                style: TextStyle(color: me ? c.onPrimary : c.onSurface, fontSize: 15, height: 1.42))
          else
            MediaContent(message: m, me: me && !bare, progress: progress[m['mid']]),
          const SizedBox(height: 2),
          Row(mainAxisSize: MainAxisSize.min, children: [
            if (me && status == 0)
              Padding(
                padding: const EdgeInsets.only(right: 3),
                child: Icon(Icons.schedule, size: 11, color: (bare ? c.onSurfaceVariant : c.onPrimary).withValues(alpha: .8)),
              ),
            Text(meta,
                style: TextStyle(fontSize: 11, color: (me && !bare ? c.onPrimary : c.onSurfaceVariant).withValues(alpha: .85))),
          ]),
        ]),
      ),
    );
  }
}

// ------------------------------------------------------------------ contact

class ContactScreen extends StatefulWidget {
  const ContactScreen({super.key, required this.contact});
  final int contact;
  @override
  State<ContactScreen> createState() => _ContactScreenState();
}

class _ContactScreenState extends State<ContactScreen> with CoreListener {
  Map<String, dynamic>? info;

  void load() {
    try {
      final i = Core.I.call('contact', {'id': widget.contact}) as Map<String, dynamic>;
      setState(() => info = i);
    } catch (_) {}
  }

  @override
  void initState() {
    super.initState();
    load();
  }

  @override
  void onCore(Map<String, dynamic> e) => load();

  Future<void> rename() async {
    final ctl = TextEditingController(text: info!['name'] as String);
    final name = await showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Rename contact'),
        content: TextField(controller: ctl, autofocus: true, maxLength: 40, onSubmitted: (v) => Navigator.pop(context, v)),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(context, ctl.text), child: const Text('Save')),
        ],
      ),
    );
    if (name == null || !mounted) return;
    try {
      Core.I.call('rename_contact', {'id': widget.contact, 'name': name});
    } catch (e) {
      toast(context, '$e');
    }
  }

  Future<void> remove() async {
    final name = info!['name'];
    final yes = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text('Delete $name?'),
        content: const Text('This removes the contact and all messages with them from this device. It cannot be undone.'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Cancel')),
          FilledButton(
            style: FilledButton.styleFrom(backgroundColor: Theme.of(context).colorScheme.error),
            onPressed: () => Navigator.pop(context, true),
            child: const Text('Delete'),
          ),
        ],
      ),
    );
    if (yes != true || !mounted) return;
    Core.I.call('delete_contact', {'id': widget.contact});
    Navigator.popUntil(context, (r) => r.isFirst);
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final i = info;
    if (i == null) return Scaffold(appBar: AppBar());
    final name = i['name'] as String;
    final groups = (i['safety_number'] as String).split(' ');
    final addrs = (i['addrs'] as List<dynamic>).cast<String>();
    return Scaffold(
      appBar: AppBar(title: const Text('Contact')),
      body: Centered(
        width: 480,
        child: ListView(padding: const EdgeInsets.fromLTRB(20, 8, 20, 32), children: [
          Row(children: [
            Avatar(name, online: i['online'] == true, size: 68),
            const SizedBox(width: 16),
            Expanded(
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(name, style: display(28, color: c.onSurface)),
                const SizedBox(height: 2),
                Text(i['online'] == true ? 'Online' : (i['connected_once'] == true ? 'Offline' : 'Not connected yet'),
                    style: TextStyle(color: c.onSurfaceVariant)),
              ]),
            ),
            IconButton(tooltip: 'Rename', icon: const Icon(Icons.edit_outlined), onPressed: rename),
          ]),
          Panel(title: 'Safety number', children: [
            Padding(
              padding: const EdgeInsets.all(16),
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                // Set like a block of figures to read aloud: fixed-width digits in a recessed well.
                Container(
                  width: double.infinity,
                  padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 16),
                  decoration: BoxDecoration(color: c.surfaceContainerHighest, borderRadius: BorderRadius.circular(14)),
                  child: Wrap(
                    spacing: 20,
                    runSpacing: 10,
                    alignment: WrapAlignment.center,
                    children: [
                      for (final g in groups)
                        Text(g,
                            style: const TextStyle(
                                fontFamily: 'Consolas',
                                fontFamilyFallback: ['monospace'],
                                fontSize: 19,
                                fontWeight: FontWeight.w600,
                                letterSpacing: 1.5)),
                    ],
                  ),
                ),
                const SizedBox(height: 14),
                Text(
                  'Ask $name to open this screen too and compare the numbers, face to face or on a call. '
                  'If all twelve groups match, nobody is sitting between your two devices.',
                  style: TextStyle(color: c.onSurfaceVariant, height: 1.4),
                ),
              ]),
            ),
            const Divider(),
            SwitchListTile(
              title: const Text('We compared them and they match'),
              subtitle: Text(i['verified'] == true ? 'Verified' : 'Not verified'),
              value: i['verified'] == true,
              onChanged: (v) => Core.I.call('set_verified', {'id': widget.contact, 'verified': v}),
            ),
          ]),
          Panel(title: 'Where their device was last seen', children: [
            Padding(
              padding: const EdgeInsets.all(16),
              child: Text(
                addrs.isEmpty ? 'No address known yet.' : addrs.join('\n'),
                style: const TextStyle(fontFamily: 'Consolas', fontFamilyFallback: ['monospace'], fontSize: 13, height: 1.5),
              ),
            ),
          ]),
          const SizedBox(height: 24),
          OutlinedButton.icon(
            style: OutlinedButton.styleFrom(foregroundColor: c.error, minimumSize: const Size(0, 48)),
            icon: const Icon(Icons.delete_outline),
            label: const Text('Delete contact and messages'),
            onPressed: remove,
          ),
        ]),
      ),
    );
  }
}

// ----------------------------------------------------------------- settings

class SettingsTab extends StatefulWidget {
  const SettingsTab({super.key});
  @override
  State<SettingsTab> createState() => _SettingsTabState();
}

class _SettingsTabState extends State<SettingsTab> with CoreListener {
  Map<String, dynamic> net = {};
  final app = AppState.I;

  void load() => setState(() => net = Core.I.call('net') as Map<String, dynamic>);

  @override
  void initState() {
    super.initState();
    load();
  }

  @override
  void onCore(Map<String, dynamic> e) {
    if (e['t'] == 'net' || e['t'] == 'contact') load();
  }

  Future<String?> ask(String title, {String label = '', String initial = '', bool secret = false, String action = 'Save'}) {
    final ctl = TextEditingController(text: initial);
    return showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(title),
        content: TextField(
          controller: ctl,
          autofocus: true,
          obscureText: secret,
          decoration: InputDecoration(labelText: label),
          onSubmitted: (v) => Navigator.pop(context, v),
        ),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(context, ctl.text), child: Text(action)),
        ],
      ),
    );
  }

  Future<void> rename() async {
    final name = await ask('Your name', initial: app.profile['name'] as String? ?? '');
    if (name == null || !mounted) return;
    try {
      Core.I.call('set_name', {'name': name});
      app.refreshProfile();
    } catch (e) {
      toast(context, '$e');
    }
  }

  Future<void> passcode({required bool remove}) async {
    String? current;
    if (app.hasPasscode) {
      current = await ask('Current passcode', secret: true, action: 'Next');
      if (current == null) return;
    }
    String? next;
    if (!remove) {
      next = await ask('New passcode', label: 'At least 4 characters', secret: true, action: 'Next');
      if (next == null) return;
      final again = await ask('Type it again', secret: true);
      if (again == null || !mounted) return;
      if (again != next) {
        toast(context, 'The two passcodes are different. Nothing was changed.');
        return;
      }
    }
    try {
      await Core.I.callSlow('set_passcode', {'current': current, 'new': next});
      app.refreshProfile();
      if (mounted) toast(context, remove ? 'Passcode removed.' : 'Passcode set. There is no way to recover it, so remember it.');
    } catch (e) {
      if (mounted) toast(context, '$e' == 'wrong passcode' ? 'That passcode is not right.' : '$e');
    }
  }

  Future<void> wipe() async {
    final word = await ask('Erase everything?',
        label: 'Type ERASE to confirm', action: 'Erase');
    if (word == null || !mounted) return;
    if (word.trim() != 'ERASE') {
      toast(context, 'Nothing was erased.');
      return;
    }
    try {
      await app.wipe();
    } catch (e) {
      if (mounted) toast(context, '$e');
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final level = net['level'] as String? ?? 'ok';
    final addrs = ((net['addrs'] as List<dynamic>?) ?? []).cast<String>();
    final (IconData icon, Color color, String head) = switch (level) {
      'good' => (Icons.check_circle, c.secondary, 'Connection is good'),
      'ok' => (Icons.check_circle_outline, c.secondary, 'IPv6 is available'),
      'local' => (Icons.error_outline, c.tertiary, 'Local network only'),
      _ => (Icons.wifi_off, c.error, 'No IPv6 on this network'),
    };
    final wide = isWide(context);
    return Centered(
      left: wide,
      width: wide ? 1120 : 640,
      child: ListView(padding: const EdgeInsets.only(bottom: 32), children: [
        const TabTitle('Settings'),
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 20),
          child: _Columns(split: 3, children: [
            Panel(children: [
              ListTile(
                leading: Avatar(app.profile['name'] as String? ?? '', size: 48),
                contentPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
                title: Text(app.profile['name'] as String? ?? '', style: display(20, color: c.onSurface)),
                subtitle: const Text('Shown to people you add'),
                trailing: const Icon(Icons.edit_outlined),
                onTap: rename,
              ),
            ]),
            Panel(title: 'Connection', children: [
              Padding(
                padding: const EdgeInsets.all(16),
                child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                  Row(children: [
                    Icon(icon, color: color),
                    const SizedBox(width: 8),
                    Text(head, style: display(18, color: c.onSurface)),
                  ]),
                  const SizedBox(height: 8),
                  Text(net['summary'] as String? ?? '', style: const TextStyle(height: 1.4)),
                  const SizedBox(height: 10),
                  Text(
                    '${net['online'] ?? 0} contact(s) connected now · port ${net['port'] ?? ''}'
                    '${addrs.isEmpty ? '' : '\n${addrs.join('\n')}'}',
                    style: TextStyle(
                        fontFamily: 'Consolas',
                        fontFamilyFallback: const ['monospace'],
                        fontSize: 12,
                        height: 1.5,
                        color: c.onSurfaceVariant),
                  ),
                  const SizedBox(height: 8),
                  OutlinedButton(
                    onPressed: () {
                      Core.I.call('retry');
                      load();
                      toast(context, 'Checked again.');
                    },
                    child: const Text('Test again'),
                  ),
                ]),
              ),
            ]),
            Panel(title: 'App lock', children: [
              ListTile(
                leading: const Icon(Icons.lock_outline),
                title: Text(app.hasPasscode ? 'Change passcode' : 'Set a passcode'),
                subtitle: Text(app.hasPasscode
                    ? 'Needed to open the app'
                    : 'Without one, anyone who can open this device can read your chats'),
                onTap: () => passcode(remove: false),
              ),
              if (app.hasPasscode) ...[
                const Divider(),
                ListTile(
                  leading: const Icon(Icons.timer_outlined),
                  title: const Text('Lock when not used for'),
                  trailing: DropdownButton<int>(
                    value: app.autoLockMinutes,
                    underline: const SizedBox(),
                    items: const [
                      DropdownMenuItem(value: 1, child: Text('1 minute')),
                      DropdownMenuItem(value: 5, child: Text('5 minutes')),
                      DropdownMenuItem(value: 15, child: Text('15 minutes')),
                      DropdownMenuItem(value: 60, child: Text('1 hour')),
                    ],
                    onChanged: (v) => app.setAutoLock(v ?? 5),
                  ),
                ),
                const Divider(),
                ListTile(leading: const Icon(Icons.lock), title: const Text('Lock now'), onTap: app.lock),
                const Divider(),
                ListTile(
                  leading: const Icon(Icons.lock_open),
                  title: const Text('Remove passcode'),
                  onTap: () => passcode(remove: true),
                ),
              ],
            ]),
            Panel(title: 'Appearance', children: [
              Padding(
                padding: const EdgeInsets.all(12),
                child: SizedBox(
                  width: double.infinity,
                  child: SegmentedButton<ThemeMode>(
                    segments: const [
                      ButtonSegment(value: ThemeMode.system, label: Text('System')),
                      ButtonSegment(value: ThemeMode.light, label: Text('Light')),
                      ButtonSegment(value: ThemeMode.dark, label: Text('Dark')),
                    ],
                    selected: {app.theme},
                    onSelectionChanged: (s) => app.setTheme(s.first),
                  ),
                ),
              ),
            ]),
            Panel(title: 'Your account', children: [
              ListTile(
                leading: const Icon(Icons.phonelink_outlined),
                title: const Text('Move to a new device'),
                subtitle: const Text('Sends everything directly to the new device, then erases this one'),
                onTap: () => openPage(context, const SendAccountScreen()),
              ),
              const Divider(),
              ListTile(
                leading: const Icon(Icons.save_alt),
                title: const Text('Back up to a file'),
                subtitle: const Text('Encrypted with a recovery phrase. The only way back if this device is lost'),
                onTap: () => makeBackup(context),
              ),
            ]),
            Panel(title: 'Privacy', children: [
              Padding(
                padding: const EdgeInsets.all(16),
                child: Text(
                  'Messages are encrypted from your device to your contact\'s device and stored encrypted here. '
                  'Nothing is sent anywhere else: no analytics, no ads, no crash reports.\n\n'
                  'This app does not hide who you talk to. Your contacts can see your IP address, '
                  'and your internet provider can see which addresses you connect to.',
                  style: TextStyle(height: 1.45, color: c.onSurfaceVariant),
                ),
              ),
            ]),
            Padding(
              padding: const EdgeInsets.only(top: 24),
              child: OutlinedButton.icon(
                style: OutlinedButton.styleFrom(foregroundColor: c.error, minimumSize: const Size(0, 48)),
                icon: const Icon(Icons.delete_forever_outlined),
                label: const Text('Erase everything on this device'),
                onPressed: wipe,
              ),
            ),
          ]),
        ),
      ]),
    );
  }
}

/// One column on a phone; on a desktop window the first `split` children go in
/// a left column and the rest in a right one.
class _Columns extends StatelessWidget {
  const _Columns({required this.split, required this.children});
  final int split;
  final List<Widget> children;
  @override
  Widget build(BuildContext context) {
    Widget col(List<Widget> w) => Column(crossAxisAlignment: CrossAxisAlignment.start, children: w);
    if (!isWide(context)) return col(children);
    // The first child (who you are) heads the page; the rest split in two, so
    // both columns start with a heading at the same height.
    return col([
      Row(children: [Expanded(child: children.first), const SizedBox(width: 24), const Spacer()]),
      Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Expanded(child: col(children.sublist(1, split))),
        const SizedBox(width: 24),
        Expanded(child: col(children.sublist(split))),
      ]),
    ]);
  }
}
