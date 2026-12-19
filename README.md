<div align="center">

<img src="app/assets/brand/mark.png" alt="Lekis Music Logo" width="108" height="108" />

# Lekis Music

**Open-Source, Cross-Platform Local & NAS Hi-Fi Music Player — Zero Server Required**

[![Release](https://img.shields.io/badge/Release-v1.0.0-6E5BF0.svg)](https://github.com/aoxzh/lekis-music/releases/latest)
[![License: MPL-2.0](https://img.shields.io/badge/License-MPL--2.0-3B82F6.svg)](LICENSE)
[![Core: Rust](https://img.shields.io/badge/Core-Rust-F97316.svg)](core/)
[![UI: Flutter](https://img.shields.io/badge/UI-Flutter-02569B.svg)](app/)
[![Platforms](https://img.shields.io/badge/Platforms-Windows%20%7C%20Android%20%26%20Car%20%7C%20Linux%20%7C%20macOS%20Beta-10B981.svg)](#installation)
[![Touch Bar Edition](https://img.shields.io/badge/This%20Fork-Touch%20Bar%20Lyrics-FF6B35.svg)](#this-fork-touch-bar-lyrics-edition)

**English** · **[简体中文](README.zh-CN.md)** · **[🌐 Website](https://lekis.aoxzh.org)** · **[Releases](https://github.com/aoxzh/lekis-music/releases)** · **[Changelog](CHANGELOG.md)** · **[Plugin SDK](plugin-sdk/)** · **[Touch Bar Edition / DMG](https://github.com/tychoon/lekis-music/releases/latest)**

</div>

<a id="this-fork-touch-bar-lyrics-edition"></a>

## This Fork: Touch Bar Lyrics Edition

> **This repository is a fork of [`aoxzh/lekis-music`](https://github.com/aoxzh/lekis-music) v1.3.1.**
> Everything from upstream — the Rust audio core, NAS / media-server support, lyrics, plugins — is retained.
> The **main addition** is a macOS Touch Bar bar showing the current lyric line plus playback controls; two upstream issues are also fixed (garbled non-UTF-8 lyrics and one album shown as many). See below.
> **[Download the DMG from this fork's Releases](https://github.com/tychoon/lekis-music/releases/latest)**

### What was added on top of upstream

| Area | Change |
|---|---|
| macOS Runner | New `app/macos/Runner/TouchBarController.swift` — a native `NSTouchBar` built in Swift, attached in `MainFlutterWindow.swift` and registered in `Runner.xcodeproj` |
| Platform channel | New `dev.lekis/touch_bar` `MethodChannel` connecting AppKit to Flutter |
| Flutter / Dart | New `app/lib/src/platform/touch_bar.dart` (lyric line selection, playback state, action handling), with `TouchBarRuntimeHost` mounted in `app_shell.dart` |
| Tests | `app/test/touch_bar_lyrics_test.dart` covers lyric fallback, line selection and speed-search display |
| Lyric encoding fix | `core/crates/lekis-core/src/lyrics_local.rs` now detects GB18030/GBK, Big5 and Shift_JIS sidecars (`chardetng` + `encoding_rs`) instead of lossy UTF-8 decoding; `services/library/enrich.rs` auto-repairs already-cached garbled lyrics. See below. |
| Album grouping fix | `core/crates/lekis-library` now identifies an album by **source + folder + album title** instead of album title + (fallback) track artist; migration `0019_album_group_key.sql` merges duplicate album rows in existing libraries. See below. |
| Build only | macOS build switched to CocoaPods (`Podfile`, `Podfile.lock`, xcconfig / workspace / pbxproj / xcscheme cleanup) plus project-level `enable-swift-package-manager: false`, because `sandbox-exec` is disabled on the macOS 27 build host. **No generated bridge code was touched.** |

### Garbled lyrics fix (Cantonese / Traditional Chinese sidecars)

Upstream decoded every non-UTF-8 LRC / TXT sidecar with `String::from_utf8_lossy`, so **GBK/GB18030 and Big5** Chinese became U+FFFD replacement characters ("锟斤拷" / tofu blocks) — in the app's lyrics view as well as in the Touch Bar. Cantonese and Traditional-Chinese songs are hit most often because older LRC files from Hong Kong / Taiwan use those encodings. This fork detects the encoding with `chardetng` + `encoding_rs` (the same approach as the project's CUE parser) and strictly decodes without replacement. If an **already cached** sidecar lyric contains replacement characters, the core clears that track's stale cache and re-reads the sidecar with the fixed decoder, so existing libraries heal automatically — no rescan or manual database cleanup needed.

### Album grouping fix (one album shown as many)

Upstream used `(title_norm, artist_norm)` as the album identity and fell back to the **individual track artist** when the `ALBUMARTIST` tag was missing. In libraries where files share one folder and the album tag is a compilation / category name (`Misc`, `杂锦`, `Classical`, `Man Ray`, …), or where a few tracks on a real album carry `feat.` credits, this splits one album into dozens of one-track "albums". This fork keys albums on **`(group_key, title_norm)`**, where `group_key` is the source ID plus the file's relative folder (remote sources use `remote:<source id>`). Albums with the same name in different folders or sources stay separate, and the existing artist display / search behaviour is untouched. Migration `0019_album_group_key.sql` merges duplicate album rows in an existing library on first launch and redirects every track, artist credit, remote mapping and enrichment candidate — **no rescan needed**.

### Features

1. **Left-aligned items, in order:** play/pause button → next button → lyric text. Both buttons are compact **borderless** icon buttons (no rounded bezel), leaving more width for the lyric.
2. **Play/pause icon follows playback state:** `pause.fill` while playing, `play.fill` while paused (buffering does not flicker).
3. **Next button:** short press skips to the next track; **long press (0.35 s)** starts a **3.0× speed search** using the existing WSOLA pitch-preserving engine while lyrics keep scrolling with position; releasing restores the original speed.
4. **Instrumental / lyric-less tracks:** shows `Song title - Artist`; an empty interlude line shows `♪ ♪ ♪`.
5. **Persistent across apps:** presented through the private `NSTouchBar.presentSystemModalTouchBar:placement:systemTrayItemIdentifier:` SPI with `placement=0`, so the **right-hand system Control Strip (brightness, volume, Siri, …) stays visible**. If the bar is dismissed, switching back to Lekis presents it again and resends the current lyric. When the SPI is unavailable it degrades to the public `NSApplication.touchBar` (frontmost app only).

### System & hardware requirements

| | Requirement |
|---|---|
| **macOS** | **12.0 Monterey or newer** (`MACOSX_DEPLOYMENT_TARGET = 12.0`). Built and tested on **macOS 27.3**. |
| **Architecture** | **Universal binary: `arm64` + `x86_64`** (the DMG in Releases). |
| **Hardware** | A **MacBook Pro with a Touch Bar**: 2016–2020 Intel 13″ / 15″ / 16″ models and the 2020 13″ M1 (`MacBookPro17,1`). **MacBook Air, the 14″ / 16″ M1 Pro / Max models and all later Macs have no Touch Bar** — the app still runs, but there is no Touch Bar to display anything on. |
| **System setting** | Keyboard → "Touch Bar shows" must allow app content (`appWithControlStrip` / `app`). With **"Function Keys only"** the bar cannot appear. |
| **Known limitation** | Cross-app persistence relies on an undocumented SPI; it is probed at runtime with a graceful fallback, but a future macOS update may disable it. |

Build toolchain: Flutter 3.50.3 / Dart 3.14.3 and rustup stable Rust. `flutter analyze` is clean; 637 Flutter tests, 118 `lekis-library` and 189 `lekis-core` Rust tests pass.

---

> **Lekis Music** (*月兔音乐*) is a privacy-first, open-source music player powered by a **Rust audio & library core** and a **Flutter UI**. Stream lossless audio directly from local folders or your NAS (**SMB / WebDAV / NFS / SFTP**) with **zero server setup** — or connect **Navidrome / OpenSubsonic, Jellyfin, Emby, and Plex** with two-way sync. Built for **100,000+ track libraries** (~0.3 s cold start), **sample-accurate gapless playback**, **bit-perfect output**, and **zero telemetry**.

---

## Key Highlights

<table>
<tr>
<td width="50%" valign="top">

### Zero-Server NAS, DLNA & Desktop Drag-and-Drop
Stream directly from **Local folders, SMB, WebDAV, NFSv3, SFTP, and DLNA/UPnP MediaServers** with LAN auto-discovery (mDNS / WS-Discovery / SSDP), **drag-and-drop audio files or folders** straight into the desktop window, automatic **Home Wi-Fi SSID / Away** failover, and Jellyfin-style **`.lekis/index` shared scan indexes & `.lekis-meta.json` sidecars**.

</td>
<td width="50%" valign="top">

### Media Servers, Plex PIN, External Imports & Sync
First-class client for **OpenSubsonic (Navidrome, Gonic), Jellyfin, Emby, and Plex (4-digit PIN web login & server discovery)** with two-way sync, **iTunes XML / Spotify JSON & CSV** playlist matching import, full **HLC multi-device sync** (NAS folder or **`lekis-node`** HTTP hub), and **full library JSON backup/restore**.

</td>
</tr>
<tr>
<td width="50%" valign="top">

### Audiophile Rust Audio Engine & Bit-Perfect DAC
Native Symphonia decoding (**FLAC, ALAC, WAV, AIFF, Opus, Ogg, MP3, AAC, APE, TTA, DSD, CUE**), sample-accurate **gapless**, **Windows WASAPI Exclusive**, **Linux ALSA direct**, **macOS CoreAudio (Beta)**, **Android USB DAC bit-perfect output** (Android 14+ HAL + pure-Rust `usbfs` UAC1/UAC2), background **EBU R128 loudness scan** + ReplayGain Auto anti-clipping, and 10-band EQ.

</td>
<td width="50%" valign="top">

### Zero-Key Lyrics, AI Translation & 4 Languages
Cascading multi-source **artwork & word-by-word karaoke lyrics** (AMLL, LRCLIB, NetEase, QQ Music, KuGou, MusicBrainz, VocaDB, AcoustID) with **Windows Direct2D / Linux GTK3 / macOS floating lyrics**, **`F11` Fullscreen Stage**, opt-in **AI lyrics translation** (`Hy-MT3 1.8B` / Ollama / OpenAI), and full **4-language UI** (English, 简体中文, 繁體中文, 日本語).

</td>
</tr>
<tr>
<td width="50%" valign="top">

### Car Head-Unit Mode, Walkman, Cast & DLNA Receiver
Dedicated anti-glare **Car Head-Unit Mode** (Xiaomi HyperOS Car, BYD DiLink, AAOS) + **Android Auto**, pure-Rust **WSOLA pitch-preserving speed** (0.5×–3.0×), **Vinyl & Moonrise Walkman VU deck**, **Lekis Connect** LAN remote control, Chromecast/DLNA casting, and a built-in **Local DLNA MediaRenderer Receiver**.

</td>
<td width="50%" valign="top">

### 100% Local, Private & Community Rule / JS / WASM Plugins
Licensed under **MPL-2.0**. No accounts, no ads, no telemetry, no Google Play Services. Supports **Kazumi-style Declarative JSON Audio Source Rules (Plugin API 1.3)** alongside **JS + sandboxed `wasmi` WASM plugins** with domain allowlists and Ed25519 signature verification (zero copyrighted third-party rules bundled).

</td>
</tr>
</table>

---

## Screenshots & Showcase

<p align="center">
  <a href="https://lekis.aoxzh.org/assets/video/lekis-60s-16x9.mp4">
    <img src="website/assets/video/lekis-60s-16x9-poster.webp" alt="Lekis Music v1.0.0 60-second showcase" width="100%" />
  </a>
</p>

<table>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/hero-showcase.png" alt="Desktop Library & Multi-Device Showcase" width="100%" />
<br /><sub><strong>v1.0.0 Desktop Library &amp; Mobile Overview</strong></sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/desktop-now-playing-walkman.png" alt="Anodized Brushed-Aluminum Walkman Hi-Fi Deck" width="100%" />
<br /><sub><strong>Anodized Brushed-Aluminum Hi-Fi Walkman Deck (Dual Analog VU)</strong></sub>
</td>
</tr>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/desktop-now-playing-lyrics.png" alt="Desktop Dual-Column Synced Lyrics" width="100%" />
<br /><sub><strong>Dual-Column Synced &amp; Translated Lyrics</strong></sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/car-mode-showcase.png" alt="Android Car Head-Unit Mode" width="100%" />
<br /><sub><strong>Android Car Head-Unit Mode (Xiaomi / BYD / AAOS)</strong></sub>
</td>
</tr>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/desktop-now-playing-vinyl.png" alt="Desktop Now Playing Vinyl Mode" width="100%" />
<br /><sub><strong>Now Playing — Vinyl Deck Mode</strong></sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/mobile-showcase.png" alt="Android Mobile Cover, Walkman & Vinyl Showcase" width="100%" />
<br /><sub><strong>Android Mobile — Cover, Walkman &amp; Vinyl Deck</strong></sub>
</td>
</tr>
</table>

---

<a id="installation"></a>
<a id="platforms"></a>

## Installation (v1.0.0)

> **Touch Bar Edition:** the table below documents upstream v1.0.0 artifacts. The macOS build with the
> Touch Bar lyric bar is published **only in this fork's Releases**:
> **[download the DMG](https://github.com/tychoon/lekis-music/releases/latest)**, open it and drag
> `lekis.app` into Applications. See [System & hardware requirements](#this-fork-touch-bar-lyrics-edition).
> The DMG is ad-hoc signed and not notarized: if Gatekeeper blocks the first launch, right-click the app →
> **Open**, or allow it in System Settings → Privacy & Security ("Open Anyway").

All release artifacts are built automatically by GitHub Actions with verifiable `SHA256SUMS.txt`.

| Platform | Status | Download / Package Manager |
|---|---|---|
| **Windows** (10/11 x64) | **v1.0.0 Stable** | [Installer EXE / Portable ZIP](https://github.com/aoxzh/lekis-music/releases/latest) · **WinGet** (`aoxzh.LekisMusic`) |
| **Android** (8.0+, arm64 · Phone / Tablet / Car) | **v1.0.0 Stable** | [Signed APK](https://github.com/aoxzh/lekis-music/releases/latest) (Android Auto & Car Mode included; no Google Play Services required) |
| **Linux** (x86_64) | **v1.0.0 Stable** | [`x86_64.AppImage`](https://github.com/aoxzh/lekis-music/releases/latest) · **`.deb`** · **`.rpm`** · `.tar.gz` |
| **macOS** (Apple Silicon) | **v1.0.0 Beta** | [DMG / ZIP](https://github.com/aoxzh/lekis-music/releases/latest) *(CoreAudio auto sample-rate & Carbon hotkeys are Beta)* |
| **`lekis-node`** (Headless NAS Hub) | **v1.0.0 Stable** | [Linux / macOS / Windows binaries](https://github.com/aoxzh/lekis-music/releases/latest) · `ghcr.io/aoxzh/lekis-node:latest` (`amd64` / `arm64`) |

```powershell
winget install aoxzh.LekisMusic
```

> WinGet is in review at [microsoft/winget-pkgs#496948](https://github.com/microsoft/winget-pkgs/pull/496948). The command works after that pull request merges. macOS and Linux installs are the GitHub release files above. Personal Homebrew taps and Scoop buckets are not offered.

---

## Specifications & Supported Formats

| Category | Details |
|---|---|
| **Audio Formats** | FLAC, ALAC, WAV, AIFF, Opus, Ogg Vorbis, MP3, AAC / M4A, APE, TTA, DSD (DSF / DFF), CUE sheets |
| **Local & NAS** | Local folders (live watcher + desktop drag-and-drop), SMB, WebDAV, NFSv3, SFTP (password & OpenSSH key), DLNA/UPnP MediaServer |
| **Media Servers** | OpenSubsonic (Navidrome, Gonic, Airsonic), Jellyfin, Emby, Plex (4-digit PIN login + two-way favorites & playlists) |
| **Output & DSP** | Sample-accurate gapless, equal-power crossfade, Windows WASAPI Exclusive, Linux ALSA Direct, macOS CoreAudio (Beta), Android USB DAC bit-perfect (Android 14+ HAL + pure-Rust `usbfs` UAC1/UAC2), EBU R128 loudness scan + ReplayGain Auto anti-clipping, 10-band EQ, WSOLA 0.5×–3.0× speed + skip silence, A-B loop, Chromecast / DLNA cast & local DLNA MediaRenderer receiver, LAN Spatial Soundstage (Beta) |
| **Lyrics, Car & Desktop** | Multi-source synced & word-by-word lyrics, CJK furigana/pinyin, Windows Direct2D / Linux GTK3 / macOS floating lyrics, `F11` Fullscreen Stage, Windows taskbar transport / Jump List / startup, Android Auto & Car Head-Unit Mode (Xiaomi / BYD / AAOS), opt-in AI lyrics translation (`Hy-MT3 1.8B` / Ollama / OpenAI) |
| **Library & Sync** | 100k+ tracks (~0.3 s cold start), Composer/Work/Movement tags, Composers & Decades browser, Album Artist filter, Japanese kana/romaji + typo-tolerant search, Playlist Folders, 2×2 collages & drag-reorder, iTunes XML / Spotify JSON & CSV import, M3U/XSPF, full HLC sync (NAS + `lekis-node` HTTP), full JSON backup/restore, AcoustID fingerprinting, offline transcode profiles |
| **Plugins, i18n & Privacy** | Declarative JSON Rules (API 1.3) + local JS + sandboxed `wasmi` WASM plugins (Ed25519 verification; zero bundled third-party rules); **4 languages** (English, 简体中文, 繁體中文, 日本語); 100% local SQLite & OS keystore encrypted credentials; zero accounts, zero analytics, zero ads |

---

## Architecture & Building from Source

| Layer | Technology | Path |
|---|---|---|
| **Audio & Domain Core** | Rust 2021, tokio, SQLite, Symphonia, cpal / WASAPI / AAudio / `usbfs` | [`core/`](core/) |
| **FFI Bridge** | `flutter_rust_bridge` v2 | [`core/crates/lekis-bridge`](core/crates/lekis-bridge) |
| **Cross-Platform UI** | Flutter + Riverpod (ARB l10n) | [`app/`](app/) |
| **Desktop Lyrics** | Win32 Direct2D / DirectWrite & macOS native | [`core/crates/lekis-desktop-lyrics`](core/crates/lekis-desktop-lyrics) |
| **Plugin Runtime & SDK** | QuickJS + `wasmi` WASM, JSON Schema, TypeScript, WIT | [`plugin-sdk/`](plugin-sdk/) |
| **Headless NAS Node** | Axum OpenSubsonic + Sync Hub (`lekis-node`) | [`core/bins/lekis-node`](core/bins/lekis-node) |

<details>
<summary><strong>Repository Layout & Build Commands</strong></summary>

```text
core/                 Rust workspace (lekis-types, lekis-vfs, lekis-library, lekis-scanner,
                      lekis-providers, lekis-enrich, lekis-playback, lekis-desktop-lyrics,
                      lekis-plugin-host, lekis-core, lekis-bridge, lekis-node)
app/                  Flutter client (Android / Windows / macOS / Linux; Cargokit builds Rust)
packaging/            WinGet manifests (official registry)
plugin-sdk/           Community JS / WASM plugin protocol, schema & examples
design/               Cross-platform design tokens
docs/                 Architecture guide, screenshots & release notes
```

**Prerequisites:** Rust stable ([`core/rust-toolchain.toml`](core/rust-toolchain.toml)), Flutter stable (Dart `^3.14.0`), JDK 17 + NDK `28.2.13676358` (Android), Visual Studio C++ MSVC (Windows).

```bash
# Rust core: format, clippy, test
cd core && cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace

# Flutter app: analyze & test
cd app && flutter pub get && flutter analyze && flutter test

# Release builds
cd app && flutter build apk --release --target-platform android-arm64
cd app && flutter build windows --release
cd app && flutter build linux --release
```

</details>

---

<a id="faq"></a>

## FAQ

<details>
<summary><strong>Do I need to run a server like Navidrome, Jellyfin, or Plex?</strong></summary>

**No.** Point Lekis Music directly at local folders or NAS shares via **SMB, WebDAV, NFS, or SFTP** with zero server software. If you already run Navidrome, Jellyfin, Emby, or Plex, Lekis connects natively and can merge them with your local/NAS library.

</details>

<details>
<summary><strong>Does it support bit-perfect and gapless lossless playback?</strong></summary>

**Yes.** The Rust engine decodes lossless formats natively with sample-accurate gapless transitions (stripping MP3/AAC encoder delay & padding). Windows supports **WASAPI Exclusive Mode**, and Android supports **USB DAC bit-perfect output** via both Android 14+ `MIXER_BEHAVIOR_BIT_PERFECT` and a built-in pure-Rust **`usbfs` UAC1/UAC2 driver** (zero root, zero `libusb`, bypassing restricted OEM Audio HALs).

</details>

<details>
<summary><strong>Where is my data stored?</strong></summary>

100% on your device (Windows: `%APPDATA%\dev.lekis\lekis\`; Android: `dev.lekis.music` private storage). Server passwords and keys are encrypted with your OS keystore and never sent to any third-party cloud.

</details>

<details>
<summary><strong>Why do notification media controls look basic on vivo / iQOO OriginOS?</strong></summary>

Lekis implements Android's standard `MediaSession` + `MediaStyle` protocol, which renders the modern media card on stock Android, Pixel, Samsung One UI, Xiaomi HyperOS, and OPPO ColorOS. On vivo / iQOO OriginOS, SystemUI restricts Origin Player / Origin Island to an OEM allowlist and falls back to a basic notification card for third-party open-source players.

</details>

---

## Documentation & License

- [Architecture Guide](docs/ARCHITECTURE.md) · [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Plugin SDK](plugin-sdk/README.md) · [Packaging Guide](packaging/README.md)
- Licensed under the [Mozilla Public License 2.0 (MPL-2.0)](LICENSE).
