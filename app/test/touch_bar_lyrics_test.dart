import 'package:flutter_test/flutter_test.dart';

import 'package:lekis/src/features/now_playing/lyrics_parser.dart';
import 'package:lekis/src/platform/touch_bar.dart';

String display(
  ParsedLyrics? lyrics,
  int positionMs, {
  String title = '夜曲',
  String artist = '周杰伦',
  bool searching = false,
}) => touchBarDisplayText(
  lyrics: lyrics,
  positionMs: positionMs,
  title: title,
  artist: artist,
  searching: searching,
);

ParsedLyrics lyrics(List<LyricLine> lines) =>
    ParsedLyrics(lines: lines, synced: true);

void main() {
  test('没有歌词 / 纯音乐显示「歌曲名 - 歌手」', () {
    expect(display(null, 0), '夜曲 - 周杰伦');
    expect(display(lyrics([]), 0), '夜曲 - 周杰伦');
    expect(
      display(ParsedLyrics(lines: [LyricLine(-1, '纯文本')], synced: false), 0),
      '夜曲 - 周杰伦',
    );
    expect(display(null, 0, artist: ''), '夜曲');
    expect(display(null, 0, title: '', artist: ''), 'Lekis');
  });

  test('同步歌词按播放位置换行，前奏回到曲目信息', () {
    final doc = lyrics([
      LyricLine(1000, '第一句'),
      LyricLine(3000, ''),
      LyricLine(5000, '第三句'),
    ]);
    expect(display(doc, 0), '夜曲 - 周杰伦');
    expect(display(doc, 1200), '第一句');
    expect(display(doc, 3200), '♪ ♪ ♪');
    expect(display(doc, 9000), '第三句');
  });

  test('长按倍速搜索时带倍速标记且歌词仍跟随位置', () {
    final doc = lyrics([LyricLine(1000, '第一句'), LyricLine(5000, '第二句')]);
    expect(display(doc, 1200, searching: true), '⏩ 3.0× 第一句');
    expect(display(doc, 6000, searching: true), '⏩ 3.0× 第二句');
    expect(display(null, 0, searching: true), '⏩ 3.0× 夜曲 - 周杰伦');
  });
}
