// Touch Bar 歌词条（macOS）。
//
// 布局固定在左侧：播放/暂停 → 下一首 → 歌词，顺序即 defaultItemIdentifiers 的顺序；
// 不设置 principalItemIdentifier，也不插入 otherItemsProxy，避免被系统居中或被其它 bar 挤掉。
//
// 跨 App 常驻走 NSTouchBar 的 system modal SPI（Pock 同款，placement=0 保留右侧系统控制条）：
//   +presentSystemModalTouchBar:placement:systemTrayItemIdentifier:
// SDK 没有声明这个选择器，所以用 ObjC runtime 动态调用；探测不到时降级为公开的
// NSApplication.touchBar（只在 Lekis 处于前台时显示）。
//
// 与 Flutter 的约定（MethodChannel "dev.lekis/touch_bar"）：
//   Dart → 原生  setState {playing, text} / capabilities
//   原生 → Dart  onAction {action: playPause|next|speedSearchStart|speedSearchEnd|closed|reactivated}

import AppKit
import Darwin
import FlutterMacOS

private extension NSTouchBarItem.Identifier {
    static let lekisPlayPause = NSTouchBarItem.Identifier("dev.lekis.touchbar.playPause")
    static let lekisNext = NSTouchBarItem.Identifier("dev.lekis.touchbar.next")
    static let lekisLyrics = NSTouchBarItem.Identifier("dev.lekis.touchbar.lyrics")
}

// MARK: - 系统模态 Touch Bar 的私有 SPI

private let presentModalSelector =
    NSSelectorFromString("presentSystemModalTouchBar:placement:systemTrayItemIdentifier:")
private let dismissModalSelector = NSSelectorFromString("dismissSystemModalTouchBar:")

// Swift 直接声明这个 selector 会触发 IRGen 崩溃，必须走 objc_msgSend 函数指针。
private let objcMsgSend5:
    @convention(c) (AnyObject, Selector, AnyObject?, Int64, AnyObject?) -> Void = {
        let sym = dlsym(dlopen(nil, RTLD_LAZY), "objc_msgSend")
        return unsafeBitCast(
            sym,
            to: (@convention(c) (AnyObject, Selector, AnyObject?, Int64, AnyObject?) -> Void).self
        )
    }()

private let objcMsgSend1: @convention(c) (AnyObject, Selector, AnyObject?) -> Void = {
    let sym = dlsym(dlopen(nil, RTLD_LAZY), "objc_msgSend")
    return unsafeBitCast(
        sym,
        to: (@convention(c) (AnyObject, Selector, AnyObject?) -> Void).self
    )
}()

private enum ModalTouchBar {
    private static var cls: AnyObject? { NSClassFromString("NSTouchBar") as AnyObject? }

    /// 运行时探测：macOS 升级移除 SPI 时自动降级，不影响 App 主功能。
    static var available: Bool {
        guard let cls = cls else { return false }
        return cls.responds(to: presentModalSelector)
            && cls.responds(to: dismissModalSelector)
    }

    /// placement=0：模态条占左侧应用区，右侧系统 Control Strip（亮度/音量/Siri 等）保持可见；
    /// 切换前台 App 后仍然保留。placement=1 是全宽接管，会把系统按钮整排挤掉（Pock 的 fullWidth 模式），
    /// 这里刻意不用，代价是歌词区可用宽度比全宽模式窄一些。
    static func present(_ bar: NSTouchBar) {
        guard let cls = cls, cls.responds(to: presentModalSelector) else { return }
        objcMsgSend5(cls, presentModalSelector, bar, 0, nil)
    }

    static func dismiss(_ bar: NSTouchBar) {
        guard let cls = cls, cls.responds(to: dismissModalSelector) else { return }
        objcMsgSend1(cls, dismissModalSelector, bar)
    }
}

// MARK: - 支持长按的 Touch Bar 按钮
//
// 短按 = 点击，长按（≥0.35s）= 倍速播放搜索。Touch Bar 传直接触摸，Xcode 模拟器传鼠标事件，
// 两条事件路径都接进来；定时器加到 .common mode，保证事件跟踪期间也能按时触发。
// NSPressGestureRecognizer 是 AppKit 为 Touch Bar 官方提供的手势，作为第二重保障。
private final class HoldSensingButton: NSButton {
    var onTap: (() -> Void)?
    var onHoldBegin: (() -> Void)?
    var onHoldEnd: (() -> Void)?

    private static let holdDelay: TimeInterval = 0.35
    private var holdTimer: Timer?
    private var armed = false
    private var holding = false

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        allowedTouchTypes = .direct
        let press = NSPressGestureRecognizer(target: self, action: #selector(pressChanged(_:)))
        press.minimumPressDuration = Self.holdDelay
        press.allowedTouchTypes = .direct
        addGestureRecognizer(press)
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        allowedTouchTypes = .direct
    }

    // 不调用 super：短按/长按都由下面的状态机发一次，避免和 NSButton 的 target/action 重复触发。
    override func touchesBegan(with event: NSEvent) { arm(); isHighlighted = true }
    override func touchesEnded(with event: NSEvent) { isHighlighted = false; finish() }
    override func touchesCancelled(with event: NSEvent) { isHighlighted = false; finish(cancelled: true) }
    override func mouseDown(with event: NSEvent) { arm(); isHighlighted = true }
    override func mouseUp(with event: NSEvent) { isHighlighted = false; finish() }

    private func arm() {
        guard !armed else { return }
        armed = true
        let timer = Timer(timeInterval: Self.holdDelay, repeats: false) { [weak self] _ in
            Task { @MainActor in self?.beginHold() }
        }
        RunLoop.main.add(timer, forMode: .common)
        holdTimer = timer
    }

    @objc private func pressChanged(_ recognizer: NSPressGestureRecognizer) {
        switch recognizer.state {
        case .began:
            beginHold()
        case .ended:
            finish()
        case .cancelled, .failed:
            // 短按时按压手势会 failed：此时不能消费掉点击，交给 touchesEnded / mouseUp。
            if holding { finish() }
        default:
            break
        }
    }

    private func beginHold() {
        armed = true
        guard !holding else { return }
        holding = true
        holdTimer?.invalidate()
        holdTimer = nil
        onHoldBegin?()
    }

    private func finish(cancelled: Bool = false) {
        holdTimer?.invalidate()
        holdTimer = nil
        guard armed else { return }
        armed = false
        if holding {
            holding = false
            onHoldEnd?()
        } else if !cancelled {
            onTap?()
        }
    }
}

// MARK: - Touch Bar 控制器

@MainActor
final class LekisTouchBarController: NSObject, NSTouchBarDelegate {
    static let shared = LekisTouchBarController()

    // 无边框图标按钮只需容纳 SF Symbol；省下的横向宽度全部留给歌词
    // （旧版：46 + 46 + 420 = 512；现在：30 + 30 + 452 = 512，总宽不变）。
    private static let buttonWidth: CGFloat = 30
    private static let lyricsWidth: CGFloat = 452

    private var channel: FlutterMethodChannel?
    /// bar 只构建一次并长期持有：反复 rebuild + dismiss 会让系统侧的
    /// NSTouchBarItemContainerView 二次释放导致 SIGSEGV（Pock 的实测结论）。
    private var bar: NSTouchBar?
    private var playButton: NSButton?
    private var lyricField: NSTextField?
    private var playing = false
    private var lyricText = "Lekis"
    private var userDismissed = false
    private var activeObserver: NSObjectProtocol?
    private var keepAliveTimer: Timer?

    private override init() { super.init() }

    func attach(binaryMessenger: FlutterBinaryMessenger) {
        guard channel == nil else { return }
        let channel = FlutterMethodChannel(
            name: "dev.lekis/touch_bar",
            binaryMessenger: binaryMessenger
        )
        channel.setMethodCallHandler { [weak self] call, result in
            Task { @MainActor in self?.handle(call, result: result) }
        }
        self.channel = channel

        installBar()
        observeActivation()
        startKeepAlive()
        // 启动期直接 present 会与系统 TouchBarServer 死锁，必须延后。
        for delay in [1.5, 5.0] as [TimeInterval] {
            DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
                Task { @MainActor in self?.presentModal() }
            }
        }
    }

    private func installBar() {
        let bar = NSTouchBar()
        bar.delegate = self
        bar.defaultItemIdentifiers = [.lekisPlayPause, .lekisNext, .lekisLyrics]
        // 不设 customizationIdentifier / principalItemIdentifier：不可被自定义排序，也不会居中。
        self.bar = bar
        // 公开通道只作降级兜底：SPI 可用时走 system modal 一条通道，避免同一个 bar
        // 同时出现在 app bar 与 modal bar 里、被系统创建两套 item 视图。
        if !ModalTouchBar.available {
            NSApplication.shared.touchBar = bar
        }
    }

    private func observeActivation() {
        activeObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didBecomeActiveNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            Task { @MainActor in
                guard let self else { return }
                // 用户关过（或系统收起过）→ 切回 Lekis 时重新显示，并把最新歌词推给原生。
                self.userDismissed = false
                self.presentModal()
                self.emit("reactivated")
            }
        }
    }

    /// 系统会在空闲/切换前台 App 时收起 modal bar；30s 复用同一个 bar 重新呈现即可保活。
    private func startKeepAlive() {
        keepAliveTimer = Timer.scheduledTimer(withTimeInterval: 30, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.keepAlive() }
        }
    }

    private func keepAlive() {
        guard let bar, ModalTouchBar.available else { return }
        guard bar.isVisible else {
            // 关闭后不和用户抢：等 Lekis 重新激活再呈现。
            if !userDismissed {
                userDismissed = true
                emit("closed")
            }
            return
        }
        ModalTouchBar.present(bar)
    }

    private func presentModal() {
        guard let bar, ModalTouchBar.available, !userDismissed else { return }
        ModalTouchBar.present(bar)
    }

    // MARK: Flutter 通道

    private func handle(_ call: FlutterMethodCall, result: @escaping FlutterResult) {
        switch call.method {
        case "setState":
            applyState(call.arguments as? [String: Any] ?? [:])
            result(nil)
        case "capabilities":
            result(["modal": ModalTouchBar.available])
        default:
            result(FlutterMethodNotImplemented)
        }
    }

    private func applyState(_ args: [String: Any]) {
        // StandardMethodCodec 的 bool 通常是 NSNumber，也可能被桥接成 Swift Bool。
        let flag = (args["playing"] as? NSNumber)?.boolValue
            ?? (args["playing"] as? Bool)
        if let playing = flag {
            self.playing = playing
            updatePlayIcon()
        }
        if let text = args["text"] as? String {
            let clipped = String(text.prefix(160))
            if clipped != lyricText {
                lyricText = clipped
                lyricField?.stringValue = clipped
                lyricField?.toolTip = clipped
            }
        }
    }

    private func updatePlayIcon() {
        // 播放中显示暂停图标，暂停时显示播放图标。
        let symbol = playing ? "pause.fill" : "play.fill"
        playButton?.image = NSImage(
            systemSymbolName: symbol,
            accessibilityDescription: playing ? "暂停 / Pause" : "播放 / Play"
        )
        playButton?.contentTintColor = .white
    }

    private func emit(_ action: String) {
        channel?.invokeMethod("onAction", arguments: ["action": action])
    }

    // MARK: NSTouchBarDelegate

    func touchBar(
        _ touchBar: NSTouchBar,
        makeItemForIdentifier identifier: NSTouchBarItem.Identifier
    ) -> NSTouchBarItem? {
        switch identifier {
        case .lekisPlayPause:
            let button = NSButton(
                title: "",
                image: NSImage(
                    systemSymbolName: "play.fill",
                    accessibilityDescription: "播放 / Play"
                ) ?? NSImage(),
                target: self,
                action: #selector(playPauseTapped)
            )
            button.frame = NSRect(x: 0, y: 0, width: Self.buttonWidth, height: 30)
            configure(button: button)
            playButton = button
            updatePlayIcon()
            let item = NSCustomTouchBarItem(identifier: identifier)
            item.view = button
            return item

        case .lekisNext:
            let button = HoldSensingButton(frame: NSRect(x: 0, y: 0, width: Self.buttonWidth, height: 30))
            configure(button: button)
            button.image = NSImage(
                systemSymbolName: "forward.end.fill",
                accessibilityDescription: "下一首（长按倍速搜索） / Next (hold to speed-search)"
            )
            button.onTap = { [weak self] in Task { @MainActor in self?.emit("next") } }
            button.onHoldBegin = { [weak self] in
                Task { @MainActor in self?.emit("speedSearchStart") }
            }
            button.onHoldEnd = { [weak self] in
                Task { @MainActor in self?.emit("speedSearchEnd") }
            }
            let item = NSCustomTouchBarItem(identifier: identifier)
            item.view = button
            return item

        case .lekisLyrics:
            let field = NSTextField(labelWithString: lyricText)
            field.font = NSFont.systemFont(ofSize: 13, weight: .medium)
            field.textColor = .labelColor
            field.lineBreakMode = .byTruncatingTail
            field.alignment = .left
            field.toolTip = lyricText
            field.translatesAutoresizingMaskIntoConstraints = false
            let container = NSView(frame: NSRect(x: 0, y: 0, width: Self.lyricsWidth, height: 30))
            container.addSubview(field)
            NSLayoutConstraint.activate([
                container.widthAnchor.constraint(equalToConstant: Self.lyricsWidth),
                container.heightAnchor.constraint(equalToConstant: 30),
                field.leadingAnchor.constraint(equalTo: container.leadingAnchor),
                field.trailingAnchor.constraint(equalTo: container.trailingAnchor),
                field.centerYAnchor.constraint(equalTo: container.centerYAnchor),
            ])
            lyricField = field
            let item = NSCustomTouchBarItem(identifier: identifier)
            item.view = container
            return item

        default:
            return nil
        }
    }

    private func configure(button: NSButton) {
        button.imagePosition = .imageOnly
        // 无边框图标按钮：去掉圆角底板和边框，只留 SF Symbol，减少横向占位。
        button.bezelStyle = .rounded
        button.controlSize = .small
        button.isBordered = false
        button.contentTintColor = .white
        button.symbolConfiguration = NSImage.SymbolConfiguration(pointSize: 16, weight: .medium)
    }

    @objc private func playPauseTapped() {
        emit("playPause")
    }
}
