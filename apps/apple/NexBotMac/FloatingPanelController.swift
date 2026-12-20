import AppKit
import Carbon.HIToolbox
import Observation
import SwiftUI
import NexClientKit

private let floatHotKeySignature: OSType = 0x4E42_464C // "NBFL"
private let floatHotKeyToggleID: UInt32 = 1

@MainActor private var floatHotKeyHandlerInstalled = false
@MainActor private weak var floatHotKeyTarget: FloatingPanelController?

/// Non-activating borderless floating panel that stays above native macOS fullscreen
/// Spaces (`.canJoinAllSpaces` + `.fullScreenAuxiliary`) without kicking the user out.
final class FloatingNSPanel: NSPanel {
    var allowsKeyFocus = false

    override var canBecomeKey: Bool { allowsKeyFocus }
    override var canBecomeMain: Bool { false }

    init() {
        super.init(
            contentRect: NSRect(x: 0, y: 0, width: 64, height: 64),
            styleMask: [.borderless, .nonactivatingPanel, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        isFloatingPanel = true
        level = .floating
        hidesOnDeactivate = false
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        isOpaque = false
        backgroundColor = .clear
        hasShadow = false
        isMovable = false
        becomesKeyOnlyIfNeeded = true
        titleVisibility = .hidden
        titlebarAppearsTransparent = true
        animationBehavior = .utilityWindow
        minSize = NSSize(width: 56, height: 56)
    }
}

/// Manages the single macOS floating orb / status bar / compact conversation panel,
/// matching the Windows Electron floating window workflow (edge snap, hover strip,
/// resize, Option+Q toggle, and shrinking/restoring the main window).
@MainActor @Observable
final class FloatingPanelController {
    static let shared = FloatingPanelController()

    enum PanelKind: Equatable { case compact, list, chat }
    enum Mode: Equatable { case orb, bar, list, chat }
    enum ResizeEdge: CaseIterable, Hashable { case nw, ne, sw, se }

    private enum Keys {
        static let anchorX = "nexbot.macFloat.anchorX"
        static let anchorY = "nexbot.macFloat.anchorY"
        static let chatWidth = "nexbot.macFloat.chatWidth"
        static let chatHeight = "nexbot.macFloat.chatHeight"
        static let permanent = "nexbot.macFloat.permanent"
    }

    static let outerPad: CGFloat = 10
    static let orbSize: CGFloat = 54
    static let barHeight: CGFloat = 48
    static let snapThreshold: CGFloat = 28
    static let peekWidth: CGFloat = 18
    static let minChatSize = NSSize(width: 344, height: 390)
    static let defaultChatSize = NSSize(width: 408, height: 520)
    static let wideChatSize = NSSize(width: 620, height: 680)
    static let listSize = NSSize(width: 348, height: 472)

    private(set) weak var workspace: WorkspaceStore?
    private(set) weak var agents: CliAgentsModel?
    private(set) weak var ui: UIState?
    @ObservationIgnored private var openMainAction: (@MainActor () -> Void)?

    private(set) var isOpen = false
    private(set) var panelKind: PanelKind = .compact
    private(set) var hoveringDock = false
    private(set) var permanentBar: Bool
    var selectedKey: CliSessionKey?
    private(set) var pinned = true
    private(set) var wide = false
    private(set) var dockOnRight = true
    private(set) var edgeDocked = true
    private(set) var tucked = false
    private(set) var isDragging = false
    private(set) var hasToggleHotKey = false
    var hasAlert = false {
        didSet {
            if hasAlert != oldValue { refreshTuck() }
        }
    }
    var barWidth: CGFloat = 216 {
        didSet {
            if abs(barWidth - oldValue) >= 2 && mode == .bar && isOpen {
                applyFrame(makeKey: false)
            }
        }
    }

    var mode: Mode {
        switch panelKind {
        case .compact: (permanentBar || hoveringDock) ? .bar : .orb
        case .list: .list
        case .chat: .chat
        }
    }

    var isAttached: Bool { workspace != nil && agents != nil }

    @ObservationIgnored private var panel: FloatingNSPanel?
    @ObservationIgnored private var anchor: NSPoint?
    @ObservationIgnored private var chatSize: NSSize
    @ObservationIgnored private var hoverTask: Task<Void, Never>?
    @ObservationIgnored private var tuckTask: Task<Void, Never>?
    @ObservationIgnored private var hotKeyRef: EventHotKeyRef?
    @ObservationIgnored private var screenObserver: NSObjectProtocol?
    @ObservationIgnored private var windowObservers: [NSObjectProtocol] = []
    @ObservationIgnored private var dragState: DragState?
    @ObservationIgnored private var lastDragMoved = false
    @ObservationIgnored private var pointerInsideDock = false
    @ObservationIgnored private var wasTuckedOnDown = false

    private var canTuck: Bool {
        isOpen && mode == .orb && edgeDocked && !permanentBar && !hasAlert && !pointerInsideDock && !isDragging
    }

    private struct DragState {
        let edge: ResizeEdge?
        let startMouse: NSPoint
        let startBody: NSRect
        var moved: Bool
    }

    private init() {
        let defaults = UserDefaults.standard
        permanentBar = defaults.bool(forKey: Keys.permanent)
        if defaults.object(forKey: Keys.anchorX) != nil && defaults.object(forKey: Keys.anchorY) != nil {
            anchor = NSPoint(x: defaults.double(forKey: Keys.anchorX), y: defaults.double(forKey: Keys.anchorY))
        }
        let savedW = defaults.double(forKey: Keys.chatWidth)
        let savedH = defaults.double(forKey: Keys.chatHeight)
        if savedW >= Self.minChatSize.width && savedH >= Self.minChatSize.height {
            chatSize = NSSize(width: savedW, height: savedH)
        } else {
            chatSize = Self.defaultChatSize
        }
    }

    // MARK: Lifecycle

    func attach(
        workspace: WorkspaceStore,
        agents: CliAgentsModel,
        ui: UIState,
        openMain: @escaping @MainActor () -> Void
    ) {
        self.workspace = workspace
        self.agents = agents
        self.ui = ui
        self.openMainAction = openMain
        if selectedKey == nil {
            selectedKey = agents.selectedKey
        }
        if let panel, isOpen {
            panel.contentView = NSHostingView(rootView: FloatingAgentView(controller: self))
        }
    }

    func detachIfMatching(_ workspace: WorkspaceStore) {
        guard self.workspace === workspace else { return }
        close()
        self.workspace = nil
        self.agents = nil
        self.ui = nil
        self.openMainAction = nil
    }

    func rekey(from oldKey: CliSessionKey, to newKey: CliSessionKey) {
        if selectedKey == oldKey { selectedKey = newKey }
    }

    /// Opens the floating panel. When `key` is provided it expands directly to chat;
    /// when `key` is nil (e.g. menu bar "显示悬浮球") it opens as the compact orb/bar.
    func open(key: CliSessionKey? = nil, hideMain: Bool = false) {
        guard let agents, workspace != nil else { return }
        agents.start()
        if let key {
            selectedKey = key
            panelKind = .chat
            cancelHover()
            hoveringDock = false
        } else if !isOpen {
            if selectedKey == nil { selectedKey = preferredSessionKey() }
            panelKind = .compact
        }
        ensurePanel()
        isOpen = true
        registerHotKey()
        applyFrame(makeKey: panelKind != .compact)
        let mainExpanded = findMainWindow().map { $0.isVisible && ($0.styleMask.contains(.fullScreen) || $0.isZoomed) } ?? false
        if hideMain || mainExpanded {
            hideMainWindow()
        }
    }

    func close() {
        cancelHover()
        cancelTuck()
        hoveringDock = false
        pointerInsideDock = false
        tucked = false
        isDragging = false
        dragState = nil
        unregisterHotKey()
        if let obs = screenObserver {
            NotificationCenter.default.removeObserver(obs)
            screenObserver = nil
        }
        for obs in windowObservers {
            NotificationCenter.default.removeObserver(obs)
        }
        windowObservers.removeAll()
        panel?.orderOut(nil)
        panel = nil
        isOpen = false
    }

    func showMainWindow(closeFloat: Bool) {
        if let openMainAction {
            openMainAction()
        } else if let main = findMainWindow() {
            main.makeKeyAndOrderFront(nil)
            NSApp.activate()
        }
        if closeFloat {
            close()
        }
    }

    func returnToMain() {
        if let key = selectedKey, let agents, let ui {
            ui.page = .agents
            ui.agentTimeline = false
            ui.agentBoard = false
            ui.agentComposing = nil
            agents.select(key)
        }
        showMainWindow(closeFloat: true)
    }

    func openAssistantInMain(_ botID: String) {
        if let ui, let workspace {
            ui.closeTopic(botID: botID)
            ui.page = .conversation
            workspace.showLatest(botID: botID)
            workspace.select(botID)
        }
        showMainWindow(closeFloat: true)
    }

    private func findMainWindow() -> NSWindow? {
        NSApp.windows.first { win in
            win !== panel && (win.identifier?.rawValue.contains("main") == true || win.canBecomeMain)
        }
    }

    private func hideMainWindow() {
        guard let main = findMainWindow() else { return }
        main.orderOut(nil)
    }

    // MARK: Mode & Controls

    func openChat(_ key: CliSessionKey? = nil) {
        cancelHover()
        cancelTuck()
        hoveringDock = false
        pointerInsideDock = false
        tucked = false
        let target = key ?? preferredSessionKey()
        if let target {
            selectedKey = target
            panelKind = .chat
        } else {
            panelKind = .list
        }
        if isOpen { applyFrame(makeKey: true) }
    }

    func showList() {
        cancelHover()
        cancelTuck()
        hoveringDock = false
        pointerInsideDock = false
        tucked = false
        panelKind = .list
        if isOpen { applyFrame(makeKey: true) }
    }

    func collapse() {
        cancelHover()
        cancelTuck()
        hoveringDock = false
        pointerInsideDock = false
        tucked = false
        panelKind = .compact
        if isOpen { applyFrame(makeKey: false) }
    }

    func togglePinned() {
        pinned.toggle()
        panel?.level = pinned ? .floating : .normal
    }

    func toggleWide() {
        wide.toggle()
        if isOpen && panelKind == .chat { applyFrame(makeKey: true) }
    }

    func togglePermanentBar() {
        permanentBar.toggle()
        UserDefaults.standard.set(permanentBar, forKey: Keys.permanent)
        cancelHover()
        hoveringDock = false
        if isOpen && panelKind == .compact { applyFrame(makeKey: false) }
    }

    func toggleFromHotKey() {
        guard isAttached else { return }
        if !isOpen {
            open(key: preferredSessionKey(), hideMain: false)
            if selectedKey == nil { showList() }
            return
        }
        if panelKind == .compact {
            openChat()
        } else if panel?.isKeyWindow == false && panelKind == .chat {
            panel?.makeKeyAndOrderFront(nil)
        } else {
            collapse()
        }
    }

    func handleEscape() {
        guard isOpen else { return }
        if panelKind == .list, let key = selectedKey, activeSession(for: key) != nil {
            openChat(key)
        } else if panelKind != .compact {
            collapse()
        }
    }

    func revealFromEdge() {
        cancelTuck()
        tucked = false
    }

    func setDockHover(_ inside: Bool) {
        cancelHover()
        pointerInsideDock = inside
        if inside {
            cancelTuck()
            tucked = false
        }
        guard panelKind == .compact, !permanentBar, dragState == nil else {
            refreshTuck()
            return
        }
        let delayMs: UInt64 = inside ? 320 : 140
        hoverTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: delayMs * 1_000_000)
            guard !Task.isCancelled, let self, self.panelKind == .compact, !self.permanentBar, self.dragState == nil else { return }
            if self.hoveringDock != inside {
                self.hoveringDock = inside
                self.applyFrame(makeKey: false)
            } else if !inside {
                self.refreshTuck()
            }
        }
    }

    private func cancelHover() {
        hoverTask?.cancel()
        hoverTask = nil
    }

    private func cancelTuck() {
        tuckTask?.cancel()
        tuckTask = nil
    }

    private func refreshTuck() {
        cancelTuck()
        guard canTuck else {
            if tucked { tucked = false }
            return
        }
        tuckTask = Task { @MainActor [weak self] in
            try? await Task.sleep(nanoseconds: 850_000_000)
            guard !Task.isCancelled, let self, self.canTuck else { return }
            self.tucked = true
        }
    }

    // MARK: Drag & Resize (global screen coordinates)

    func beginDragIfNeeded(edge: ResizeEdge? = nil) {
        if dragState == nil { beginDrag(edge: edge) }
    }

    func beginDrag(edge: ResizeEdge? = nil) {
        guard let panel else { return }
        cancelHover()
        cancelTuck()
        wasTuckedOnDown = tucked
        tucked = false
        let body = bodyRect(for: panel.frame)
        dragState = DragState(edge: edge, startMouse: NSEvent.mouseLocation, startBody: body, moved: false)
        lastDragMoved = false
    }

    func updateDrag() {
        guard var drag = dragState, let panel else { return }
        let mouse = NSEvent.mouseLocation
        let dx = mouse.x - drag.startMouse.x
        let dy = mouse.y - drag.startMouse.y
        if !drag.moved && hypot(dx, dy) < 4 { return }
        if !drag.moved {
            isDragging = true
            edgeDocked = false
        }
        drag.moved = true
        lastDragMoved = true
        dragState = drag

        let area = screenFrame(containing: drag.startBody.center)
        var body = drag.startBody
        if let edge = drag.edge {
            let minW = Self.minChatSize.width
            let minH = Self.minChatSize.height
            let maxW = max(minW, area.width - 24)
            let maxH = max(minH, area.height - 24)
            switch edge {
            case .se:
                let w = clamp(body.width + dx, minW, maxW)
                let h = clamp(body.height - dy, minH, maxH)
                body.origin.y += (body.height - h)
                body.size = NSSize(width: w, height: h)
            case .sw:
                let w = clamp(body.width - dx, minW, maxW)
                let h = clamp(body.height - dy, minH, maxH)
                body.origin.x += (body.width - w)
                body.origin.y += (body.height - h)
                body.size = NSSize(width: w, height: h)
            case .ne:
                let w = clamp(body.width + dx, minW, maxW)
                let h = clamp(body.height + dy, minH, maxH)
                body.size = NSSize(width: w, height: h)
            case .nw:
                let w = clamp(body.width - dx, minW, maxW)
                let h = clamp(body.height + dy, minH, maxH)
                body.origin.x += (body.width - w)
                body.size = NSSize(width: w, height: h)
            }
            chatSize = body.size
        } else {
            body.origin.x = clamp(body.origin.x + dx, area.minX + 6, area.maxX - body.width - 6)
            body.origin.y = clamp(body.origin.y + dy, area.minY + 6, area.maxY - body.height - 6)
        }
        panel.setFrame(body.insetBy(dx: -Self.outerPad, dy: -Self.outerPad), display: true)
    }

    func endDrag() {
        guard let drag = dragState, let panel else { return }
        dragState = nil
        isDragging = false
        guard drag.moved else {
            refreshTuck()
            return
        }
        let body = bodyRect(for: panel.frame)
        let area = screenFrame(containing: body.center)
        if drag.edge != nil {
            let res = anchorFor(body: body, in: area, snap: false)
            anchor = res.point
            edgeDocked = res.edge
            savePrefs()
            return
        }
        let res = anchorFor(body: body, in: area, snap: panelKind == .compact)
        anchor = res.point
        edgeDocked = res.edge
        dockOnRight = res.point.x >= area.midX
        savePrefs()
        if res.edge {
            applyFrame(makeKey: false)
        } else {
            refreshTuck()
        }
    }

    func consumeDragMoved() -> Bool {
        let was = lastDragMoved
        lastDragMoved = false
        return was
    }

    func consumeRevealClick() -> Bool {
        let was = wasTuckedOnDown
        wasTuckedOnDown = false
        return was
    }

    // MARK: Frame & Persistence

    private func ensurePanel() {
        if let panel {
            panel.level = pinned ? .floating : .normal
            return
        }
        let win = FloatingNSPanel()
        win.level = pinned ? .floating : .normal
        let host = NSHostingView(rootView: FloatingAgentView(controller: self))
        host.wantsLayer = true
        host.layer?.backgroundColor = NSColor.clear.cgColor
        win.contentView = host
        panel = win
        screenObserver = NotificationCenter.default.addObserver(
            forName: NSApplication.didChangeScreenParametersNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                guard let self, self.isOpen else { return }
                self.applyFrame(makeKey: false)
            }
        }
        let closeNames: [Notification.Name] = [
            NSWindow.willEnterFullScreenNotification,
            NSWindow.didDeminiaturizeNotification,
            NSWindow.didBecomeKeyNotification,
        ]
        windowObservers = closeNames.map { name in
            NotificationCenter.default.addObserver(forName: name, object: nil, queue: .main) { [weak self] note in
                let window = note.object as? NSWindow
                MainActor.assumeIsolated {
                    guard let self, self.isOpen, let window, window !== self.panel else { return }
                    let isMain = window.identifier?.rawValue.contains("main") == true || window.canBecomeMain
                    guard isMain else { return }
                    if name == NSWindow.didBecomeKeyNotification
                        && !window.styleMask.contains(.fullScreen)
                        && !window.isZoomed {
                        return
                    }
                    self.close()
                }
            }
        }
    }

    private func bodyRect(for panelFrame: NSRect) -> NSRect {
        let flushRight = mode == .orb && edgeDocked && dockOnRight && !isDragging
        let flushLeft = mode == .orb && edgeDocked && !dockOnRight && !isDragging
        let leftPad: CGFloat = flushLeft ? 0 : Self.outerPad
        let rightPad: CGFloat = flushRight ? 0 : Self.outerPad
        return NSRect(
            x: panelFrame.origin.x + leftPad,
            y: panelFrame.origin.y + Self.outerPad,
            width: max(Self.orbSize, panelFrame.width - leftPad - rightPad),
            height: max(Self.orbSize, panelFrame.height - Self.outerPad * 2)
        )
    }

    private func applyFrame(makeKey: Bool) {
        guard let panel else { return }
        let area = defaultScreenFrame()
        if anchor == nil {
            anchor = NSPoint(x: area.maxX - Self.orbSize / 2, y: area.minY + area.height * 0.28)
            edgeDocked = true
        }
        let pt = anchor!
        let targetArea = screenFrame(containing: pt)
        let right = pt.x >= targetArea.midX
        if dockOnRight != right { dockOnRight = right }
        let nearLeft = abs((pt.x - Self.orbSize / 2) - targetArea.minX) <= Self.snapThreshold
        let nearRight = abs(targetArea.maxX - (pt.x + Self.orbSize / 2)) <= Self.snapThreshold
        edgeDocked = nearLeft || nearRight

        let chatBase = wide ? Self.wideChatSize : chatSize
        let size: NSSize = switch mode {
        case .orb: NSSize(width: Self.orbSize, height: Self.orbSize)
        case .bar: NSSize(width: clamp(barWidth, 168, 336), height: Self.barHeight)
        case .list: NSSize(width: min(Self.listSize.width, targetArea.width - 24), height: min(Self.listSize.height, targetArea.height - 24))
        case .chat:
            NSSize(width: clamp(chatBase.width, Self.minChatSize.width, max(Self.minChatSize.width, targetArea.width - 24)),
                   height: clamp(chatBase.height, Self.minChatSize.height, max(Self.minChatSize.height, targetArea.height - 24)))
        }

        let isFlushOrb = mode == .orb && edgeDocked && !isDragging
        let margin: CGFloat = isFlushOrb ? 0 : 10
        var originX = right ? (pt.x + Self.orbSize / 2 - size.width) : (pt.x - Self.orbSize / 2)
        var originY = pt.y - size.height / 2
        if isFlushOrb {
            originX = right ? (targetArea.maxX - size.width) : targetArea.minX
        } else if mode == .bar && edgeDocked {
            originX = right ? (targetArea.maxX - 10 - size.width) : (targetArea.minX + 10)
        }
        originX = clamp(originX, targetArea.minX + margin, targetArea.maxX - size.width - margin)
        originY = clamp(originY, targetArea.minY + 10, targetArea.maxY - size.height - 10)

        let body = NSRect(x: round(originX), y: round(originY), width: round(size.width), height: round(size.height))
        let leftPad: CGFloat = (isFlushOrb && !right) ? 0 : Self.outerPad
        let rightPad: CGFloat = (isFlushOrb && right) ? 0 : Self.outerPad
        let frame = NSRect(
            x: body.origin.x - leftPad,
            y: body.origin.y - Self.outerPad,
            width: body.width + leftPad + rightPad,
            height: body.height + Self.outerPad * 2
        )

        let allowKey = mode == .chat || mode == .list
        panel.allowsKeyFocus = allowKey
        panel.setFrame(frame, display: true)
        if allowKey && makeKey {
            panel.makeKeyAndOrderFront(nil)
        } else {
            panel.orderFrontRegardless()
        }
        refreshTuck()
    }

    private func anchorFor(body: NSRect, in area: NSRect, snap: Bool) -> (point: NSPoint, edge: Bool) {
        let right = body.midX >= area.midX
        let snapLeft = snap && (body.minX - area.minX <= Self.snapThreshold)
        let snapRight = snap && (area.maxX - body.maxX <= Self.snapThreshold)
        let x: CGFloat
        if snapLeft {
            x = area.minX + Self.orbSize / 2
        } else if snapRight {
            x = area.maxX - Self.orbSize / 2
        } else {
            let rawX = right ? body.maxX - Self.orbSize / 2 : body.minX + Self.orbSize / 2
            x = clamp(rawX, area.minX + Self.orbSize / 2, area.maxX - Self.orbSize / 2)
        }
        let y = clamp(body.midY, area.minY + 10 + Self.orbSize / 2, area.maxY - 10 - Self.orbSize / 2)
        return (NSPoint(x: x, y: y), snapLeft || snapRight)
    }

    private func defaultScreenFrame() -> NSRect {
        if let main = findMainWindow(), let screen = main.screen {
            return screen.visibleFrame
        }
        return NSScreen.main?.visibleFrame ?? NSScreen.screens.first?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
    }

    private func screenFrame(containing point: NSPoint) -> NSRect {
        if let match = NSScreen.screens.first(where: { $0.frame.contains(point) }) {
            return match.visibleFrame
        }
        return defaultScreenFrame()
    }

    private func savePrefs() {
        let defaults = UserDefaults.standard
        if let anchor {
            defaults.set(Double(anchor.x), forKey: Keys.anchorX)
            defaults.set(Double(anchor.y), forKey: Keys.anchorY)
        }
        defaults.set(Double(chatSize.width), forKey: Keys.chatWidth)
        defaults.set(Double(chatSize.height), forKey: Keys.chatHeight)
        defaults.set(permanentBar, forKey: Keys.permanent)
    }

    // MARK: Global HotKey (Option+Q)

    private func registerHotKey() {
        guard hotKeyRef == nil else { return }
        floatHotKeyTarget = self
        if !floatHotKeyHandlerInstalled {
            var eventType = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
            let status = InstallEventHandler(
                GetApplicationEventTarget(),
                { _, event, _ -> OSStatus in
                    var id = EventHotKeyID()
                    let err = GetEventParameter(
                        event,
                        EventParamName(kEventParamDirectObject),
                        EventParamType(typeEventHotKeyID),
                        nil,
                        MemoryLayout<EventHotKeyID>.size,
                        nil,
                        &id
                    )
                    if err == noErr && id.signature == floatHotKeySignature && id.id == floatHotKeyToggleID {
                        DispatchQueue.main.async {
                            MainActor.assumeIsolated { floatHotKeyTarget?.toggleFromHotKey() }
                        }
                    }
                    return noErr
                },
                1,
                &eventType,
                nil,
                nil
            )
            if status == noErr { floatHotKeyHandlerInstalled = true }
        }
        guard floatHotKeyHandlerInstalled else { return }
        let hotKeyID = EventHotKeyID(signature: floatHotKeySignature, id: floatHotKeyToggleID)
        var ref: EventHotKeyRef?
        let status = RegisterEventHotKey(UInt32(kVK_ANSI_Q), UInt32(optionKey), hotKeyID, GetApplicationEventTarget(), 0, &ref)
        if status == noErr {
            hotKeyRef = ref
            hasToggleHotKey = true
        }
    }

    private func unregisterHotKey() {
        if let ref = hotKeyRef {
            UnregisterEventHotKey(ref)
            hotKeyRef = nil
        }
        hasToggleHotKey = false
    }

    // MARK: Session Helpers

    func visibleSessions() -> [CliSession] {
        guard let agents else { return [] }
        return agents.sessions
            .filter { !$0.hidden && !agents.isDeleted($0) && !agents.isArchived($0) }
            .sorted { $0.lastActivityAt > $1.lastActivityAt }
    }

    func activeSession(for key: CliSessionKey?) -> CliSession? {
        guard let key, let agents else { return nil }
        return agents.sessions.first { $0.key == key && !agents.isDeleted($0) }
    }

    func preferredSessionKey() -> CliSessionKey? {
        let rows = visibleSessions()
        if let waiting = rows.first(where: { CliSessions.tone($0) == .waiting }) { return waiting.key }
        if let key = selectedKey, activeSession(for: key) != nil { return key }
        if let running = rows.first(where: { CliSessions.tone($0) == .running }) { return running.key }
        return rows.first?.key
    }
}

private func clamp(_ value: CGFloat, _ low: CGFloat, _ high: CGFloat) -> CGFloat {
    guard low <= high else { return low }
    return min(max(value, low), high)
}

private extension NSRect {
    var center: NSPoint { NSPoint(x: midX, y: midY) }
}
