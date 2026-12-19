// Sticker picker, pack manager, pack preview, and the sticker maker.
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:file_selector/file_selector.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';

import 'core.dart';
import 'media.dart';
import 'screens.dart';

List<Map<String, dynamic>> loadPacks() => (Core.I.call('packs') as List<dynamic>).cast<Map<String, dynamic>>();

/// A light/dark checker pattern so see-through areas are visible.
class Checker extends StatelessWidget {
  const Checker({super.key, required this.child});
  final Widget child;
  @override
  Widget build(BuildContext context) => CustomPaint(painter: _CheckerPainter(Theme.of(context).colorScheme.outline), child: child);
}

class _CheckerPainter extends CustomPainter {
  _CheckerPainter(this.color);
  final Color color;
  @override
  void paint(Canvas canvas, Size size) {
    final p = Paint()..color = color.withValues(alpha: .45);
    const s = 12.0;
    for (var y = 0; y * s < size.height; y++) {
      for (var x = y % 2; x * s < size.width; x += 2) {
        canvas.drawRect(Rect.fromLTWH(x * s, y * s, s, s), p);
      }
    }
  }

  @override
  bool shouldRepaint(_CheckerPainter old) => old.color != color;
}

// ------------------------------------------------------------------- picker

Future<void> showStickerPicker(BuildContext context, int contact, VoidCallback onSent) => showModalBottomSheet(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      builder: (_) => FractionallySizedBox(heightFactor: .6, child: StickerPicker(contact: contact, onSent: onSent)),
    );

class StickerPicker extends StatefulWidget {
  const StickerPicker({super.key, required this.contact, required this.onSent});
  final int contact;
  final VoidCallback onSent;
  @override
  State<StickerPicker> createState() => _StickerPickerState();
}

class _StickerPickerState extends State<StickerPicker> {
  List<Map<String, dynamic>> packs = loadPacks();
  int current = 0;

  Future<void> manage() async {
    await Navigator.push(context, MaterialPageRoute(builder: (_) => StickersScreen(contact: widget.contact, onSent: widget.onSent)));
    if (mounted) setState(() => packs = loadPacks());
  }

  void send(int sticker) {
    try {
      Core.I.call('send_sticker', {'contact': widget.contact, 'id': sticker});
      widget.onSent();
      Navigator.pop(context);
    } catch (e) {
      toast(context, '$e');
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    if (current >= packs.length) current = 0;
    final ids = packs.isEmpty ? <int>[] : (packs[current]['stickers'] as List<dynamic>).cast<int>();
    return Column(children: [
      Padding(
        padding: const EdgeInsets.symmetric(horizontal: 12),
        child: Row(children: [
          Expanded(
            child: SingleChildScrollView(
              scrollDirection: Axis.horizontal,
              child: Row(children: [
                for (var i = 0; i < packs.length; i++)
                  Padding(
                    padding: const EdgeInsets.only(right: 6),
                    child: ChoiceChip(
                      label: Text(packs[i]['name'] as String),
                      selected: i == current,
                      onSelected: (_) => setState(() => current = i),
                    ),
                  ),
              ]),
            ),
          ),
          TextButton.icon(onPressed: manage, icon: const Icon(Icons.tune, size: 18), label: const Text('My packs')),
        ]),
      ),
      Expanded(
        child: ids.isEmpty
            ? Center(
                child: Padding(
                  padding: const EdgeInsets.all(24),
                  child: Column(mainAxisSize: MainAxisSize.min, children: [
                    Text(packs.isEmpty ? 'No stickers yet' : 'This pack is empty',
                        style: const TextStyle(fontSize: 18, fontWeight: FontWeight.w600)),
                    const SizedBox(height: 6),
                    Text('Make your own from a photo, or save a pack a friend sends you.',
                        textAlign: TextAlign.center, style: TextStyle(color: c.onSurfaceVariant)),
                    const SizedBox(height: 14),
                    FilledButton(onPressed: manage, child: const Text('Create sticker')),
                  ]),
                ),
              )
            : GridView.builder(
                padding: const EdgeInsets.all(12),
                gridDelegate: const SliverGridDelegateWithMaxCrossAxisExtent(maxCrossAxisExtent: 96, mainAxisSpacing: 8, crossAxisSpacing: 8),
                itemCount: ids.length,
                itemBuilder: (context, i) => InkWell(
                  borderRadius: BorderRadius.circular(12),
                  onTap: () => send(ids[i]),
                  child: Padding(
                    padding: const EdgeInsets.all(4),
                    child: BytesImage(MediaCache.sticker(ids[i]), key: ValueKey('sticker-${ids[i]}')),
                  ),
                ),
              ),
      ),
    ]);
  }
}

// ------------------------------------------------------------- pack preview

Future<void> showPackPreview(BuildContext context, int attachment) => showModalBottomSheet(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      builder: (_) => FractionallySizedBox(heightFactor: .7, child: PackPreview(attachment: attachment)),
    );

class PackPreview extends StatefulWidget {
  const PackPreview({super.key, required this.attachment});
  final int attachment;
  @override
  State<PackPreview> createState() => _PackPreviewState();
}

class _PackPreviewState extends State<PackPreview> {
  Map<String, dynamic>? pack;
  String? error;
  bool saved = false;

  @override
  void initState() {
    super.initState();
    Core.I.callSlow('pack_preview', {'att': widget.attachment}).then((v) {
      if (mounted) {
        setState(() {
          pack = v as Map<String, dynamic>;
          saved = pack!['saved'] == true;
        });
      }
    }).catchError((Object e) {
      if (mounted) setState(() => error = '$e');
    });
  }

  Future<void> save() async {
    try {
      await Core.I.callSlow('pack_save', {'att': widget.attachment});
      if (mounted) {
        setState(() => saved = true);
        toast(context, 'Pack saved. Find it under the sticker button.');
      }
    } catch (e) {
      if (mounted) toast(context, '$e');
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    if (error != null) {
      return Center(child: Padding(padding: const EdgeInsets.all(24), child: Text(error!, textAlign: TextAlign.center)));
    }
    final p = pack;
    if (p == null) return const Center(child: CircularProgressIndicator());
    final images = (p['stickers'] as List<dynamic>).cast<String>();
    return Column(crossAxisAlignment: CrossAxisAlignment.stretch, children: [
      Padding(
        padding: const EdgeInsets.symmetric(horizontal: 20),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Text(p['name'] as String, style: const TextStyle(fontSize: 22, fontWeight: FontWeight.w700)),
          Text('${images.length} ${images.length == 1 ? 'sticker' : 'stickers'} · ${p['author_known'] == true ? 'made by ${p['author_name']}' : 'maker is not one of your contacts'}',
              style: TextStyle(color: c.onSurfaceVariant)),
        ]),
      ),
      Expanded(
        child: GridView.builder(
          padding: const EdgeInsets.all(16),
          gridDelegate: const SliverGridDelegateWithMaxCrossAxisExtent(maxCrossAxisExtent: 96, mainAxisSpacing: 8, crossAxisSpacing: 8),
          itemCount: images.length,
          itemBuilder: (context, i) => BytesImage(Future.value(base64Decode(images[i]))),
        ),
      ),
      SafeArea(
        top: false,
        child: Padding(
          padding: const EdgeInsets.fromLTRB(20, 0, 20, 16),
          child: FilledButton(onPressed: saved ? null : save, child: Text(saved ? 'Saved' : 'Save pack')),
        ),
      ),
    ]);
  }
}

// ------------------------------------------------------------- pack manager

class StickersScreen extends StatefulWidget {
  const StickersScreen({super.key, this.contact, this.onSent});

  /// When opened from a chat, packs can be shared straight into it.
  final int? contact;
  final VoidCallback? onSent;
  @override
  State<StickersScreen> createState() => _StickersScreenState();
}

class _StickersScreenState extends State<StickersScreen> {
  List<Map<String, dynamic>> packs = loadPacks();

  void reload() => setState(() => packs = loadPacks());

  void run(String cmd, Map<String, dynamic> args) {
    try {
      Core.I.call(cmd, args);
    } catch (e) {
      toast(context, '$e');
    }
    reload();
  }

  Future<String?> askName(String title, String initial) {
    final ctl = TextEditingController(text: initial);
    return showDialog<String>(
      context: context,
      builder: (context) => AlertDialog(
        title: Text(title),
        content: TextField(
          controller: ctl,
          autofocus: true,
          maxLength: 40,
          decoration: const InputDecoration(labelText: 'Pack name'),
          onSubmitted: (v) => Navigator.pop(context, v),
        ),
        actions: [
          TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(context, ctl.text), child: const Text('Save')),
        ],
      ),
    );
  }

  Future<void> newPack() async {
    final name = await askName('New pack', '');
    if (name != null && mounted) run('pack_create', {'name': name});
  }

  Future<void> fromPhoto(int pack) async {
    final f = await openFile(acceptedTypeGroups: const [
      XTypeGroup(label: 'Photos', extensions: ['jpg', 'jpeg', 'png', 'webp', 'bmp'])
    ]);
    if (f == null || !mounted) return;
    final bytes = await f.readAsBytes();
    if (Platform.isAndroid) File(f.path).delete().ignore();
    if (!mounted) return;
    await Navigator.push(context, MaterialPageRoute(builder: (_) => StickerEditor(pack: pack, photo: bytes)));
    reload();
  }

  Future<void> asIs(int pack) async {
    final files = await openFiles(acceptedTypeGroups: const [
      XTypeGroup(label: 'Sticker images', extensions: ['png', 'gif', 'webp'])
    ]);
    for (final f in files) {
      final bytes = await f.readAsBytes();
      if (Platform.isAndroid) File(f.path).delete().ignore();
      if (!mounted) return;
      run('sticker_add', {'pack': pack, 'data': base64Encode(bytes)});
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return Scaffold(
      appBar: AppBar(title: const Text('My sticker packs')),
      floatingActionButton:
          FloatingActionButton.extended(onPressed: newPack, icon: const Icon(Icons.add), label: const Text('New pack')),
      body: Centered(
        child: packs.isEmpty
            ? Center(
                child: Padding(
                  padding: const EdgeInsets.all(32),
                  child: Text('No packs yet. Make one, then add stickers from your photos.',
                      textAlign: TextAlign.center, style: TextStyle(color: c.onSurfaceVariant)),
                ),
              )
            : ListView(padding: const EdgeInsets.fromLTRB(20, 0, 20, 96), children: [
                for (var i = 0; i < packs.length; i++) _pack(context, packs[i], i),
              ]),
      ),
    );
  }

  Widget _pack(BuildContext context, Map<String, dynamic> p, int index) {
    final c = Theme.of(context).colorScheme;
    final id = p['id'] as int;
    final own = p['own'] == true;
    final ids = (p['stickers'] as List<dynamic>).cast<int>();
    return Padding(
      padding: const EdgeInsets.only(top: 16),
      child: Panel(children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 10, 6, 0),
          child: Row(children: [
            Expanded(
              child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Text(p['name'] as String, style: const TextStyle(fontSize: 17, fontWeight: FontWeight.w700)),
                Text('${ids.length} ${ids.length == 1 ? 'sticker' : 'stickers'}${own ? '' : ' · made by ${p['author_name']}'}',
                    style: TextStyle(color: c.onSurfaceVariant, fontSize: 13)),
              ]),
            ),
            IconButton(
              tooltip: 'Move up',
              onPressed: index == 0 ? null : () => run('pack_move', {'id': id, 'up': true}),
              icon: const Icon(Icons.arrow_upward, size: 20),
            ),
            IconButton(
              tooltip: 'Move down',
              onPressed: index == packs.length - 1 ? null : () => run('pack_move', {'id': id, 'up': false}),
              icon: const Icon(Icons.arrow_downward, size: 20),
            ),
            PopupMenuButton<String>(
              onSelected: (v) async {
                if (v == 'rename') {
                  final name = await askName('Rename pack', p['name'] as String);
                  if (name != null && mounted) run('pack_rename', {'id': id, 'name': name});
                } else if (v == 'share') {
                  run('send_pack', {'contact': widget.contact, 'pack': id});
                  widget.onSent?.call();
                  if (context.mounted) toast(context, 'Pack sent.');
                } else if (v == 'delete') {
                  run('pack_delete', {'id': id});
                }
              },
              itemBuilder: (_) => [
                if (widget.contact != null && ids.isNotEmpty) const PopupMenuItem(value: 'share', child: Text('Send pack in this chat')),
                if (own) const PopupMenuItem(value: 'rename', child: Text('Rename')),
                const PopupMenuItem(value: 'delete', child: Text('Delete pack')),
              ],
            ),
          ]),
        ),
        if (ids.isNotEmpty)
          Padding(
            padding: const EdgeInsets.all(12),
            child: Wrap(spacing: 8, runSpacing: 8, children: [
              for (final s in ids)
                Tooltip(
                  message: own ? 'Hold to remove' : '',
                  child: InkWell(
                    onLongPress: own ? () => run('sticker_delete', {'pack': id, 'id': s}) : null,
                    child: BytesImage(MediaCache.sticker(s), size: 72, key: ValueKey('m$s')),
                  ),
                ),
            ]),
          ),
        if (own)
          Padding(
            padding: const EdgeInsets.fromLTRB(12, 4, 12, 12),
            child: Wrap(spacing: 8, runSpacing: 8, children: [
              FilledButton.tonalIcon(
                onPressed: () => fromPhoto(id),
                icon: const Icon(Icons.auto_fix_high, size: 18),
                label: const Text('Create sticker'),
              ),
              OutlinedButton(onPressed: () => asIs(id), child: const Text('Add image or GIF as it is')),
            ]),
          ),
      ]),
    );
  }
}

// ------------------------------------------------------------ sticker maker

const _side = 512;

class _Job {
  _Job(this.rgba, this.removeBackground, this.tolerance, this.outline);
  final Uint8List rgba;
  final bool removeBackground;
  final double tolerance;
  final bool outline;
}

/// Runs off the UI thread. Pixels are RGBA, `_side` x `_side`.
Uint8List _process(_Job j) {
  final px = Uint8List.fromList(j.rgba);
  const n = _side * _side;
  if (j.removeBackground) {
    // The background is taken to be the colour around the edge of the
    // picture. Everything close to it and connected to the edge is cleared.
    var r = 0, g = 0, b = 0, count = 0;
    void sample(int i) {
      r += px[i * 4];
      g += px[i * 4 + 1];
      b += px[i * 4 + 2];
      count++;
    }

    for (var k = 0; k < _side; k++) {
      sample(k);
      sample(n - 1 - k);
      sample(k * _side);
      sample(k * _side + _side - 1);
    }
    r ~/= count;
    g ~/= count;
    b ~/= count;
    final limit = j.tolerance * j.tolerance;
    bool isBackground(int i) {
      final dr = px[i * 4] - r, dg = px[i * 4 + 1] - g, db = px[i * 4 + 2] - b;
      return dr * dr + dg * dg + db * db <= limit;
    }

    final seen = Uint8List(n);
    final queue = Int32List(n);
    var head = 0, tail = 0;
    void visit(int i) {
      if (seen[i] == 0 && isBackground(i)) {
        seen[i] = 1;
        queue[tail++] = i;
      }
    }

    for (var k = 0; k < _side; k++) {
      visit(k);
      visit(n - 1 - k);
      visit(k * _side);
      visit(k * _side + _side - 1);
    }
    while (head < tail) {
      final i = queue[head++];
      final x = i % _side;
      if (x > 0) visit(i - 1);
      if (x < _side - 1) visit(i + 1);
      if (i >= _side) visit(i - _side);
      if (i < n - _side) visit(i + _side);
    }
    for (var i = 0; i < n; i++) {
      if (seen[i] == 1) px.fillRange(i * 4, i * 4 + 4, 0);
    }
  }
  if (j.outline) {
    // White border: every clear pixel within a few pixels of the subject.
    const radius = 7;
    final dist = Int32List(n);
    for (var i = 0; i < n; i++) {
      dist[i] = px[i * 4 + 3] > 127 ? 0 : 1 << 20;
    }
    for (var y = 0; y < _side; y++) {
      for (var x = 0; x < _side; x++) {
        final i = y * _side + x;
        if (x > 0 && dist[i - 1] + 1 < dist[i]) dist[i] = dist[i - 1] + 1;
        if (y > 0 && dist[i - _side] + 1 < dist[i]) dist[i] = dist[i - _side] + 1;
      }
    }
    for (var y = _side - 1; y >= 0; y--) {
      for (var x = _side - 1; x >= 0; x--) {
        final i = y * _side + x;
        if (x < _side - 1 && dist[i + 1] + 1 < dist[i]) dist[i] = dist[i + 1] + 1;
        if (y < _side - 1 && dist[i + _side] + 1 < dist[i]) dist[i] = dist[i + _side] + 1;
      }
    }
    for (var i = 0; i < n; i++) {
      if (dist[i] > 0 && dist[i] <= radius) px.fillRange(i * 4, i * 4 + 4, 255);
    }
  }
  return px;
}

/// Photo to sticker in two steps: frame it, then style it. All on the device.
class StickerEditor extends StatefulWidget {
  const StickerEditor({super.key, required this.pack, required this.photo});
  final int pack;
  final Uint8List photo;
  @override
  State<StickerEditor> createState() => _StickerEditorState();
}

class _StickerEditorState extends State<StickerEditor> {
  final cropKey = GlobalKey();
  final finalKey = GlobalKey();
  final caption = TextEditingController();
  Uint8List? base; // the framed square, RGBA
  ui.Image? styled;
  bool removeBackground = true;
  double tolerance = 60;
  bool outline = true;
  bool busy = false;
  int job = 0;

  Future<ui.Image> _capture(GlobalKey key, int side) async {
    final box = key.currentContext!.findRenderObject() as RenderRepaintBoundary;
    return box.toImage(pixelRatio: side / box.size.width);
  }

  Future<void> next() async {
    setState(() => busy = true);
    final img = await _capture(cropKey, _side);
    final data = await img.toByteData(format: ui.ImageByteFormat.rawRgba);
    base = data!.buffer.asUint8List();
    await restyle();
  }

  Future<void> restyle() async {
    final mine = ++job;
    setState(() => busy = true);
    final out = await compute(_process, _Job(base!, removeBackground, tolerance, outline && removeBackground));
    final done = Completer<ui.Image>();
    ui.decodeImageFromPixels(out, _side, _side, ui.PixelFormat.rgba8888, done.complete);
    final img = await done.future;
    if (!mounted || mine != job) return;
    setState(() {
      styled = img;
      busy = false;
    });
  }

  Future<void> save() async {
    setState(() => busy = true);
    try {
      // A sticker may be at most 1 MB; shrink until it fits.
      for (final side in [512, 384, 256]) {
        final img = await _capture(finalKey, side);
        final png = (await img.toByteData(format: ui.ImageByteFormat.png))!.buffer.asUint8List();
        if (png.length <= 1024 * 1024 || side == 256) {
          await Core.I.callSlow('sticker_add', {'pack': widget.pack, 'data': base64Encode(png)});
          break;
        }
      }
      if (mounted) Navigator.pop(context);
    } catch (e) {
      if (mounted) {
        toast(context, '$e');
        setState(() => busy = false);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final framing = base == null;
    return Scaffold(
      appBar: AppBar(title: Text(framing ? 'Frame the photo' : 'Style the sticker')),
      body: Centered(
        width: 440,
        child: ListView(padding: const EdgeInsets.fromLTRB(20, 4, 20, 24), children: [
          Center(
            child: Container(
              width: 300,
              height: 300,
              clipBehavior: Clip.antiAlias,
              decoration: BoxDecoration(borderRadius: BorderRadius.circular(16), border: Border.all(color: c.outline)),
              child: framing
                  ? RepaintBoundary(
                      key: cropKey,
                      child: InteractiveViewer(
                        minScale: 1,
                        maxScale: 8,
                        child: Image.memory(widget.photo, width: 300, height: 300, fit: BoxFit.cover,
                            errorBuilder: (_, __, ___) => const Center(child: Text('This photo cannot be opened.'))),
                      ),
                    )
                  : Checker(
                      child: RepaintBoundary(
                        key: finalKey,
                        child: Stack(fit: StackFit.expand, children: [
                          if (styled != null) RawImage(image: styled, fit: BoxFit.fill),
                          if (caption.text.trim().isNotEmpty)
                            Positioned(
                              left: 8,
                              right: 8,
                              bottom: 10,
                              child: _CaptionText(caption.text.trim()),
                            ),
                        ]),
                      ),
                    ),
            ),
          ),
          const SizedBox(height: 16),
          if (framing) ...[
            Text('Drag to move. Pinch or scroll to zoom. What is inside the square becomes the sticker.',
                textAlign: TextAlign.center, style: TextStyle(color: c.onSurfaceVariant)),
            const SizedBox(height: 16),
            FilledButton(onPressed: busy ? null : next, child: const Text('Next')),
          ] else ...[
            Panel(children: [
              SwitchListTile(
                title: const Text('Remove background'),
                subtitle: const Text('Works best on a plain background'),
                value: removeBackground,
                onChanged: (v) {
                  removeBackground = v;
                  restyle();
                },
              ),
              if (removeBackground) ...[
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 16),
                  child: Row(children: [
                    const Text('Less'),
                    Expanded(
                      child: Slider(
                        min: 10,
                        max: 160,
                        value: tolerance,
                        onChanged: (v) => setState(() => tolerance = v),
                        onChangeEnd: (_) => restyle(),
                      ),
                    ),
                    const Text('More'),
                  ]),
                ),
                const Divider(),
                SwitchListTile(
                  title: const Text('White outline'),
                  value: outline,
                  onChanged: (v) {
                    outline = v;
                    restyle();
                  },
                ),
              ],
              const Divider(),
              Padding(
                padding: const EdgeInsets.all(12),
                child: TextField(
                  controller: caption,
                  maxLength: 24,
                  decoration: const InputDecoration(labelText: 'Text on the sticker (optional)', counterText: ''),
                  onChanged: (_) => setState(() {}),
                ),
              ),
            ]),
            const SizedBox(height: 16),
            Row(children: [
              Expanded(
                child: OutlinedButton(
                  style: OutlinedButton.styleFrom(minimumSize: const Size(0, 48)),
                  onPressed: busy ? null : () => setState(() => base = styled = null),
                  child: const Text('Back'),
                ),
              ),
              const SizedBox(width: 12),
              Expanded(
                child: FilledButton(onPressed: busy || styled == null ? null : save, child: Text(busy ? 'Working…' : 'Save sticker')),
              ),
            ]),
          ],
        ]),
      ),
    );
  }
}

/// White letters with a dark edge, readable on any picture.
class _CaptionText extends StatelessWidget {
  const _CaptionText(this.text);
  final String text;
  @override
  Widget build(BuildContext context) {
    TextStyle style(Paint? stroke) => TextStyle(
          fontSize: 34,
          fontWeight: FontWeight.w900,
          height: 1.05,
          color: stroke == null ? Colors.white : null,
          foreground: stroke,
        );
    final edge = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 6
      ..strokeJoin = StrokeJoin.round
      ..color = const Color(0xFF14232B);
    return Stack(alignment: Alignment.center, children: [
      Text(text, textAlign: TextAlign.center, style: style(edge)),
      Text(text, textAlign: TextAlign.center, style: style(null)),
    ]);
  }
}
