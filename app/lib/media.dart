// Files, pictures, voice messages and stickers inside a conversation.
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:audioplayers/audioplayers.dart';
import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:path_provider/path_provider.dart';
import 'package:record/record.dart';

import 'core.dart';
import 'screens.dart';
import 'stickers.dart';

String fmtSize(int bytes) {
  if (bytes < 1024) return '$bytes B';
  if (bytes < 1024 * 1024) return '${(bytes / 1024).toStringAsFixed(0)} KB';
  if (bytes < 1024 * 1024 * 1024) return '${(bytes / 1024 / 1024).toStringAsFixed(1)} MB';
  return '${(bytes / 1024 / 1024 / 1024).toStringAsFixed(2)} GB';
}

String fmtDuration(int ms) {
  final s = (ms / 1000).round();
  return '${s ~/ 60}:${(s % 60).toString().padLeft(2, '0')}';
}

/// Decrypted bytes of small media, kept in memory only.
class MediaCache {
  static final _map = <String, Future<Uint8List>>{};

  static Future<Uint8List> _get(String key, String cmd, Map<String, dynamic> args) {
    if (_map.length > 200) _map.remove(_map.keys.first);
    return _map[key] ??= Core.I.callSlow(cmd, args).then((v) => base64Decode(v as String)).catchError((Object e) {
      _map.remove(key);
      throw e;
    });
  }

  static Future<Uint8List> attachment(int id) => _get('a$id', 'attachment_read', {'id': id});

  /// A received picture, refused if it would unpack to an absurd size. A
  /// small file can claim to be tens of thousands of pixels wide, which
  /// would use up the device's memory when drawn.
  static Future<Uint8List> picture(int id) => _pictures[id] ??= attachment(id).then((bytes) async {
        final buffer = await ui.ImmutableBuffer.fromUint8List(bytes);
        final d = await ui.ImageDescriptor.encoded(buffer);
        final pixels = d.width * d.height;
        d.dispose();
        buffer.dispose();
        if (pixels > 40 * 1000 * 1000) throw CoreError('picture too large to show');
        return bytes;
      });
  static final _pictures = <int, Future<Uint8List>>{};
  static Future<Uint8List> sticker(int id) => _get('s$id', 'sticker_read', {'id': id});
  static void clear() {
    _map.clear();
    _pictures.clear();
  }
}

/// Shows bytes as a picture; a broken image becomes a small notice, never a crash.
class BytesImage extends StatelessWidget {
  const BytesImage(this.bytes, {super.key, this.size, this.fit = BoxFit.contain, this.cacheWidth});
  final Future<Uint8List> bytes;
  final int? cacheWidth; // decode no larger than this
  final double? size;
  final BoxFit fit;
  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    Widget broken() => SizedBox(
        width: size, height: size, child: Center(child: Icon(Icons.broken_image_outlined, color: c.onSurfaceVariant)));
    return FutureBuilder<Uint8List>(
      future: bytes,
      builder: (context, snap) {
        if (snap.hasError) return broken();
        if (!snap.hasData) return SizedBox(width: size, height: size);
        return Image.memory(snap.data!,
            width: size, height: size, fit: fit, cacheWidth: cacheWidth, gaplessPlayback: true, errorBuilder: (_, __, ___) => broken());
      },
    );
  }
}

/// The part of a message bubble that is not plain text.
class MediaContent extends StatelessWidget {
  const MediaContent({super.key, required this.message, required this.me, this.progress});
  final Map<String, dynamic> message;
  final bool me;
  final int? progress; // bytes moved so far, from live events

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    final fg = me ? c.onPrimary : c.onSurface;
    final kind = message['kind'] as String;
    final file = message['file'] as Map<String, dynamic>?;
    if (file == null) return Text('This message cannot be shown.', style: TextStyle(color: fg));
    final done = file['done'] == true;
    final failed = file['failed'] == true;
    final size = file['size'] as int;
    final id = file['id'] as int;

    if (failed) {
      return _line(Icons.error_outline, 'Could not be received', 'The file was damaged or not allowed.', fg);
    }
    if (!done && file['wanted'] != true && progress == null) {
      // A large file is fetched only when the person asks for it.
      return SizedBox(
        width: 230,
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
          _line(Icons.insert_drive_file_outlined, file['name'] as String, fmtSize(size), fg),
          const SizedBox(height: 6),
          OutlinedButton.icon(
            style: OutlinedButton.styleFrom(foregroundColor: fg, side: BorderSide(color: fg.withValues(alpha: .5))),
            icon: const Icon(Icons.download, size: 18),
            label: const Text('Download'),
            onPressed: () {
              try {
                Core.I.call('download', {'id': id});
              } catch (e) {
                toast(context, '$e');
              }
            },
          ),
        ]),
      );
    }
    if (!done) {
      final have = progress ?? file['have'] as int;
      return SizedBox(
        width: 220,
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
          _line(Icons.downloading, kind == 'file' ? file['name'] as String : 'Receiving…',
              '${fmtSize(have)} of ${fmtSize(size)}', fg),
          const SizedBox(height: 6),
          LinearProgressIndicator(value: size == 0 ? null : have / size, color: fg, backgroundColor: fg.withValues(alpha: .25)),
        ]),
      );
    }
    switch (kind) {
      case 'sticker':
        return BytesImage(MediaCache.attachment(id), size: 140);
      case 'voice':
        return VoicePlayer(source: () => MediaCache.attachment(id), durationMs: message['dur'] as int, color: fg);
      case 'pack':
        return SizedBox(
          width: 220,
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
            _line(Icons.emoji_emotions_outlined, message['text'] as String, 'Sticker pack', fg),
            const SizedBox(height: 6),
            OutlinedButton(
              style: OutlinedButton.styleFrom(foregroundColor: fg, side: BorderSide(color: fg.withValues(alpha: .5))),
              onPressed: () => showPackPreview(context, id),
              child: const Text('View pack'),
            ),
          ]),
        );
    }
    final isImage = (file['mime'] as String).startsWith('image/') && size <= 20 * 1024 * 1024;
    final sending = me && progress != null && progress! < size;
    return Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
      if (isImage)
        GestureDetector(
          onTap: () => Navigator.push(context, MaterialPageRoute(builder: (_) => ImageViewer(file: file))),
          child: ClipRRect(
            borderRadius: BorderRadius.circular(14),
            child: ConstrainedBox(
              constraints: const BoxConstraints(maxWidth: 260, maxHeight: 320),
              child: BytesImage(MediaCache.picture(id), fit: BoxFit.cover, cacheWidth: 800),
            ),
          ),
        )
      else
        InkWell(
          onTap: () => saveAttachment(context, file),
          child: SizedBox(
            width: 230,
            child: _line(Icons.insert_drive_file_outlined, file['name'] as String,
                sending ? 'Sending ${fmtSize(progress!)} of ${fmtSize(size)}' : '${fmtSize(size)} · tap to save', fg),
          ),
        ),
      if ((message['text'] as String).isNotEmpty)
        Padding(
          padding: const EdgeInsets.only(top: 6),
          child: SelectableText(message['text'] as String, style: TextStyle(color: fg, fontSize: 15, height: 1.35)),
        ),
    ]);
  }

  Widget _line(IconData icon, String title, String sub, Color fg) => Row(mainAxisSize: MainAxisSize.min, children: [
        Icon(icon, color: fg, size: 30),
        const SizedBox(width: 8),
        Flexible(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
            Text(title, maxLines: 2, overflow: TextOverflow.ellipsis, style: TextStyle(color: fg, fontWeight: FontWeight.w600)),
            Text(sub, style: TextStyle(color: fg.withValues(alpha: .85), fontSize: 12)),
          ]),
        ),
      ]);
}

/// Writes a decrypted copy of a received file where the person chooses.
Future<void> saveAttachment(BuildContext context, Map<String, dynamic> file) async {
  final name = file['name'] as String;
  try {
    String? path;
    if (Platform.isAndroid) {
      // Android has no "save as" dialog here yet: use the app's files folder.
      final dir = await getExternalStorageDirectory();
      if (dir != null) {
        // Never write over a file saved earlier under the same name.
        path = '${dir.path}/$name';
        for (var n = 2; File(path!).existsSync(); n++) {
          final dot = name.lastIndexOf('.');
          path = dot > 0 ? '${dir.path}/${name.substring(0, dot)} ($n)${name.substring(dot)}' : '${dir.path}/$name ($n)';
        }
      }
    } else {
      path = (await getSaveLocation(suggestedName: name))?.path;
    }
    if (path == null) return;
    await Core.I.callSlow('attachment_export', {'id': file['id'], 'path': path});
    if (context.mounted) toast(context, 'Saved to $path');
  } catch (e) {
    if (context.mounted) toast(context, '$e');
  }
}

class ImageViewer extends StatelessWidget {
  const ImageViewer({super.key, required this.file});
  final Map<String, dynamic> file;
  @override
  Widget build(BuildContext context) => Scaffold(
        backgroundColor: Colors.black,
        appBar: AppBar(
          backgroundColor: Colors.black,
          foregroundColor: Colors.white,
          title: Text(file['name'] as String, style: const TextStyle(color: Colors.white, fontSize: 16)),
          actions: [
            IconButton(tooltip: 'Save', icon: const Icon(Icons.download), onPressed: () => saveAttachment(context, file)),
          ],
        ),
        body: InteractiveViewer(
          maxScale: 6,
          child: Center(child: BytesImage(MediaCache.picture(file['id'] as int))),
        ),
      );
}

// -------------------------------------------------------------------- voice

/// Plays a voice message from memory. Nothing is written to disk.
class VoicePlayer extends StatefulWidget {
  const VoicePlayer({super.key, required this.source, required this.durationMs, required this.color});
  final Future<Uint8List> Function() source;
  final int durationMs;
  final Color color;
  @override
  State<VoicePlayer> createState() => _VoicePlayerState();
}

class _VoicePlayerState extends State<VoicePlayer> {
  AudioPlayer? player;
  bool playing = false;
  int position = 0;
  double rate = 1;
  final subs = <StreamSubscription<dynamic>>[];

  Future<void> toggle() async {
    try {
      if (player == null) {
        final p = player = AudioPlayer();
        subs.add(p.onPositionChanged.listen((d) => setState(() => position = d.inMilliseconds)));
        subs.add(p.onPlayerComplete.listen((_) => setState(() {
              playing = false;
              position = 0;
            })));
      }
      if (playing) {
        await player!.pause();
        setState(() => playing = false);
      } else if (position > 0) {
        await player!.resume();
        setState(() => playing = true);
      } else {
        final bytes = await widget.source();
        await player!.play(BytesSource(bytes, mimeType: 'audio/wav'));
        await player!.setPlaybackRate(rate);
        setState(() => playing = true);
      }
    } catch (e) {
      if (mounted) toast(context, 'This voice message cannot be played here.');
    }
  }

  void speed() {
    setState(() => rate = rate == 1 ? 1.5 : (rate == 1.5 ? 2 : 1));
    player?.setPlaybackRate(rate);
  }

  @override
  void dispose() {
    for (final s in subs) {
      s.cancel();
    }
    player?.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final fg = widget.color;
    final total = widget.durationMs <= 0 ? 1 : widget.durationMs;
    return SizedBox(
      width: 230,
      child: Row(children: [
        IconButton(
          tooltip: playing ? 'Pause' : 'Play',
          onPressed: toggle,
          icon: Icon(playing ? Icons.pause_circle_filled : Icons.play_circle_fill, color: fg, size: 36),
          padding: EdgeInsets.zero,
          constraints: const BoxConstraints(minWidth: 40, minHeight: 40),
        ),
        const SizedBox(width: 6),
        Expanded(
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, mainAxisSize: MainAxisSize.min, children: [
            LinearProgressIndicator(
              value: (position / total).clamp(0, 1).toDouble(),
              color: fg,
              backgroundColor: fg.withValues(alpha: .25),
              minHeight: 4,
            ),
            const SizedBox(height: 4),
            Text(fmtDuration(playing || position > 0 ? position : widget.durationMs),
                style: TextStyle(color: fg.withValues(alpha: .85), fontSize: 12)),
          ]),
        ),
        const SizedBox(width: 6),
        InkWell(
          onTap: speed,
          borderRadius: BorderRadius.circular(99),
          child: Tooltip(
            message: 'Playback speed',
            child: Container(
              padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 3),
              decoration: BoxDecoration(border: Border.all(color: fg.withValues(alpha: .5)), borderRadius: BorderRadius.circular(99)),
              child: Text('${rate == 1.5 ? '1.5' : rate.toInt()}×', style: TextStyle(color: fg, fontSize: 12, fontWeight: FontWeight.w600)),
            ),
          ),
        ),
      ]),
    );
  }
}

/// Records from the microphone into memory as 16 kHz mono sound. The audio
/// only ever reaches storage after the core has encrypted it.
class VoiceRecorder {
  static const sampleRate = 16000;
  static const maxSeconds = 300;
  final _rec = AudioRecorder();
  final _pcm = BytesBuilder(copy: false);
  StreamSubscription<Uint8List>? _sub;
  DateTime? _started;

  bool get active => _started != null;
  int get elapsedMs => _started == null ? 0 : DateTime.now().difference(_started!).inMilliseconds;

  Future<bool> start() async {
    if (!await _rec.hasPermission()) return false;
    _pcm.clear();
    final stream = await _rec
        .startStream(const RecordConfig(encoder: AudioEncoder.pcm16bits, sampleRate: sampleRate, numChannels: 1));
    _sub = stream.listen(_pcm.add);
    _started = DateTime.now();
    return true;
  }

  /// Stops and returns (WAV bytes, length in ms), or null when discarded.
  Future<(Uint8List, int)?> stop({bool discard = false}) async {
    if (_started == null) return null;
    _started = null;
    await _rec.stop();
    await _sub?.cancel();
    _sub = null;
    final pcm = _pcm.takeBytes();
    if (discard || pcm.length < sampleRate) return null; // under half a second
    return (wav(pcm), pcm.length * 1000 ~/ (sampleRate * 2));
  }

  void dispose() {
    _sub?.cancel();
    _rec.dispose();
  }

  static Uint8List wav(Uint8List pcm) {
    final h = ByteData(44);
    void tag(int at, String s) {
      for (var i = 0; i < 4; i++) {
        h.setUint8(at + i, s.codeUnitAt(i));
      }
    }

    tag(0, 'RIFF');
    h.setUint32(4, 36 + pcm.length, Endian.little);
    tag(8, 'WAVE');
    tag(12, 'fmt ');
    h.setUint32(16, 16, Endian.little);
    h.setUint16(20, 1, Endian.little); // PCM
    h.setUint16(22, 1, Endian.little); // mono
    h.setUint32(24, sampleRate, Endian.little);
    h.setUint32(28, sampleRate * 2, Endian.little);
    h.setUint16(32, 2, Endian.little);
    h.setUint16(34, 16, Endian.little);
    tag(36, 'data');
    h.setUint32(40, pcm.length, Endian.little);
    return (BytesBuilder(copy: false)
          ..add(h.buffer.asUint8List())
          ..add(pcm))
        .takeBytes();
  }
}

// ----------------------------------------------------------------- composer

/// The message box: text, attach a file, stickers, and hold-to-record voice.
class Composer extends StatefulWidget {
  const Composer({super.key, required this.contact, required this.onSent, this.textOnly = false});
  final int contact;

  /// Group chats carry text only for now.
  final bool textOnly;
  final VoidCallback onSent;
  @override
  State<Composer> createState() => _ComposerState();
}

enum _Voice { idle, holding, locked, preview }

class _ComposerState extends State<Composer> {
  final input = TextEditingController();
  final focus = FocusNode();
  final recorder = VoiceRecorder();
  final micKey = GlobalKey(); // keeps the hold gesture alive while the row changes
  _Voice voice = _Voice.idle;
  bool cancelHint = false;
  Timer? tick;
  (Uint8List, int)? recorded;
  bool busy = false;

  @override
  void dispose() {
    tick?.cancel();
    recorder.dispose();
    super.dispose();
  }

  void sendText() {
    final text = input.text.trim();
    if (text.isEmpty) return;
    try {
      Core.I.call('send', {'contact': widget.contact, 'text': text});
      input.clear();
      setState(() {});
      widget.onSent();
    } catch (e) {
      toast(context, '$e');
    }
    focus.requestFocus();
  }

  Future<void> attach() async {
    try {
      final files = await openFiles();
      if (files.isEmpty || !mounted) return;
      setState(() => busy = true);
      for (final f in files) {
        await Core.I.callSlow('send_file', {'contact': widget.contact, 'path': f.path, 'name': f.name});
        // Android hands over a private copy; it is not needed once encrypted.
        if (Platform.isAndroid) File(f.path).delete().ignore();
      }
      widget.onSent();
    } catch (e) {
      if (mounted) toast(context, '$e');
    }
    if (mounted) setState(() => busy = false);
  }

  Future<void> startVoice() async {
    try {
      if (!await recorder.start()) {
        if (mounted) toast(context, 'Allow microphone access to record voice messages.');
        return;
      }
    } catch (e) {
      if (mounted) toast(context, 'The microphone could not be started.');
      return;
    }
    tick = Timer.periodic(const Duration(milliseconds: 200), (_) {
      if (recorder.elapsedMs >= VoiceRecorder.maxSeconds * 1000) {
        finishVoice(preview: true);
      } else if (mounted) {
        setState(() {});
      }
    });
    setState(() {
      voice = _Voice.holding;
      cancelHint = false;
    });
  }

  Future<void> finishVoice({bool discard = false, bool preview = false}) async {
    tick?.cancel();
    final r = await recorder.stop(discard: discard);
    if (!mounted) return;
    if (r == null) {
      setState(() => voice = _Voice.idle);
      if (!discard) toast(context, 'Hold the microphone button to record.');
      return;
    }
    if (preview) {
      setState(() {
        recorded = r;
        voice = _Voice.preview;
      });
    } else {
      await sendVoice(r);
    }
  }

  Future<void> sendVoice((Uint8List, int) r) async {
    setState(() {
      voice = _Voice.idle;
      recorded = null;
      busy = true;
    });
    try {
      await Core.I.callSlow('send_voice', {'contact': widget.contact, 'data': base64Encode(r.$1), 'dur': r.$2});
      widget.onSent();
    } catch (e) {
      if (mounted) toast(context, '$e');
    }
    if (mounted) setState(() => busy = false);
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    return SafeArea(
      top: false,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(6, 6, 12, 12),
        child: switch (voice) {
          _Voice.idle || _Voice.holding => _textRow(c),
          _Voice.locked => _lockedRow(c),
          _Voice.preview => _previewRow(c),
        },
      ),
    );
  }

  Widget _textRow(ColorScheme c) {
    final holding = voice == _Voice.holding;
    final empty = input.text.trim().isEmpty || holding;
    return Row(crossAxisAlignment: holding ? CrossAxisAlignment.center : CrossAxisAlignment.end, children: [
      if (holding) ...[
        const SizedBox(width: 10),
        Icon(Icons.fiber_manual_record, color: c.error, size: 16),
        const SizedBox(width: 8),
        Text(fmtDuration(recorder.elapsedMs), style: const TextStyle(fontWeight: FontWeight.w600, fontSize: 16)),
        const SizedBox(width: 12),
        Expanded(
          child: Text(
            cancelHint ? 'Release to cancel' : 'Slide left to cancel · up to lock',
            style: TextStyle(color: cancelHint ? c.error : c.onSurfaceVariant),
            overflow: TextOverflow.ellipsis,
          ),
        ),
      ] else ...[
      if (widget.textOnly) const SizedBox(width: 6),
      if (!widget.textOnly) IconButton(tooltip: 'Send a file', onPressed: busy ? null : attach, icon: const Icon(Icons.attach_file)),
      if (!widget.textOnly)
      IconButton(
        tooltip: 'Stickers',
        onPressed: () => showStickerPicker(context, widget.contact, widget.onSent),
        icon: const Icon(Icons.emoji_emotions_outlined),
      ),
      Expanded(
        child: CallbackShortcuts(
          bindings: {const SingleActivator(LogicalKeyboardKey.enter): sendText},
          child: TextField(
            controller: input,
            focusNode: focus,
            autofocus: true,
            minLines: 1,
            maxLines: 5,
            textCapitalization: TextCapitalization.sentences,
            onChanged: (_) => setState(() {}),
            decoration: InputDecoration(
              hintText: busy ? 'Preparing…' : 'Message',
              // A borderless pill; the ring appears only while typing.
              border: OutlineInputBorder(borderRadius: BorderRadius.circular(26), borderSide: BorderSide.none),
              enabledBorder: OutlineInputBorder(borderRadius: BorderRadius.circular(26), borderSide: BorderSide.none),
              focusedBorder:
                  OutlineInputBorder(borderRadius: BorderRadius.circular(26), borderSide: BorderSide(color: c.secondary, width: 1.5)),
              contentPadding: const EdgeInsets.symmetric(horizontal: 18, vertical: 13),
            ),
          ),
        ),
      ),
      ],
      const SizedBox(width: 8),
      if (!empty || widget.textOnly)
        IconButton.filled(
          tooltip: 'Send',
          onPressed: sendText,
          icon: const Icon(Icons.arrow_upward),
          style: IconButton.styleFrom(minimumSize: const Size(48, 48)),
        )
      else
        // Hold to record; slide left to cancel, up to keep recording hands-free.
        GestureDetector(
          key: micKey,
          onLongPressStart: (_) => startVoice(),
          onLongPressMoveUpdate: (d) {
            if (voice != _Voice.holding) return;
            if (d.offsetFromOrigin.dy < -70) {
              setState(() => voice = _Voice.locked);
            } else {
              final hint = d.offsetFromOrigin.dx < -70;
              if (hint != cancelHint) setState(() => cancelHint = hint);
            }
          },
          onLongPressEnd: (_) {
            if (voice == _Voice.holding) finishVoice(discard: cancelHint);
          },
          child: IconButton.filledTonal(
            tooltip: 'Hold to record a voice message',
            onPressed: () => toast(context, 'Hold to record. Release to send, slide left to cancel, slide up to lock.'),
            icon: const Icon(Icons.mic),
            style: IconButton.styleFrom(
              minimumSize: const Size(48, 48),
              backgroundColor: holding ? c.error : null,
              foregroundColor: holding ? c.onError : null,
            ),
          ),
        ),
    ]);
  }

  Widget _lockedRow(ColorScheme c) {
    return Row(children: [
      const SizedBox(width: 10),
      Icon(Icons.fiber_manual_record, color: c.error, size: 16),
      const SizedBox(width: 8),
      Text(fmtDuration(recorder.elapsedMs), style: const TextStyle(fontWeight: FontWeight.w600, fontSize: 16)),
      const SizedBox(width: 12),
      Expanded(child: Text('Recording', style: TextStyle(color: c.onSurfaceVariant))),
      IconButton(tooltip: 'Discard', onPressed: () => finishVoice(discard: true), icon: Icon(Icons.delete_outline, color: c.error)),
      IconButton.filled(
        tooltip: 'Stop and listen',
        onPressed: () => finishVoice(preview: true),
        icon: const Icon(Icons.stop),
        style: IconButton.styleFrom(minimumSize: const Size(48, 48)),
      ),
    ]);
  }

  Widget _previewRow(ColorScheme c) {
    final r = recorded!;
    return Row(children: [
      IconButton(
        tooltip: 'Discard',
        onPressed: () => setState(() {
          recorded = null;
          voice = _Voice.idle;
        }),
        icon: Icon(Icons.delete_outline, color: c.error),
      ),
      Expanded(
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
          decoration: BoxDecoration(color: c.primaryContainer, borderRadius: BorderRadius.circular(24)),
          child: VoicePlayer(source: () async => r.$1, durationMs: r.$2, color: c.onSurface),
        ),
      ),
      const SizedBox(width: 8),
      IconButton.filled(
        tooltip: 'Send',
        onPressed: () => sendVoice(r),
        icon: const Icon(Icons.arrow_upward),
        style: IconButton.styleFrom(minimumSize: const Size(48, 48)),
      ),
    ]);
  }
}
