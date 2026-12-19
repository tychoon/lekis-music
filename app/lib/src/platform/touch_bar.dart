// macOS Touch Bar 歌词条（左侧：播放/暂停 → 下一首 → 歌词）。
//
// 原生侧在 app/macos/Runner/TouchBarController.swift：构建一次 NSTouchBar 并长期持有，
// 用 system modal SPI 常驻（切到别的 App 也不消失），App 重新激活时恢复。
// 这里只做两件事：把当前歌词行 / 曲名推过去，以及把原生的按钮动作翻成播放命令。
//
// 通道契约：
//   Dart → 原生  setState {playing, text} / capabilities
//   原生 → Dart  onAction {action: playPause|next|speedSearchStart|speedSearchEnd|closed|reactivated}

import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';

import 'package:lekis/src/features/now_playing/lyrics_parser.dart';
import 'package:lekis/src/features/now_playing/now_playing_providers.dart';
import 'package:lekis/src/features/player/player_providers.dart';

/// 长按「下一首」时的倍速播放搜索速度（核心支持 0.5..=3.0，WSOLA 变速不变调）。
const double touchBarSearchSpeed = 3.0;

/// 没有歌词 / 纯音乐时的曲名 - 歌手分隔符，与常见播放器一致。
const String _fallbackSeparator = ' - ';

/// 间奏（歌词行为空）时显示的占位，和桌面悬浮歌词保持一致。
const String _interlude = '♪ ♪ ♪';

const MethodChannel _channel = MethodChannel('dev.lekis/touch_bar');

bool get isTouchBarPlatform =>
    !kIsWeb && defaultTargetPlatform == TargetPlatform.macOS;

@immutable
class TouchBarFrame {
  const TouchBarFrame({required this.playing, required this.text});

  final bool playing;
  final String text;

  @override
  bool operator ==(Object other) =>
      other is TouchBarFrame && other.playing == playing && other.text == text;

  @override
  int get hashCode => Object.hash(playing, text);
}

/// 决定 Touch Bar 上那一格文字：当前歌词行，或「歌曲名 - 歌手/作者」。
///
/// 纯函数，方便单测；不依赖 BuildContext / l10n。
String touchBarDisplayText({
  required ParsedLyrics? lyrics,
  required int positionMs,
  required String title,
  required String artist,
  required bool searching,
}) {
  final fallback = _trackLabel(title, artist);
  final line = _currentLine(lyrics, positionMs, fallback);
  // 倍速搜索时也跟着位置显示歌词，方便看着歌词快进定位。
  if (searching) {
    return '⏩ ${touchBarSearchSpeed.toStringAsFixed(1)}× $line';
  }
  return line;
}

String _currentLine(ParsedLyrics? lyrics, int positionMs, String fallback) {
  // 没有歌词、纯文本歌词、或同步歌词还没到第一行（前奏）→ 显示曲目信息。
  if (lyrics == null || !lyrics.synced || lyrics.lines.isEmpty) return fallback;
  final index = lyrics.indexAt(positionMs);
  if (index < 0) return fallback;
  final line = lyrics.lines[index].text.trim();
  return line.isEmpty ? _interlude : line;
}

String _trackLabel(String title, String artist) {
  final name = title.trim();
  final by = artist.trim();
  if (name.isEmpty) return 'Lekis';
  if (by.isEmpty) return name;
  return '$name$_fallbackSeparator$by';
}

/// 与原生 Touch Bar 的通道。只在 macOS 上有实现，其它平台静默降级。
class TouchBarBridge {
  TouchBarBridge();

  TouchBarFrame? _last;

  void installHandler(Future<dynamic> Function(MethodCall call) handler) {
    if (!isTouchBarPlatform) return;
    _channel.setMethodCallHandler(handler);
  }

  void removeHandler() {
    if (!isTouchBarPlatform) return;
    _channel.setMethodCallHandler(null);
  }

  /// 只有内容真的变了才发一次，避免 250ms 的进度 tick 刷屏。
  void publish(TouchBarFrame frame, {bool force = false}) {
    if (!isTouchBarPlatform) return;
    if (!force && _last == frame) return;
    _last = frame;
    unawaited(
      _channel
          .invokeMethod<void>('setState', <String, Object>{
            'playing': frame.playing,
            'text': frame.text,
          })
          .catchError((Object _) {}),
    );
  }

  /// 原生 bar 被关闭后重新呈现时，用它把最新一帧重推一次。
  void resend() {
    final frame = _last;
    if (frame != null) publish(frame, force: true);
  }

  /// 诊断：原生 system modal SPI 是否可用（不可用时只在前台显示）。
  Future<void> probe() async {
    if (!isTouchBarPlatform) return;
    try {
      final raw = await _channel.invokeMethod<Object?>('capabilities');
      if (kDebugMode && raw is Map) {
        debugPrint('Touch Bar 常驻能力: modal=${raw['modal']}');
      }
    } on PlatformException catch (_) {
      // 老版本 App 没有原生实现时静默降级。
    } on MissingPluginException catch (_) {}
  }
}

final touchBarBridgeProvider = Provider<TouchBarBridge>((_) => TouchBarBridge());

/// 挂在 AppShell 里：把播放状态 / 歌词同步到 Touch Bar，并处理按钮动作。
class TouchBarRuntimeHost extends ConsumerStatefulWidget {
  const TouchBarRuntimeHost({super.key, required this.child});

  final Widget child;

  @override
  ConsumerState<TouchBarRuntimeHost> createState() =>
      _TouchBarRuntimeHostState();
}

class _TouchBarRuntimeHostState extends ConsumerState<TouchBarRuntimeHost> {
  late final TouchBarBridge _bridge;
  late final PlayerActions _actions;
  bool _searching = false;
  double? _speedBeforeSearch;

  @override
  void initState() {
    super.initState();
    _bridge = ref.read(touchBarBridgeProvider);
    _actions = ref.read(playerActionsProvider);
    _bridge.installHandler(_onCall);
    unawaited(_bridge.probe());
  }

  @override
  void dispose() {
    // 长按过程中退出页面时不要把倍速留在 3.0×。
    _restoreSpeed();
    _bridge.removeHandler();
    super.dispose();
  }

  Future<dynamic> _onCall(MethodCall call) async {
    if (call.method != 'onAction') return null;
    final args = call.arguments;
    if (args is! Map) return null;
    final action = args['action'];
    if (action is! String) return null;
    switch (action) {
      case 'playPause':
        _actions.playPause();
      case 'next':
        // 短按：跳到下一首（长按在原生侧被识别为倍速搜索，不会发这个动作）。
        _actions.next();
      case 'speedSearchStart':
        _beginSearch();
      case 'speedSearchEnd':
        _endSearch();
      case 'closed':
        // 用户/系统关掉了常驻条：不主动抢回来，等切回 Lekis 时的 reactivated。
        break;
      case 'reactivated':
        _bridge.resend();
    }
    return null;
  }

  void _beginSearch() {
    if (_searching) return;
    final speed = ref.read(playbackProvider).playbackSpeed;
    _speedBeforeSearch = speed;
    _searching = true;
    unawaited(_actions.setPlaybackSpeed(touchBarSearchSpeed));
    if (mounted) setState(() {});
  }

  void _endSearch() {
    if (!_searching) return;
    _searching = false;
    _restoreSpeed();
    if (mounted) setState(() {});
  }

  void _restoreSpeed() {
    final previous = _speedBeforeSearch;
    _speedBeforeSearch = null;
    if (previous == null) return;
    unawaited(_actions.setPlaybackSpeed(previous));
  }

  @override
  Widget build(BuildContext context) {
    if (isTouchBarPlatform) {
      final playback = ref.watch(
        playbackProvider.select(
          (s) => (trackId: s.trackId, playing: s.isPlaying),
        ),
      );
      final positionMs = ref.watch(throttledPositionProvider);
      final track = ref.watch(currentTrackProvider).value;
      final current = track?.id == playback.trackId ? track : null;
      final lyrics = playback.trackId == null
          ? null
          : ref.watch(lyricsProvider(playback.trackId!)).value;
      final text = touchBarDisplayText(
        lyrics: lyrics,
        positionMs: positionMs,
        title: current?.title ?? '',
        artist: current?.artists.join(' / ') ?? '',
        searching: _searching,
      );
      _bridge.publish(TouchBarFrame(playing: playback.playing, text: text));
    }
    return widget.child;
  }
}
