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
    var onKeyChange: ((Bool) -> Void)?

    override func becomeKey() {
        super.becomeKey()
        onKeyChange?(true)
    }

    override func resignKey() {
        super.resignKey()
        onKeyChange?(false)
    }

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

/// The orb and conversation share one anchor. A separate nonactivating panel
/// gives the hover card its own hit area without blocking the desktop around it.
@MainActor @Observable
final class FloatingPanelController {
    static let shared = FloatingPanelController()

    enum PanelKind: Equatable { case compact, list, chat }
    enum Mode: Equatable { case orb, list, chat }
    enum ResizeEdge: CaseIterable, Hashable { case nw, ne, sw, se }

    private enum Keys {
        static let anchorX = "nexbot.macFloat.anchorX"
        static let anchorY = "nexbot.macFloat.anchorY"
        static let chatWidth = "nexbot.macFloat.chatWidth"
        static let chatHeight = "nexbot.macFloat.chatHeight"
    }

    static let outerPad: CGFloat = 10
    static let orbSize: CGFloat = 54
    static let snapThreshold: CGFloat = 28
    static let minChatSize = NSSize(width: 344, height: 390)
    static let defaultChatSize = NSSize(width: 408, height: 520)
    static let wideChatSize = NSSize(width: 620, height: 680)
    static let listSize = NSSize(width: 348, height: 472)

    private(set) weak var workspace: WorkspaceStore?
    // The main SwiftUI scene may be torn down when its red close button is used.
    // Keep its directory alive until the workspace detaches or is replaced.
    private(set) var agents: CliAgentsModel?
    private(set) var panelIsKey = false
    private(set) weak var ui: UIState?
    @ObservationIgnored private var openMainAction: (@MainActor () -> Void)?

    private(set) var isOpen = false
    private(set) var panelKind: PanelKind = .compact
    let preferences = FloatingPreferences.shared
    let usage = FloatingUsage()
    var selectedKey: CliSessionKey?
    private(set) var pinned = true
    private(set) var wide = false
    private(set) var dockOnRight = true
    private(set) var edgeDocked = true
    private(set) var isDragging = false
    private(set) var hasToggleHotKey = false

    var mode: Mode {
        switch panelKind {
        case .compact: .orb
        case .list: .list
        case .chat: .chat
        }
    }

    var isAttached: Bool { workspace != nil && agents != nil }

    @ObservationIgnored private var panel: FloatingNSPanel?
    @ObservationIgnored private var anchor: NSPoint?
    @ObservationIgnored private var chatSize: NSSize
    @ObservationIgnored private var hoverTask: Task<Void, Never>?
    @ObservationIgnored private var hoverPanel: FloatingNSPanel?
    @ObservationIgnored private weak var mainWindow: NSWindow?
    @ObservationIgnored private var mainHidden = false
    @ObservationIgnored private var overOrb = false
    @ObservationIgnored private var overCard = false
    @ObservationIgnored private var workspaceWatch = 0
    @ObservationIgnored private var activeScope: String?
    @ObservationIgnored private var hotKeyRef: EventHotKeyRef?
    @ObservationIgnored private var screenObserver: NSObjectProtocol?
    @ObservationIgnored private var windowObservers: [NSObjectProtocol] = []
    @ObservationIgnored private var dragState: DragState?
    @ObservationIgnored private var lastDragMoved = false

    private struct DragState {
        let edge: ResizeEdge?
        let startMouse: NSPoint
        let startBody: NSRect
        var moved: Bool
    }

    private init() {
        let defaults = UserDefaults.standard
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
        model: AppModel,
        workspace: WorkspaceStore,
        agents: CliAgentsModel,
        ui: UIState,
        openMain: @escaping @MainActor () -> Void
    ) {
        if let previous = self.workspace, previous !== workspace { detachIfMatching(previous) }
        if self.workspace !== workspace || self.agents !== agents { activeScope = workspace.agentWorkspaceScope }
        self.workspace = workspace
        self.agents = agents
        self.ui = ui
        self.openMainAction = openMain
        if selectedKey == nil { selectedKey = agents.selectedKey }
        workspaceWatch += 1
        observeWorkspace(model, workspace, watch: workspaceWatch)
    }

    func detachIfMatching(_ workspace: WorkspaceStore) {
        guard self.workspace === workspace else { return }
        workspaceWatch += 1
        close()
        selectedKey = nil
        activeScope = nil
        agents?.stop()
        self.workspace = nil
        self.agents = nil
        self.ui = nil
        self.openMainAction = nil
    }

    /// The main scene can disappear while the menu, settings and panel are still
    /// alive. Keep the observer tied to the authenticated workspace, not a view.
    private func observeWorkspace(_ model: AppModel, _ workspace: WorkspaceStore, watch: Int) {
        guard watch == workspaceWatch else { return }
        let (attached, scope) = withObservationTracking {
            (model.workspace === workspace && model.credential != nil, workspace.agentWorkspaceScope)
        } onChange: { [weak self, weak workspace, weak model] in
            Task { @MainActor in
                guard let self, let workspace, let model else { return }
                self.observeWorkspace(model, workspace, watch: watch)
            }
        }
        guard attached else { detachIfMatching(workspace); return }
        guard activeScope != scope else { return }
        activeScope = scope
        close()
        selectedKey = nil
        agents?.invalidateCachedTranscripts(waitForScope: scope == nil)
        if mainHidden || mainWindow?.isMiniaturized == true { showWhenHidden() }
    }

    func rekey(from oldKey: CliSessionKey, to newKey: CliSessionKey) {
        if selectedKey == oldKey { selectedKey = newKey }
    }

    /// Opens the floating panel. When `key` is provided it expands directly to chat;
    /// when `key` is nil (e.g. menu bar "显示悬浮球") it opens as the compact orb.
    func open(key: CliSessionKey? = nil, hideMain: Bool = false) {
        guard let agents, workspace != nil else { return }
        agents.start()
        if let key {
            selectedKey = key
            panelKind = .chat
            dismissHover()
        } else if !isOpen {
            if selectedKey == nil { selectedKey = preferredSessionKey() }
            panelKind = .compact
        }
        ensurePanel()
        isOpen = true
        registerHotKey()
        applyFrame(makeKey: panelKind != .compact)
        let mainExpanded = mainWindow.map {
            !$0.isMiniaturized && $0.isVisible && ($0.styleMask.contains(.fullScreen) || $0.isZoomed)
        } ?? false
        if hideMain || mainExpanded {
            hideMainWindow()
        }
    }

    func close() {
        dismissHover()
        isDragging = false
        dragState = nil
        unregisterHotKey()
        if let obs = screenObserver {
            NotificationCenter.default.removeObserver(obs)
            screenObserver = nil
        }
        usage.clear()
        panelIsKey = false
        panel?.orderOut(nil)
        panel = nil
        isOpen = false
    }

    func showMainWindow(closeFloat: Bool) {
        if let openMainAction {
            openMainAction()
        } else if let main = mainWindow {
            main.makeKeyAndOrderFront(nil)
            NSApp.activate()
        }
        if closeFloat {
            close()
        }
    }

    func returnToMain() {
        if panelKind == .chat, let key = selectedKey, activeSession(for: key) != nil, let agents, let ui {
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

    func watchMainWindow(_ window: NSWindow) {
        guard mainWindow !== window else { return }
        mainWindow = window
        mainHidden = window.isMiniaturized || !window.isVisible
        if !mainHidden && isOpen { close() }
        for observer in windowObservers { NotificationCenter.default.removeObserver(observer) }
        let names: [Notification.Name] = [
            NSWindow.didMiniaturizeNotification, NSWindow.willCloseNotification,
            NSWindow.didDeminiaturizeNotification, NSWindow.didBecomeKeyNotification,
            NSWindow.willEnterFullScreenNotification
        ]
        windowObservers = names.map { name in
            NotificationCenter.default.addObserver(forName: name, object: window, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self else { return }
                    if name == NSWindow.didMiniaturizeNotification || name == NSWindow.willCloseNotification {
                        self.mainHidden = true
                        self.showWhenHidden()
                    } else if name != NSWindow.didBecomeKeyNotification || self.mainHidden {
                        // Returning focus after a menu action on a visible main window
                        // must not dismiss a manually opened orb.
                        self.mainHidden = false
                        if self.isOpen { self.close() }
                    }
                }
            }
        }
    }

    private func showWhenHidden() {
        guard !isOpen, preferences.enabled, workspace?.agentWorkspaceScope != nil, !LaunchOptions.current.backgroundUpgrade,
              !TerminationCoordinator.shared.hideMenuBarForQuit else { return }
        open()
    }

    func setEnabled(_ enabled: Bool, showNow: Bool = false) {
        preferences.enabled = enabled
        if !enabled { close() }
        else if showNow || mainWindow == nil || mainWindow?.isMiniaturized == true || mainWindow?.isVisible == false {
            showWhenHidden()
        }
    }

    func resetPosition() {
        anchor = nil
        UserDefaults.standard.removeObject(forKey: Keys.anchorX)
        UserDefaults.standard.removeObject(forKey: Keys.anchorY)
        dismissHover()
        if isOpen { applyFrame(makeKey: false) }
    }

    private func hideMainWindow() {
        guard let main = mainWindow else { return }
        mainHidden = true
        main.orderOut(nil)
    }

    // MARK: Mode & Controls

    func openChat(_ key: CliSessionKey? = nil) {
        dismissHover()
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
        dismissHover()
        panelKind = .list
        if isOpen { applyFrame(makeKey: true) }
    }

    func collapse() {
        dismissHover()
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
        if isOpen { collapse() }
    }

    func setDockHover(_ inside: Bool, card: Bool = false) {
        guard isOpen, panelKind == .compact, dragState == nil else { return }
        if card { overCard = inside } else { overOrb = inside }
        hoverTask?.cancel()
        let show = overOrb || overCard
        guard show != (hoverPanel != nil) else { return }
        hoverTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: .milliseconds(show ? 320 : 150))
            guard !Task.isCancelled, let self, self.isOpen, self.panelKind == .compact, self.dragState == nil else { return }
            if show {
                self.presentHover()
            } else {
                // AppKit can deliver the old panel's exit after the new panel's enter,
                // or synthesize an exit when the card changes height under the cursor.
                while let panel = self.panel, let card = self.hoverPanel {
                    let point = NSEvent.mouseLocation
                    if !self.bodyRect(for: panel.frame).contains(point) && !card.frame.contains(point) {
                        self.dismissHover()
                        return
                    }
                    try? await Task.sleep(for: .milliseconds(150))
                    if Task.isCancelled { return }
                }
            }
        }
    }

    private func presentHover() {
        guard let panel, hoverPanel == nil else { return }
        let child = FloatingNSPanel()
        child.level = panel.level
        child.minSize = .zero
        let host = NSHostingView(rootView: FloatingHoverCard(controller: self))
        host.sizingOptions = []
        child.contentView = host
        hoverPanel = child
        resizeHover(height: host.fittingSize.height)
        panel.addChildWindow(child, ordered: .above)
        child.orderFrontRegardless()
    }

    func resizeHover(height: CGFloat) {
        guard let panel, let hoverPanel else { return }
        let orb = bodyRect(for: panel.frame)
        let frame = Self.hoverFrame(orb: orb, area: screenFrame(containing: orb.center), height: height)
        if hoverPanel.frame != frame { hoverPanel.setFrame(frame, display: true) }
    }

    static func hoverFrame(orb: NSRect, area: NSRect, height: CGFloat) -> NSRect {
        let width = min(292, area.width)
        let h = min(area.height, max(56, ceil(height)))
        let x = orb.midX >= area.midX ? orb.minX - width - 4 : orb.maxX + 4
        return NSRect(x: clamp(x, area.minX, area.maxX - width),
                      y: clamp(round(orb.midY - h / 2), area.minY, area.maxY - h), width: width, height: h)
    }

    private func dismissHover() {
        hoverTask?.cancel()
        hoverTask = nil
        overOrb = false
        overCard = false
        if let child = hoverPanel {
            hoverPanel = nil
            panel?.removeChildWindow(child)
            child.orderOut(nil)
        }
    }

    // MARK: Drag & Resize (global screen coordinates)

    func beginDragIfNeeded(edge: ResizeEdge? = nil) {
        if dragState == nil { beginDrag(edge: edge) }
    }

    func beginDrag(edge: ResizeEdge? = nil) {
        guard let panel else { return }
        dismissHover()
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

        let area = screenFrame(containing: drag.edge == nil ? mouse : drag.startBody.center)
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
        guard drag.moved else { return }
        let body = bodyRect(for: panel.frame)
        let area = screenFrame(containing: body.center)
        if drag.edge != nil {
            let res = anchorFor(body: body, in: area, snap: false)
            anchor = res.point
            edgeDocked = res.edge
            savePrefs()
            return
        }
        let res = anchorFor(body: body, in: area, snap: preferences.snap && panelKind == .compact)
        anchor = res.point
        edgeDocked = res.edge
        dockOnRight = res.point.x >= area.midX
        savePrefs()
        if panelKind == .compact { applyFrame(makeKey: false) }
    }

    func consumeDragMoved() -> Bool {
        let was = lastDragMoved
        lastDragMoved = false
        return was
    }

    // MARK: Frame & Persistence

    private func ensurePanel() {
        if let panel {
            panel.level = pinned ? .floating : .normal
            return
        }
        let win = FloatingNSPanel()
        win.onKeyChange = { [weak self] focused in self?.panelIsKey = focused }
        win.level = pinned ? .floating : .normal
        let host = NSHostingView(rootView: FloatingAgentView(controller: self))
        host.sizingOptions = []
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
                self.dismissHover()
                self.applyFrame(makeKey: false)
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
        edgeDocked = preferences.snap && (nearLeft || nearRight)

        let chatBase = wide ? Self.wideChatSize : chatSize
        let size: NSSize = switch mode {
        case .orb: NSSize(width: Self.orbSize, height: Self.orbSize)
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
        if !allowKey && panel.isKeyWindow {
            panel.orderOut(nil)
            panelIsKey = false
        }
        panel.setFrame(frame, display: true)
        if allowKey && makeKey {
            panel.makeKeyAndOrderFront(nil)
            panelIsKey = panel.isKeyWindow
        } else {
            panel.orderFrontRegardless()
        }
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
        if let main = mainWindow, let screen = main.screen {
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
            .filter {
                !$0.hidden && !agents.isDeleted($0) && !agents.isArchived($0)
                    && !agents.isSideSession($0) && !agents.isTeamWorker($0)
                    && agents.parentKey(of: $0) == nil && !CliLaunches.isLaunchKey($0.key)
            }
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
