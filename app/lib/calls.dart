// One-to-one voice and video calls.
//
// Media runs over WebRTC (DTLS-SRTP), device to device. There are no STUN or
// TURN servers: only this device's own IPv6 addresses are offered. The call
// set-up messages travel inside the encrypted chat session, and the core
// signs the media encryption fingerprints with the identity keys, so a call
// can only be with the verified contact.
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math';
import 'dart:typed_data';

import 'package:audioplayers/audioplayers.dart';
import 'package:flutter/material.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'core.dart';
import 'main.dart';
import 'media.dart';
import 'screens.dart';

enum CallPhase { idle, calling, ringing, connecting, active }

/// True if a network candidate may be used: a direct ("host") IPv6 address.
/// Relayed, server-discovered, IPv4, link-local and name-hidden candidates
/// are all refused. `anyHost` is only for testing two copies on one computer.
bool candidateAllowed(String candidate, {bool anyHost = false}) {
  final p = candidate.trim().split(RegExp(r'\s+'));
  if (p.length < 8 || p[6] != 'typ' || p[7] != 'host') return false;
  if (anyHost) return true;
  final ip = p[4].toLowerCase();
  if (!ip.contains(':')) return false; // IPv4 or a hidden ".local" name
  final first = int.tryParse(ip.split(':').first, radix: 16) ?? 0;
  final global = first & 0xe000 == 0x2000;
  final uniqueLocal = first & 0xfe00 == 0xfc00;
  return global || uniqueLocal;
}

/// Removes candidates that are not allowed from a session description.
String filterSdp(String sdp, {bool anyHost = false}) => sdp
    .split('\r\n')
    .where((l) => !l.startsWith('a=candidate:') || candidateAllowed(l.substring(2), anyHost: anyHost))
    .join('\r\n');

class CallManager extends ChangeNotifier {
  CallManager._();
  static final CallManager I = CallManager._();
  static const ringSeconds = 45;

  CallPhase phase = CallPhase.idle;
  int contact = 0;
  String name = '';
  String callId = '';
  bool video = false;
  bool outgoing = false;
  bool muted = false;
  bool cameraOn = true;
  bool weakLink = false; // video paused to keep the voice clear
  bool peerRinging = false;
  String? notice; // shown once after a call ends
  DateTime? activeSince;
  int? setupMs; // answer -> media connected
  final localView = RTCVideoRenderer();
  final remoteView = RTCVideoRenderer();

  RTCPeerConnection? _pc;
  MediaStream? _local;
  String? _offer; // incoming, waiting for accept
  final _early = <RTCIceCandidate>[];
  bool _remoteSet = false;
  DateTime? _answeredAt;
  Timer? _ringTimer, _statsTimer;
  AudioPlayer? _ringer;
  bool _ready = false;
  final bool _autoAnswer = testEnv('DCHAT_AUTO_ANSWER') != null; // never in a release build

  Future<void> init() async {
    if (_ready) return;
    _ready = true;
    await localView.initialize();
    await remoteView.initialize();
    Core.I.events.listen((e) {
      if (e['t'] == 'call') _onSignal(e).catchError((Object _) => _finish('The call failed.'));
    });
  }

  bool get busy => phase != CallPhase.idle;

  // ------------------------------------------------------------ signalling

  void _send(String kind, [String data = '']) =>
      Core.I.call('call_send', {'contact': contact, 'id': callId, 'kind': kind, 'data': data});

  Future<void> start(int contactId, String contactName, {required bool withVideo}) async {
    if (busy) return;
    _reset();
    contact = contactId;
    name = contactName;
    video = withVideo;
    outgoing = true;
    final r = Random.secure();
    callId = List.generate(16, (_) => r.nextInt(256).toRadixString(16).padLeft(2, '0')).join();
    phase = CallPhase.calling;
    notifyListeners();
    try {
      await _open();
      final offer = await _pc!.createOffer();
      await _pc!.setLocalDescription(offer);
      _send('offer', filterSdp(offer.sdp!, anyHost: Core.I.loopback));
    } catch (e) {
      final offline = '$e'.contains('not connected');
      await _finish(offline ? '$name is not online. A call needs both of you online.' : 'The call could not start.', log: false);
      return;
    }
    _ringTimer = Timer(const Duration(seconds: ringSeconds), () => hangUp(reason: 'No answer.'));
  }

  Future<void> _onSignal(Map<String, dynamic> e) async {
    final from = e['contact'] as int;
    final id = e['id'] as String;
    final kind = e['kind'] as String;
    final data = e['data'] as String;

    if (kind == 'offer') {
      if (busy) {
        // Both pressed "call" at once: the call with the smaller id goes on.
        final glare = phase == CallPhase.calling && from == contact && id.compareTo(callId) < 0;
        if (!glare) {
          Core.I.call('call_send', {'contact': from, 'id': id, 'kind': 'busy', 'data': ''});
          return;
        }
        await _cleanup();
      }
      _reset();
      contact = from;
      callId = id;
      name = (Core.I.call('contact', {'id': from}) as Map<String, dynamic>)['name'] as String;
      video = data.contains('m=video');
      outgoing = false;
      _offer = data;
      phase = CallPhase.ringing;
      notifyListeners();
      _send('ring');
      _ring();
      _ringTimer = Timer(const Duration(seconds: ringSeconds), () => _finish(null));
      if (_autoAnswer) await accept();
      return;
    }
    if (!busy || id != callId || from != contact) return; // not our call
    switch (kind) {
      case 'ring':
        peerRinging = true;
        notifyListeners();
      case 'answer':
        if (phase != CallPhase.calling) return;
        _ringTimer?.cancel();
        _answeredAt = DateTime.now();
        phase = CallPhase.connecting;
        notifyListeners();
        // Addresses written into the other side's description are held to
        // the same rule as the ones sent one by one.
        await _pc!.setRemoteDescription(RTCSessionDescription(filterSdp(data, anyHost: Core.I.loopback), 'answer'));
        await _flushEarly();
      case 'ice':
        final c = jsonDecode(data) as Map<String, dynamic>;
        final text = c['candidate'] as String? ?? '';
        if (!candidateAllowed(text.replaceFirst('candidate:', ''), anyHost: Core.I.loopback)) return;
        final cand = RTCIceCandidate(text, c['sdpMid'] as String?, c['sdpMLineIndex'] as int?);
        if (_remoteSet) {
          await _pc?.addCandidate(cand);
        } else {
          if (_early.length < 64) _early.add(cand);
        }
      case 'decline':
        await _finish('$name declined the call.');
      case 'busy':
        await _finish('$name is on another call.');
      case 'end':
        await _finish(null);
    }
  }

  Future<void> accept() async {
    if (phase != CallPhase.ringing) return;
    _ringTimer?.cancel();
    _stopRing();
    phase = CallPhase.connecting;
    _answeredAt = DateTime.now();
    notifyListeners();
    try {
      await _open();
      await _pc!.setRemoteDescription(RTCSessionDescription(filterSdp(_offer!, anyHost: Core.I.loopback), 'offer'));
      await _flushEarly();
      final answer = await _pc!.createAnswer();
      await _pc!.setLocalDescription(answer);
      _send('answer', filterSdp(answer.sdp!, anyHost: Core.I.loopback));
    } catch (_) {
      await hangUp(reason: 'The call could not be connected.');
    }
  }

  Future<void> decline() async {
    if (phase != CallPhase.ringing) return;
    try {
      _send('decline');
    } catch (_) {}
    await _finish(null);
  }

  Future<void> hangUp({String? reason}) async {
    if (!busy) return;
    try {
      _send('end');
    } catch (_) {}
    await _finish(reason);
  }

  // ----------------------------------------------------------------- media

  Future<void> _open() async {
    final pc = _pc = await createPeerConnection({'iceServers': <dynamic>[], 'sdpSemantics': 'unified-plan'});
    pc.onIceCandidate = (c) {
      final text = c.candidate;
      if (text == null || !candidateAllowed(text.replaceFirst('candidate:', ''), anyHost: Core.I.loopback)) return;
      try {
        _send('ice', jsonEncode({'candidate': text, 'sdpMid': c.sdpMid, 'sdpMLineIndex': c.sdpMLineIndex}));
      } catch (_) {}
    };
    pc.onTrack = (e) {
      if (e.track.kind == 'video' && e.streams.isNotEmpty) {
        remoteView.srcObject = e.streams.first;
        notifyListeners();
      }
    };
    pc.onConnectionState = (s) {
      if (s == RTCPeerConnectionState.RTCPeerConnectionStateConnected && phase == CallPhase.connecting) {
        phase = CallPhase.active;
        activeSince = DateTime.now();
        setupMs = _answeredAt == null ? null : activeSince!.difference(_answeredAt!).inMilliseconds;
        _statsTimer = Timer.periodic(const Duration(seconds: 2), (_) => _watchLink());
        notifyListeners();
      } else if (s == RTCPeerConnectionState.RTCPeerConnectionStateFailed ||
          s == RTCPeerConnectionState.RTCPeerConnectionStateDisconnected) {
        if (phase == CallPhase.active || phase == CallPhase.connecting) hangUp(reason: 'The connection was lost.');
      }
    };
    // Microphone (and camera) are optional: without them we still receive.
    MediaStream? stream;
    try {
      // A busy or broken device must not hold up the call: after a few
      // seconds we go on without it.
      const patience = Duration(seconds: 6);
      stream = await navigator.mediaDevices.getUserMedia({
        'audio': true,
        'video': video ? {'facingMode': 'user', 'width': 640, 'height': 480} : false,
      }).timeout(patience);
    } catch (_) {
      if (video) {
        try {
          stream = await navigator.mediaDevices.getUserMedia({'audio': true, 'video': false}).timeout(const Duration(seconds: 6));
        } catch (_) {}
      }
    }
    _local = stream;
    var hasAudio = false, hasVideo = false;
    for (final t in stream?.getTracks() ?? <MediaStreamTrack>[]) {
      await pc.addTrack(t, stream!);
      if (t.kind == 'audio') hasAudio = true;
      if (t.kind == 'video') hasVideo = true;
    }
    Future<void> receiveOnly(RTCRtpMediaType kind) =>
        pc.addTransceiver(kind: kind, init: RTCRtpTransceiverInit(direction: TransceiverDirection.RecvOnly));
    if (outgoing) {
      if (!hasAudio) await receiveOnly(RTCRtpMediaType.RTCRtpMediaTypeAudio);
      if (video && !hasVideo) await receiveOnly(RTCRtpMediaType.RTCRtpMediaTypeVideo);
    }
    cameraOn = hasVideo;
    if (hasVideo) localView.srcObject = stream;
  }

  Future<void> _flushEarly() async {
    _remoteSet = true;
    for (final c in _early) {
      await _pc?.addCandidate(c);
    }
    _early.clear();
  }

  /// On a weak link, video is paused so the voice stays clear, and comes
  /// back when the link recovers.
  Future<void> _watchLink() async {
    final pc = _pc;
    if (pc == null || !video) return;
    try {
      for (final r in await pc.getStats()) {
        final rate = r.values['availableOutgoingBitrate'];
        if (r.type != 'candidate-pair' || rate is! num) continue;
        final weak = weakLink ? rate < 400000 : rate < 150000;
        if (weak != weakLink) {
          weakLink = weak;
          _applyVideo();
          notifyListeners();
        }
      }
    } catch (_) {}
  }

  void _applyVideo() {
    for (final t in _local?.getVideoTracks() ?? <MediaStreamTrack>[]) {
      t.enabled = cameraOn && !weakLink;
    }
  }

  void toggleMute() {
    muted = !muted;
    for (final t in _local?.getAudioTracks() ?? <MediaStreamTrack>[]) {
      t.enabled = !muted;
    }
    notifyListeners();
  }

  void toggleCamera() {
    if ((_local?.getVideoTracks() ?? []).isEmpty) return;
    cameraOn = !cameraOn;
    _applyVideo();
    notifyListeners();
  }

  bool get canSwitchCamera => (Platform.isAndroid || Platform.isIOS) && (_local?.getVideoTracks() ?? []).isNotEmpty;

  void switchCamera() {
    final tracks = _local?.getVideoTracks() ?? [];
    if (tracks.isNotEmpty) Helper.switchCamera(tracks.first);
  }

  // ------------------------------------------------------------------ ring

  Future<void>? _ringStarted;

  void _ring() {
    if (_autoAnswer) return;
    final p = _ringer = AudioPlayer();
    _ringStarted = () async {
      try {
        await p.setReleaseMode(ReleaseMode.loop);
        await p.play(BytesSource(_ringTone(), mimeType: 'audio/wav'));
      } catch (_) {}
    }();
  }

  /// Stops the ring tone. The player is only shut down after it has fully
  /// started: stopping it in the same instant (a call that is answered or
  /// cancelled at once) could freeze the audio system.
  void _stopRing() {
    final p = _ringer, started = _ringStarted;
    _ringer = null;
    _ringStarted = null;
    if (p == null) return;
    () async {
      try {
        await started?.timeout(const Duration(seconds: 3));
        await p.stop();
      } catch (_) {}
      try {
        await p.dispose();
      } catch (_) {}
    }();
  }

  /// Two short notes and a pause, made here so no sound file is shipped.
  static Uint8List _ringTone() {
    const rate = VoiceRecorder.sampleRate;
    final pcm = Int16List(rate * 3);
    void note(double from, double to, double hz) {
      for (var i = (from * rate).toInt(); i < (to * rate).toInt(); i++) {
        final edge = min(1.0, min(i - from * rate, to * rate - i) / 400);
        pcm[i] = (sin(2 * pi * hz * i / rate) * 9000 * edge).toInt();
      }
    }

    note(0, .35, 660);
    note(.45, .8, 880);
    return VoiceRecorder.wav(pcm.buffer.asUint8List());
  }

  // ------------------------------------------------------------- finishing

  void _reset() {
    muted = weakLink = peerRinging = false;
    cameraOn = true;
    notice = null;
    activeSince = null;
    setupMs = null;
    _offer = null;
    _answeredAt = null;
    _remoteSet = false;
    _early.clear();
  }

  Future<void> _cleanup() async {
    _ringTimer?.cancel();
    _statsTimer?.cancel();
    _stopRing();
    localView.srcObject = null;
    remoteView.srcObject = null;
    final pc = _pc, local = _local;
    _pc = null;
    _local = null;
    try {
      for (final t in local?.getTracks() ?? <MediaStreamTrack>[]) {
        await t.stop();
      }
      await local?.dispose();
      await pc?.close();
    } catch (_) {}
  }

  Future<void> _finish(String? reason, {bool log = true}) async {
    if (!busy) return;
    final answered = activeSince != null;
    final dur = answered ? DateTime.now().difference(activeSince!).inMilliseconds : 0;
    final keepSetup = setupMs;
    phase = CallPhase.idle;
    await _cleanup();
    if (log) {
      try {
        Core.I.call('call_log', {'contact': contact, 'out': outgoing, 'video': video, 'answered': answered, 'dur': dur});
      } catch (_) {}
    }
    notice = reason;
    setupMs = keepSetup;
    notifyListeners();
  }
}

// ------------------------------------------------------------------- screen

/// Sits above every other screen while a call is ringing or running.
class CallOverlay extends StatefulWidget {
  const CallOverlay({super.key});
  @override
  State<CallOverlay> createState() => _CallOverlayState();
}

class _CallOverlayState extends State<CallOverlay> {
  final call = CallManager.I;
  final seconds = ValueNotifier(0); // redraws the call timer
  Timer? tick;

  @override
  void initState() {
    super.initState();
    tick = Timer.periodic(const Duration(seconds: 1), (_) => seconds.value++);
  }

  @override
  void dispose() {
    tick?.cancel();
    seconds.dispose();
    super.dispose();
  }

  // This screen sits above the app's navigator, so it brings its own layer
  // for tooltips, and redraws itself when the call changes.
  @override
  Widget build(BuildContext context) => Overlay(initialEntries: [
        OverlayEntry(
          builder: (_) => ListenableBuilder(
            listenable: Listenable.merge([call, AppState.I, seconds]),
            builder: (context, _) => call.busy ? _content(context) : const SizedBox(),
          ),
        ),
      ]);

  Widget _content(BuildContext context) {
    const bg = Color(0xFF1B1614);
    const fg = Color(0xFFFBEADD);
    const mut = Color(0xFFC6A392);
    const acc = Color(0xFFF59743);
    const go = Color(0xFF2FBF71); // answer
    const bad = Color(0xFFFF5A66);
    // While the app is locked, an incoming call does not say who is calling.
    final hidden = AppState.I.locked;
    final who = hidden ? 'Direct chat' : call.name;
    final status = switch (call.phase) {
      CallPhase.calling => call.peerRinging ? 'Ringing…' : 'Calling…',
      CallPhase.ringing => call.video ? 'Incoming video call' : 'Incoming voice call',
      CallPhase.connecting => 'Connecting…',
      CallPhase.active => fmtDuration(DateTime.now().difference(call.activeSince!).inMilliseconds),
      CallPhase.idle => '',
    };
    final showRemote = call.video && call.phase == CallPhase.active && call.remoteView.srcObject != null;
    final showLocal = call.video && call.localView.srcObject != null && call.cameraOn && !call.weakLink;

    Widget round(IconData icon, String tip, VoidCallback onTap, {Color color = const Color(0xFF4A2A20), Color iconColor = fg, bool big = false}) =>
        Tooltip(
          message: tip,
          child: Material(
            color: color,
            shape: const CircleBorder(),
            child: InkWell(
              customBorder: const CircleBorder(),
              onTap: onTap,
              child: SizedBox(width: big ? 68 : 56, height: big ? 68 : 56, child: Icon(icon, color: iconColor, size: big ? 30 : 24)),
            ),
          ),
        );

    return Material(
      color: bg,
      child: Stack(fit: StackFit.expand, children: [
        if (showRemote) RTCVideoView(call.remoteView, objectFit: RTCVideoViewObjectFit.RTCVideoViewObjectFitCover),
        SafeArea(
          child: Padding(
            padding: const EdgeInsets.all(20),
            child: Column(children: [
              Row(crossAxisAlignment: CrossAxisAlignment.start, children: [
                Expanded(
                  child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                    Text(who, style: display(34, color: fg)),
                    const SizedBox(height: 6),
                    Text(status, style: const TextStyle(color: mut, fontSize: 16)),
                  ]),
                ),
                if (showLocal)
                  ClipRRect(
                    borderRadius: BorderRadius.circular(18),
                    child: SizedBox(
                      width: 110,
                      height: 150,
                      child: RTCVideoView(call.localView, mirror: true, objectFit: RTCVideoViewObjectFit.RTCVideoViewObjectFitCover),
                    ),
                  ),
              ]),
              Expanded(
                child: Center(
                  child: showRemote
                      ? const SizedBox()
                      : Container(
                          width: 144,
                          height: 144,
                          alignment: Alignment.center,
                          decoration: BoxDecoration(color: const Color(0xFF51251A), borderRadius: BorderRadius.circular(48)),
                          child: hidden
                              ? const Icon(Icons.call, color: acc, size: 52)
                              : Text(who.isEmpty ? '?' : who.characters.first.toUpperCase(),
                                  style: display(64, color: acc)),
                        ),
                ),
              ),
              if (call.weakLink)
                const Padding(
                  padding: EdgeInsets.only(bottom: 10),
                  child: Text('Video paused on a weak connection. Voice continues.', style: TextStyle(color: Color(0xFFF59743))),
                ),
              if (call.phase == CallPhase.active)
                const Padding(
                  padding: EdgeInsets.only(bottom: 18),
                  child: Row(mainAxisAlignment: MainAxisAlignment.center, children: [
                    Icon(Icons.lock, color: acc, size: 16),
                    SizedBox(width: 6),
                    Text('Direct and encrypted', style: TextStyle(color: mut)),
                  ]),
                ),
              Row(mainAxisAlignment: MainAxisAlignment.spaceEvenly, children: [
                if (call.phase == CallPhase.ringing) ...[
                  round(Icons.call_end, 'Decline', call.decline, color: bad, iconColor: bg, big: true),
                  round(call.video ? Icons.videocam : Icons.call, 'Accept', call.accept, color: go, iconColor: bg, big: true),
                ] else ...[
                  round(call.muted ? Icons.mic_off : Icons.mic, call.muted ? 'Unmute' : 'Mute', call.toggleMute,
                      color: call.muted ? fg : const Color(0xFF4A2A20), iconColor: call.muted ? bg : fg),
                  if (call.video)
                    round(call.cameraOn ? Icons.videocam : Icons.videocam_off, call.cameraOn ? 'Turn camera off' : 'Turn camera on',
                        call.toggleCamera,
                        color: call.cameraOn ? const Color(0xFF4A2A20) : fg, iconColor: call.cameraOn ? fg : bg),
                  if (call.canSwitchCamera) round(Icons.cameraswitch, 'Switch camera', call.switchCamera),
                  round(Icons.call_end, 'End call', () => call.hangUp(), color: bad, iconColor: bg, big: true),
                ],
              ]),
              const SizedBox(height: 12),
            ]),
          ),
        ),
      ]),
    );
  }
}

/// Starts a call from a chat or the Calls tab, with a plain message if the
/// contact is not connected.
Future<void> placeCall(BuildContext context, int contact, String name, {required bool video}) async {
  if (CallManager.I.busy) return;
  await CallManager.I.start(contact, name, withVideo: video);
}

/// The Calls tab: recent calls, newest first. Tap one to call again.
class CallHistory extends StatefulWidget {
  const CallHistory({super.key});
  @override
  State<CallHistory> createState() => _CallHistoryState();
}

class _CallHistoryState extends State<CallHistory> with CoreListener {
  List<dynamic> calls = [];

  void load() => setState(() => calls = Core.I.call('calls') as List<dynamic>);

  @override
  void initState() {
    super.initState();
    load();
  }

  @override
  void onCore(Map<String, dynamic> e) {
    if (e['t'] == 'calls' || e['t'] == 'contact') load();
  }

  @override
  Widget build(BuildContext context) {
    final c = Theme.of(context).colorScheme;
    if (calls.isEmpty) {
      return Center(
        child: Padding(
          padding: const EdgeInsets.all(32),
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            const DirectMark(width: 76),
            const SizedBox(height: 22),
            Text('No calls yet', style: display(24, color: c.onSurface)),
            const SizedBox(height: 8),
            Text('Open a chat and use the call buttons at the top. Both of you need to be online.',
                textAlign: TextAlign.center, style: TextStyle(color: c.onSurfaceVariant)),
          ]),
        ),
      );
    }
    return ListView.builder(
      itemCount: calls.length,
      itemBuilder: (context, i) {
        final k = calls[i] as Map<String, dynamic>;
        final out = k['out'] == true, answered = k['answered'] == true, video = k['video'] == true;
        final missed = !out && !answered;
        final what = out
            ? (answered ? 'Outgoing' : 'No answer')
            : (answered ? 'Incoming' : 'Missed');
        return ListTile(
          contentPadding: const EdgeInsets.symmetric(horizontal: 22, vertical: 4),
          leading: Avatar(k['name'] as String),
          title: Text(k['name'] as String, style: display(16, color: missed ? c.error : c.onSurface, weight: FontWeight.w600)),
          subtitle: Row(children: [
            Icon(out ? Icons.call_made : Icons.call_received, size: 14, color: missed ? c.error : c.onSurfaceVariant),
            const SizedBox(width: 4),
            Flexible(
              child: Text(
                '$what · ${clock(k['ts'] as int)}${answered ? ' · ${fmtDuration(k['dur'] as int)}' : ''}',
                overflow: TextOverflow.ellipsis,
                style: TextStyle(color: c.onSurfaceVariant),
              ),
            ),
          ]),
          trailing: IconButton(
            tooltip: video ? 'Video call' : 'Voice call',
            icon: Icon(video ? Icons.videocam_outlined : Icons.call_outlined, color: c.secondary),
            onPressed: () => placeCall(context, k['contact'] as int, k['name'] as String, video: video),
          ),
        );
      },
    );
  }
}
