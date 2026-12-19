<div align="center">

<img src="app/assets/brand/mark.png" alt="月兔音乐 Logo" width="108" height="108" />

# 月兔音乐 · Lekis Music

**开源跨平台本地 / NAS 无损音乐播放器 · 无需部署服务端，开箱即听**

[![最新版本](https://img.shields.io/badge/Release-v1.0.0-6E5BF0.svg)](https://github.com/aoxzh/lekis-music/releases/latest)
[![开源协议: MPL-2.0](https://img.shields.io/badge/License-MPL--2.0-3B82F6.svg)](LICENSE)
[![核心: Rust](https://img.shields.io/badge/Core-Rust-F97316.svg)](core/)
[![界面: Flutter](https://img.shields.io/badge/UI-Flutter-02569B.svg)](app/)
[![支持平台](https://img.shields.io/badge/Platforms-Windows%20%7C%20Android%20%E4%B8%8E%E8%BD%A6%E6%9C%BA%20%7C%20Linux%20%7C%20macOS%20Beta-10B981.svg)](#安装与下载)
[![Touch Bar 歌词版](https://img.shields.io/badge/%E6%9C%AC%20Fork-Touch%20Bar%20%E6%AD%8C%E8%AF%8D%E7%89%88-FF6B35.svg)](#本-forktouch-bar-歌词版)

**[English](README.md)** · **简体中文** · **[🌐 官网](https://lekis.aoxzh.org)** · **[Releases 下载](https://github.com/aoxzh/lekis-music/releases)** · **[更新日志](CHANGELOG.md)** · **[插件 SDK](plugin-sdk/)** · **[Touch Bar 版 / DMG 下载](https://github.com/tychoon/lekis-music/releases/latest)**

</div>

<a id="本-forktouch-bar-歌词版"></a>

## 本 Fork：Touch Bar 歌词版

> **本仓库是 [`aoxzh/lekis-music`](https://github.com/aoxzh/lekis-music) v1.3.1 的 fork。**
> 原版的全部能力——Rust 音频核心、NAS / 媒体服务器、歌词、插件等——**全部保留**。
> **主要新增** macOS Touch Bar 上的歌词条与播放控制；另修复了原版两个问题（非 UTF-8 歌词乱码、同一专辑被拆成多张）。详见下文。
> **[在本 fork 的 Releases 下载 DMG](https://github.com/tychoon/lekis-music/releases/latest)**

### 在原版基础上加了什么

| 层面 | 改动 |
|---|---|
| macOS Runner | 新增 `app/macos/Runner/TouchBarController.swift`：Swift 原生 `NSTouchBar`，在 `MainFlutterWindow.swift` 中挂载，并在 `Runner.xcodeproj` 注册 |
| 平台通道 | 新增 `dev.lekis/touch_bar` `MethodChannel`，连通 AppKit 与 Flutter |
| Flutter / Dart | 新增 `app/lib/src/platform/touch_bar.dart`（歌词行选取、播放状态、动作处理），`app_shell.dart` 挂上 `TouchBarRuntimeHost` |
| 测试 | 新增 `app/test/touch_bar_lyrics_test.dart`，覆盖无歌词回退、行选取、倍速搜索显示 |
| 歌词编码修复 | `core/crates/lekis-core/src/lyrics_local.rs` 改用 `chardetng` + `encoding_rs` 识别 GB18030/GBK、Big5、Shift_JIS 侧车，不再做有损 UTF-8 解码；`services/library/enrich.rs` 自动修复已缓存的乱码歌词。详见下文 |
| 专辑分组修复 | `core/crates/lekis-library` 把专辑身份从「专辑名 + 回退的单曲艺人」改为「**音源 + 目录 + 专辑名**」；迁移 `0019_album_group_key.sql` 自动合并旧库里重复的专辑行。详见下文 |
| 仅构建相关 | macOS 改用 CocoaPods 构建（`Podfile`、`Podfile.lock`、xcconfig / workspace / pbxproj / xcscheme 清理）并在项目级设置 `enable-swift-package-manager: false`，因为构建机 macOS 27 上 `sandbox-exec` 被系统禁用。**未改动生成的桥接代码。** |

### 粤语 / 繁体歌词乱码修复

原版对非 UTF-8 的 LRC / TXT 侧车一律用 `String::from_utf8_lossy` 解码，导致 **GBK/GB18030 与 Big5** 编码的汉字全部变成 U+FFFD 替换字符（「锟斤拷」/ 方块），应用内歌词窗口和 Touch Bar 都会显示乱码。粤语、繁体歌曲最容易中招，因为港台老 LRC 多用这些编码。本 fork 用 `chardetng` + `encoding_rs` 探测编码并严格解码（与项目 CUE 解析器同款方案），不插入替换字符；若**已缓存**的侧车歌词里含替换字符，核心会清掉这首的旧缓存并用修复后的解码重读侧车，已有曲库自动恢复，**无需重新扫描或手动清理数据库**。

### 专辑分组修复（同一专辑被拆成多张）

原版用 `(title_norm, artist_norm)` 作为专辑身份，且缺 `ALBUMARTIST` 标签时**回退用单曲艺人**当专辑艺人。当文件都在同一目录、专辑标签是合辑 / 分类名（`Misc`、`杂锦`、`Classical`、`Man Ray`…），或一张真专辑里少数曲目带 `feat.` 署名时，同一张专辑就会被拆成几十张「一首歌一张专辑」。本 fork 改为按 **`(group_key, title_norm)`** 识别专辑，`group_key` = 音源 ID + 文件相对目录（远端音源为 `remote:<音源 ID>`）；不同目录或不同音源的同名专辑仍各自独立，原有的艺人显示与搜索语义不变。迁移 `0019_album_group_key.sql` 会在首次启动时自动合并已有曲库中的重复专辑行，并重定向曲目、专辑艺人关联、远端映射与增强候选，**无需重新扫描**。

### 功能特性

1. **靠左侧依次排列**：播放/暂停按钮 → 下一首按钮 → 歌词。两个按钮均为**无边框紧凑图标按钮**（去掉圆角底板），把横向宽度让给歌词。
2. **图标随播放状态切换**：播放中显示 `pause.fill`，暂停时显示 `play.fill`（缓冲时不会闪烁）。
3. **下一首按钮**：短按跳到下一首；**长按（0.35 秒）**进入 **3.0× 倍速播放搜索**（复用原有 WSOLA 变速不变调），歌词随播放位置同步滚动便于定位，松开后恢复原倍速。
4. **纯音乐 / 无歌词的歌**：显示 `歌曲名 - 歌手/作者`；间奏空行显示 `♪ ♪ ♪`。
5. **切到其他 App 仍常驻**：通过私有 SPI `NSTouchBar.presentSystemModalTouchBar:placement:systemTrayItemIdentifier:` 以 `placement=0` 呈现，**右侧系统控制条（亮度、音量、Siri 等）保持显示**；若被关闭，切回 Lekis 时重新呈现并重推当前歌词。SPI 不可用时降级为公开的 `NSApplication.touchBar`（仅前台可见）。

### 系统与硬件要求

| | 要求 |
|---|---|
| **macOS** | **12.0 Monterey 及以上**（`MACOSX_DEPLOYMENT_TARGET = 12.0`）；在 **macOS 27.3** 上构建并实测 |
| **架构** | **通用二进制：`arm64` + `x86_64`**（Releases 里的 DMG） |
| **硬件** | 必须是**配备 Touch Bar 的 MacBook Pro**：2016–2020 年 Intel 13″ / 15″ / 16″ 机型，以及 2020 款 13″ M1（`MacBookPro17,1`）。**MacBook Air、14″ / 16″ M1 Pro / Max 及之后的所有 Mac 均无 Touch Bar** —— 应用仍可正常运行，但没有触控栏可显示内容 |
| **系统设置** | 「键盘 → 触控栏显示」需允许 App 内容（`appWithControlStrip` / `app`）；设为**「仅功能键」**时歌词条不会出现 |
| **已知限制** | 跨 App 常驻依赖未公开 SPI，已做运行时探测与降级，但未来 macOS 升级可能使其失效 |

构建工具链：Flutter 3.50.3 / Dart 3.14.3 + rustup stable Rust；`flutter analyze` 零问题，637 项 Flutter 测试、118 项 `lekis-library` 与 189 项 `lekis-core` Rust 单测全部通过。

---

> **月兔音乐（Lekis Music）** 是一款隐私优先、开源免费（MPL-2.0）的高解析音乐播放器，由 **Rust 音频与曲库核心** + **Flutter 跨平台界面** 驱动。**无需在 NAS 上部署任何服务端**，直接局域网自动发现并播放本机和 **SMB / WebDAV / NFS / SFTP** 无损曲库；同时也原生接入 **Navidrome / OpenSubsonic、Jellyfin、Emby、Plex** 并支持双向写回与歌单同步。专为 **10 万首级大曲库**（~0.3 秒冷启动）、**样本级无缝播放** 与 **比特完美输出** 打造。

---

## 核心特色

<table>
<tr>
<td width="50%" valign="top">

### 免服务端直连 NAS、DLNA 与桌面拖拽播放
直接扫描并无损串流 **本地目录、SMB、WebDAV、NFSv3、SFTP 与 DLNA/UPnP 媒体服务器**；桌面端支持**直接拖拽音频文件或文件夹进窗口立即播放/入库**，配合局域网自动发现、**家庭 Wi-Fi SSID** 内外网切换及 **`.lekis/index` 共享索引与 `.lekis-meta.json` 侧车**，多设备免重复读音频。

</td>
<td width="50%" valign="top">

### 媒体服务器、Plex PIN、外部导入与全量同步
原生支持 **OpenSubsonic（Navidrome 等）、Jellyfin、Emby、Plex（4 位 PIN 码网页登录与服务器发现）**；支持 **iTunes XML / Spotify JSON & CSV** 歌单按元数据智能匹配导入、跨设备 **HLC 全量同步**（NAS 目录或 **`lekis-node`** HTTP 中枢）以及完整非敏感资料库 **JSON 备份恢复**。

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 发烧级 Rust 引擎与多平台比特完美直出
原生解码 **FLAC、ALAC、WAV、AIFF、Opus、Ogg、MP3、AAC、APE、TTA、DSD（DSF/DFF）与 CUE**；样本级无缝播放、**Windows WASAPI 独占**、**Linux ALSA 直出**、**macOS CoreAudio（Beta）**、**Android USB DAC 比特完美直出**（Android 14+ HAL + 纯 Rust `usbfs`）、**EBU R128 响度扫描**与防削波 ReplayGain Auto。

</td>
<td width="50%" valign="top">

### 免 Key 歌词、AI 翻译、全屏舞台与四语界面
内置多源封面与**逐字卡拉 OK 双语歌词**（含 AcoustID 声学指纹与中日英艺人互认），支持 **Windows Direct2D / Linux GTK3 / macOS 悬浮歌词**、**`F11` 独立全屏舞台**、可选 **AI 歌词翻译**（`Hy-MT3 1.8B` / Ollama / OpenAI），以及完整 **四语言界面**（简体中文 / 繁體中文 / English / 日本語）。

</td>
</tr>
<tr>
<td width="50%" valign="top">

### 安卓车机大屏、随身听卡座与本机 DLNA 接收端
专为**小米澎湃车机、比亚迪 DiLink、AAOS** 打造的抗眩光横屏**车载大屏模式** + **Android Auto** 完整浏览树；内置**黑胶唱盘**与**阳极氧化 Hi-Fi 随身听双 VU 卡座**，支持 **Lekis Connect** 局域网遥控、Chromecast/DLNA 投屏与**本机 DLNA MediaRenderer 投屏接收端**。

</td>
<td width="50%" valign="top">

### 纯粹本地、声明式社区音源规则与 JS / WASM 插件
采用 **MPL-2.0** 开源协议，**无账号、无广告、无遥测**。支持类 Kazumi 思路的 **声明式 JSON 社区音源规则引擎（Plugin API 1.3）** 与 **JS + 沙箱 `wasmi` WASM 插件**（域名白名单 + Ed25519 验签，本体绝不内置任何侵权第三方音源）。

</td>
</tr>
</table>

---

## 界面截图与 v1.0.0 宣传片

<p align="center">
  <a href="https://lekis.aoxzh.org/assets/video/lekis-60s-16x9.mp4">
    <img src="website/assets/video/lekis-60s-16x9-poster.webp" alt="月兔音乐 v1.0.0 60 秒宣传片" width="100%" />
  </a>
</p>

<table>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/hero-showcase.png" alt="月兔音乐 v1.0.0 桌面资料库与跨端概览" width="100%" />
<br /><sub><strong>v1.0.0 桌面资料库与多端概览</strong></sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/desktop-now-playing-walkman.png" alt="阳极氧化拉丝铝 Hi-Fi 随身听双 VU 卡座" width="100%" />
<br /><sub><strong>阳极氧化拉丝铝 Hi-Fi 随身听双模拟 VU 卡座</strong></sub>
</td>
</tr>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/desktop-now-playing-lyrics.png" alt="月兔音乐桌面宽屏双栏逐字歌词" width="100%" />
<br /><sub><strong>宽屏双栏逐字与 AI 翻译歌词</strong></sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/car-mode-showcase.png" alt="月兔音乐安卓车机大屏模式" width="100%" />
<br /><sub><strong>安卓车载大屏模式（小米澎湃 / 比亚迪 DiLink / AAOS）</strong></sub>
</td>
</tr>
<tr>
<td width="50%" align="center">
<img src="docs/screenshots/desktop-now-playing-vinyl.png" alt="月兔音乐桌面黑胶唱盘模式" width="100%" />
<br /><sub><strong>正在播放 · 黑胶唱盘视觉</strong></sub>
</td>
<td width="50%" align="center">
<img src="docs/screenshots/mobile-showcase.png" alt="月兔音乐 Android 手机播放页、随身听与黑胶模式" width="100%" />
<br /><sub><strong>Android 移动端 · 封面 / 随身听 / 黑胶卡座</strong></sub>
</td>
</tr>
</table>

---

<a id="安装与下载"></a>

## 安装与下载（v1.0.0 正式版）

> **Touch Bar 歌词版**：下表是原版 v1.0.0 的产物说明。带 Touch Bar 歌词条的 macOS 构建**只在本 fork 的 Releases 发布**：
> **[下载 DMG](https://github.com/tychoon/lekis-music/releases/latest)**，打开后把 `lekis.app` 拖进「应用程序」即可。
> 系统版本与机型要求见[本 Fork：Touch Bar 歌词版](#本-forktouch-bar-歌词版)。
> DMG 为 ad-hoc 签名、未经 Apple 公证：首次打开若被 Gatekeeper 拦截，可右键应用 →「打开」，
> 或在「系统设置 → 隐私与安全性」中点「仍要打开」。

所有正式产物均由 GitHub Actions 自动构建并附带 `SHA256SUMS.txt` 校验和。

| 平台 | 当前阶段 | 下载与包管理器 |
|---|---|---|
| **Windows**（10/11 x64） | **v1.0.0 正式版** | [安装器 EXE / 便携 ZIP](https://github.com/aoxzh/lekis-music/releases/latest) · **WinGet**（`aoxzh.LekisMusic`） |
| **Android**（8.0+ arm64 · 手机 / 平板 / 车机） | **v1.0.0 正式版** | [正式签名 APK](https://github.com/aoxzh/lekis-music/releases/latest)（含车载大屏模式与 Android Auto；无需 Google 服务） |
| **Linux**（x86_64） | **v1.0.0 正式版** | [`x86_64.AppImage`](https://github.com/aoxzh/lekis-music/releases/latest) · **`.deb`** · **`.rpm`** · `.tar.gz` |
| **macOS**（Apple Silicon） | **v1.0.0 Beta** | [DMG / ZIP](https://github.com/aoxzh/lekis-music/releases/latest) *(CoreAudio 自动切频与 Carbon 全局热键为 Beta)* |
| **`lekis-node`**（无头 NAS 节点） | **v1.0.0 正式版** | [Linux / macOS / Windows 二进制](https://github.com/aoxzh/lekis-music/releases/latest) · `ghcr.io/aoxzh/lekis-node:latest`（`amd64` / `arm64`） |

```powershell
winget install aoxzh.LekisMusic
```

> WinGet 正在审核：[microsoft/winget-pkgs#496948](https://github.com/microsoft/winget-pkgs/pull/496948)。合并之后上面的命令才能用。macOS 和 Linux 先用上面的 GitHub Release 安装包。不提供自建 Homebrew Tap 或 Scoop bucket。

---

## 技术规格与格式支持

| 类别 | 支持详情 |
|---|---|
| **音频格式** | FLAC、ALAC、WAV、AIFF、Opus、Ogg Vorbis、MP3、AAC / M4A、APE、TTA、DSD（DSF / DFF）、CUE 分轨 |
| **本地与 NAS** | 本地文件夹（实时监听 + 桌面直接拖拽播放/入库）、SMB、WebDAV、NFSv3、SFTP（密码与 OpenSSH 私钥）、DLNA/UPnP 媒体服务器 |
| **媒体服务器** | OpenSubsonic（Navidrome / Gonic / Airsonic）、Jellyfin、Emby、Plex（4 位 PIN 网页登录 + 收藏与歌单双向写回） |
| **音频输出与 DSP** | 样本级无缝播放、智能静音交叉淡入淡出、Windows WASAPI 独占、Linux ALSA 直出、macOS CoreAudio（Beta）、Android USB DAC 比特完美直出（Android 14+ HAL + 纯 Rust `usbfs`）、EBU R128 响度扫描与防削波 ReplayGain Auto、10 段均衡器、WSOLA 0.5×–3.0× 倍速与跳过静音、A-B 复读、Chromecast / DLNA 投屏与本机 DLNA MediaRenderer 接收端、局域网空间声场（Beta） |
| **歌词、车机与桌面** | 多源逐字/双语歌词、中日韩注音、Windows Direct2D / Linux GTK3 / macOS 悬浮歌词、`F11` 全屏舞台、Windows 任务栏播控/Jump List/开机自启、Android Auto 与车载大屏模式（小米/比亚迪/AAOS）、可选 AI 歌词翻译（`Hy-MT3 1.8B` / Ollama / OpenAI） |
| **曲库、歌单与同步** | 10 万首 ~0.3 秒冷启动、Composer/Work/Movement 标签、作曲家与年代浏览、专辑艺人筛选、日语假名/罗马音与容错搜索、歌单文件夹/四宫格拼贴/拖拽排序、iTunes XML / Spotify JSON & CSV 匹配导入、M3U/XSPF、全量 HLC 同步（NAS + `lekis-node` HTTP）、完整 JSON 备份恢复、AcoustID 指纹、离线下载转码档位 |
| **插件、多语与隐私** | 声明式社区音源规则引擎（API 1.3）+ JS + 沙箱 `wasmi` WASM 插件（Ed25519 验签，绝不内置侵权规则）；**四语言界面**（简体中文 / 繁體中文 / English / 日本語）；100% 本地 SQLite 与系统钥匙串加密；零账号、零遥测、零广告 |

---

## 技术架构与源码构建

| 层级 | 技术栈 | 目录 |
|---|---|---|
| **音频与业务核心** | Rust 2021、tokio、SQLite、Symphonia、cpal / WASAPI / AAudio / `usbfs` | [`core/`](core/) |
| **FFI 桥接层** | `flutter_rust_bridge` v2 | [`core/crates/lekis-bridge`](core/crates/lekis-bridge) |
| **跨平台界面** | Flutter + Riverpod（标准 ARB 本地化） | [`app/`](app/) |
| **桌面悬浮歌词** | Win32 Direct2D / DirectWrite 与 macOS 原生 | [`core/crates/lekis-desktop-lyrics`](core/crates/lekis-desktop-lyrics) |
| **插件运行时与 SDK** | QuickJS + `wasmi` WASM、JSON Schema、TypeScript、WIT | [`plugin-sdk/`](plugin-sdk/) |
| **无头 NAS 节点** | Axum OpenSubsonic + 同步中枢（`lekis-node`） | [`core/bins/lekis-node`](core/bins/lekis-node) |

<details>
<summary><strong>目录结构与常用构建命令</strong></summary>

```text
core/                 Rust 工作区（lekis-types / vfs / library / scanner / providers /
                      enrich / playback / desktop-lyrics / plugin-host / core / bridge / node）
app/                  Flutter 客户端（Android / Windows / macOS / Linux，Cargokit 自动编 Rust）
packaging/            WinGet 官方源分发清单
plugin-sdk/           社区 JS / WASM 插件协议、Schema 与示例
design/               跨平台设计 Token
docs/                 架构文档、界面截图与更新说明
```

**开发环境**：Rust stable（[`core/rust-toolchain.toml`](core/rust-toolchain.toml)）、Flutter stable（Dart `^3.14.0`）、JDK 17 + NDK `28.2.13676358`（Android）、Visual Studio C++ MSVC（Windows）。

```bash
# Rust 核心：格式化、静态检查、测试
cd core && cargo fmt --all && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace

# Flutter 客户端：静态分析与测试
cd app && flutter pub get && flutter analyze && flutter test

# 正式构建
cd app && flutter build apk --release --target-platform android-arm64
cd app && flutter build windows --release
cd app && flutter build linux --release
```

</details>

---

## 常见问题

<details>
<summary><strong>使用月兔音乐必须部署 Navidrome / Jellyfin / Plex 服务端吗？</strong></summary>

**不需要。** 你可以直接通过 **SMB / WebDAV / NFS / SFTP** 播放 NAS 共享目录或本机文件夹，零服务端配置。如果你已经部署了 Navidrome、Jellyfin、Emby 或 Plex，也可以原生接入并与本地曲库统一管理。

</details>

<details>
<summary><strong>支持无损、无缝播放和比特完美输出吗？</strong></summary>

**支持。** Rust 引擎原生解码各类无损与 DSD/CUE 格式，支持样本级无缝过渡（自动去除 MP3/AAC 编码器延迟与填充）；Windows 支持 **WASAPI 独占模式**，Android 同时支持 Android 14+ `MIXER_BEHAVIOR_BIT_PERFECT` 与内置的**纯 Rust `usbfs` UAC1/UAC2 USB DAC 比特完美直出驱动**（无需 root 与 `libusb`，可绕过受限的厂商 Audio HAL）。

</details>

<details>
<summary><strong>我的曲库与密码数据存在哪里？</strong></summary>

100% 保存在本机（Windows：`%APPDATA%\dev.lekis\lekis\`；Android：`dev.lekis.music` 私有目录）。所有服务器凭据均使用系统钥匙串加密，不经过任何第三方云服务器。

</details>

<details>
<summary><strong>为什么 vivo / iQOO OriginOS 的通知栏媒体控件较简单、不支持原子岛？</strong></summary>

月兔音乐完整实现了 Android 标准的 `MediaSession` + `MediaStyle` 协议，在原生 Android、Pixel、三星 One UI、小米澎湃 OS 与 OPPO ColorOS 上均自动渲染现代媒体卡片。但 vivo / iQOO OriginOS 将原子随身听与原子岛限制在封闭的系统白名单内，对第三方开源播放器会强制降级为传统样式，属于系统策略限制，我们不采用伪装商业包名的绕过方案。

</details>

---

## 文档与开源协议

- [架构文档](docs/ARCHITECTURE.md) · [更新日志](CHANGELOG.md) · [贡献指南](CONTRIBUTING.md) · [插件 SDK](plugin-sdk/README.md) · [软件源分发指南](packaging/README.md)
- 本项目采用 [Mozilla Public License 2.0 (MPL-2.0)](LICENSE) 开源协议。
