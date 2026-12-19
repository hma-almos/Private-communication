// Private groups: making one, and managing its members.
import 'package:flutter/material.dart';

import 'core.dart';
import 'screens.dart';
import 'theme.dart';

List<Map<String, dynamic>> _people() => (Core.I.call('contacts') as List<dynamic>)
    .cast<Map<String, dynamic>>()
    .where((c) => c['group'] != true)
    .toList();

class NewGroupScreen extends StatefulWidget {
  const NewGroupScreen({super.key});
  @override
  State<NewGroupScreen> createState() => _NewGroupScreenState();
}

class _NewGroupScreenState extends State<NewGroupScreen> {
  final name = TextEditingController();
  final people = _people();
  final picked = <int>{};

  void create() {
    try {
      final chat = Core.I.call('group_create', {'name': name.text, 'contacts': picked.toList()}) as int;
      openChat(context, chat, name.text.trim(), replace: true);
    } catch (e) {
      toast(context, '$e');
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return Scaffold(
      appBar: AppBar(title: const Text('New group')),
      body: Centered(
        width: 480,
        child: ListView(padding: const EdgeInsets.fromLTRB(20, 4, 20, 32), children: [
          TextField(
            controller: name,
            autofocus: true,
            maxLength: 40,
            textCapitalization: TextCapitalization.sentences,
            decoration: const InputDecoration(labelText: 'Group name', counterText: ''),
            onChanged: (_) => setState(() {}),
          ),
          if (people.isEmpty)
            Padding(
              padding: const EdgeInsets.all(24),
              child: Text('Add a contact first. Groups are made from your contacts.',
                  textAlign: TextAlign.center, style: TextStyle(color: c.onSurfaceVariant)),
            )
          else
            Panel(title: 'Members', children: [
              for (final p in people)
                CheckboxListTile(
                  secondary: Avatar(p['name'] as String, online: p['online'] == true, size: 36),
                  title: Text(p['name'] as String),
                  value: picked.contains(p['id']),
                  onChanged: (v) => setState(() => v == true ? picked.add(p['id'] as int) : picked.remove(p['id'])),
                ),
            ]),
          const SizedBox(height: 16),
          FilledButton(
            onPressed: name.text.trim().isEmpty || picked.isEmpty ? null : create,
            child: const Text('Create group'),
          ),
          const SizedBox(height: 16),
          const Note('Up to 50 people. Everyone in a group can see the other members\' names and IP addresses, '
              'because each device sends its messages straight to every other member.'),
        ]),
      ),
    );
  }
}

class GroupScreen extends StatefulWidget {
  const GroupScreen({super.key, required this.chat});
  final int chat;
  @override
  State<GroupScreen> createState() => _GroupScreenState();
}

class _GroupScreenState extends State<GroupScreen> with CoreListener {
  Map<String, dynamic>? group;

  void load() {
    try {
      final g = Core.I.call('group', {'id': widget.chat}) as Map<String, dynamic>;
      setState(() => group = g);
    } catch (_) {}
  }

  @override
  void initState() {
    super.initState();
    load();
  }

  @override
  void onCore(Map<String, dynamic> e) => load();

  void run(String cmd, Map<String, dynamic> args) {
    try {
      Core.I.call(cmd, {'id': widget.chat, ...args});
    } catch (e) {
      toast(context, '$e');
    }
    load();
  }

  Future<bool> sure(String title, String body, String action) async =>
      await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: Text(title),
          content: Text(body),
          actions: [
            TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Cancel')),
            FilledButton(
              style: FilledButton.styleFrom(backgroundColor: Theme.of(context).colorScheme.error),
              onPressed: () => Navigator.pop(context, true),
              child: Text(action),
            ),
          ],
        ),
      ) ==
      true;

  Future<void> rename() async {
    final ctl = TextEditingController(text: group!['name'] as String);
    final name = await showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('Rename group'),
        content: TextField(controller: ctl, autofocus: true, maxLength: 40, onSubmitted: (v) => Navigator.pop(context, v)),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(context, ctl.text), child: const Text('Save')),
        ],
      ),
    );
    if (name != null && mounted) run('group_rename', {'name': name});
  }

  Future<void> add() async {
    final inGroup = (group!['members'] as List<dynamic>).map((m) => m['name']).toSet();
    final others = _people().where((p) => !inGroup.contains(p['name'])).toList();
    if (others.isEmpty) {
      toast(context, 'All your contacts are already in this group.');
      return;
    }
    final id = await showDialog<int>(
      context: context,
      builder: (context) => SimpleDialog(title: const Text('Add a member'), children: [
        for (final p in others)
          SimpleDialogOption(onPressed: () => Navigator.pop(context, p['id'] as int), child: Text(p['name'] as String)),
      ]),
    );
    if (id != null && mounted) run('group_add', {'contact': id});
  }

  Future<void> leave() async {
    final admin = group!['admin'] == true;
    final ok = await sure(
      admin ? 'Delete this group?' : 'Leave this group?',
      admin
          ? 'The group ends for everyone, and its messages are removed from this device.'
          : 'You stop receiving its messages, and they are removed from this device.',
      admin ? 'Delete' : 'Leave',
    );
    if (!ok || !mounted) return;
    run('group_delete', {});
    Navigator.popUntil(context, (r) => r.isFirst);
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final g = group;
    if (g == null) return Scaffold(appBar: AppBar());
    final admin = g['admin'] == true && g['left'] != true;
    final members = (g['members'] as List<dynamic>).cast<Map<String, dynamic>>();
    return Scaffold(
      appBar: AppBar(title: const Text('Group')),
      body: Centered(
        width: 480,
        child: ListView(padding: const EdgeInsets.fromLTRB(20, 8, 20, 32), children: [
          Row(children: [
            Avatar(g['name'] as String, size: 68, icon: Icons.group),
            const SizedBox(width: 16),
            Expanded(
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(g['name'] as String, style: display(28, color: c.onSurface)),
                Text(g['left'] == true ? 'You are no longer in this group' : '${members.length} members',
                    style: TextStyle(color: c.onSurfaceVariant)),
              ]),
            ),
            if (admin) IconButton(tooltip: 'Rename', icon: const Icon(Icons.edit_outlined), onPressed: rename),
          ]),
          if (g['left'] != true)
            Panel(title: 'Members', children: [
              for (final m in members)
                ListTile(
                  leading: Avatar(m['name'] as String, online: m['online'] == true, size: 36),
                  title: Row(children: [
                    Flexible(child: Text(m['name'] as String, overflow: TextOverflow.ellipsis)),
                    if (m['verified'] == true)
                      Padding(padding: const EdgeInsets.only(left: 4), child: Icon(Icons.verified, size: 16, color: c.secondary)),
                  ]),
                  subtitle: m['admin'] == true ? const Text('Manages the group') : null,
                  trailing: admin && m['me'] != true
                      ? IconButton(
                          tooltip: 'Remove from group',
                          icon: Icon(Icons.person_remove_outlined, color: c.error),
                          onPressed: () async {
                            if (await sure('Remove ${m['name']}?', 'They are told, and receive nothing sent after this.', 'Remove')) {
                              run('group_remove', {'fp': m['fp']});
                            }
                          },
                        )
                      : null,
                ),
              if (admin) ...[
                const Divider(),
                ListTile(leading: const Icon(Icons.person_add_alt_1), title: const Text('Add a member'), onTap: add),
              ],
            ]),
          const SizedBox(height: 16),
          const Note('Group messages are text for now. Each one is sent separately and encrypted to every member; '
              'members can see each other\'s names and IP addresses.'),
          const SizedBox(height: 24),
          OutlinedButton.icon(
            style: OutlinedButton.styleFrom(foregroundColor: c.error, minimumSize: const Size(0, 48)),
            icon: const Icon(Icons.logout),
            label: Text(g['left'] == true ? 'Remove from this device' : (admin ? 'Delete group for everyone' : 'Leave group')),
            onPressed: leave,
          ),
        ]),
      ),
    );
  }
}
