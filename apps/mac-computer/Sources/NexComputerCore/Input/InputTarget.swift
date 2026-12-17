import AppKit
import ApplicationServices

func inputResult(_ via: String, confirmed: Bool = false) -> ToolResult {
    let effect = confirmed ? "confirmed" : "unverifiable"
    return .ok("\(via) \(effect)", structured: ["via": .string(via), "effect": .string(effect)])
}

extension ToolResult {
    /// Adds `structured.pointer` (see `InputTarget.pointer(at:)`) so a live preview can mark where the action landed.
    func pointing(_ pointer: JSONValue?) -> ToolResult {
        guard let pointer, !isError, var fields = structured?.objectValue ?? (structured == nil ? [:] : nil) else { return self }
        fields["pointer"] = pointer
        var result = self
        result.structured = .object(fields)
        return result
    }
}

extension ToolArgs {
    func inputMode() throws -> String {
        let mode = try string("delivery_mode") ?? "background"
        guard mode == "foreground" || mode == "background" else {
            throw ToolError.invalid("delivery_mode must be background or foreground")
        }
        return mode
    }

    func inputInteger(_ name: String, default fallback: Int, minimum: Int = 0, maximum: Int = Int.max) throws -> Int {
        let n = try int(name) ?? fallback
        guard n >= minimum && n <= maximum else { throw ToolError.invalid("\(name) out of range") }
        return n
    }

    /// TargetResolver uses narrowing initializers. Reject out-of-range or conflicting IDs before calling it.
    func checkInputIDs() throws {
        let nested = try object("target")
        for source in [self, nested].compactMap({ $0 }) {
            if let p = try source.int("pid"), pid_t(exactly: p) == nil || p <= 0 {
                throw ToolError.invalid("invalid pid")
            }
            if let w = try source.int("window_id"), CGWindowID(exactly: w) == nil || w <= 0 {
                throw ToolError.invalid("invalid window_id")
            }
        }
        if let d = nested?.raw["display_id"]?.intValue, CGDirectDisplayID(exactly: d) == nil {
            throw ToolError.invalid("invalid display_id")
        }
        let scope = try string("scope")
        let kind = try nested?.string("kind")
        if let scope, let kind, scope != kind {
            throw ToolError.invalid("conflicting scope and target.kind")
        }
        if scope == "desktop" || kind == "desktop" {
            if has("pid") || has("window_id") || nested?.has("pid") == true || nested?.has("window_id") == true {
                throw ToolError.invalid("cannot combine desktop target with pid or window_id")
            }
        }
        if let nested {
            if let topPid = try int("pid"), let nestedPid = try nested.int("pid"), topPid != nestedPid {
                throw ToolError.invalid("conflicting pid between target and top-level arguments")
            }
            if let topWid = try int("window_id"), let nestedWid = try nested.int("window_id"), topWid != nestedWid {
                throw ToolError.invalid("conflicting window_id between target and top-level arguments")
            }
        }
    }
}


/// One validated action. No process, window, element or foreground state is carried across calls.
struct InputTarget {
    let ticket: InputGuard.Ticket
    let window: WindowInfo?
    let app: AXNode?
    let element: AXNode?
    let secureToken: Bool
    let desktop: PixelGeometry?
    let foreground: Bool
    let fromZoom: Bool

    var background: Bool { window != nil && !foreground }
    var via: String { background ? "pid-events" : "hid-events" }

    init(_ args: ToolArgs, allowDesktop: Bool = true) throws {
        ticket = try InputGuard.shared.begin()
        try args.checkInputIDs()
        if let scope = try args.string("scope"), scope != "window" && scope != "desktop" {
            throw ToolError.invalid("scope must be window or desktop")
        }
        let ref = try args.string("element_token").map { try SnapshotStore.shared.resolve(token: $0).1 }
        let target = try TargetResolver.resolve(args, allowDesktop: allowDesktop)
        foreground = try args.inputMode() == "foreground"
        fromZoom = try args.bool("from_zoom") ?? false
        element = ref?.node
        secureToken = ref?.isSecure == true || ref?.role == "AXSecureTextField"

        switch target {
        case let .desktop(displayId):
            guard ref == nil, !fromZoom else { throw ToolError.invalid("desktop requires desktop coordinates") }
            desktop = try SnapshotStore.shared.desktopGeometry(for: displayId, maxAge: 120).geometry
            window = nil
            app = nil
        case let .window(pid, id):
            _ = try Apps.requireRunning(pid: pid)
            window = try WindowList.require(pid: pid, windowId: id)
            app = AXNode.application(pid: pid)
            desktop = nil
        }

        guard AXPermission.trusted else { throw ToolError("permission_denied", "Accessibility permission is required") }
        if (CGSessionCopyCurrentDictionary() as? [String: Any])?["CGSSessionScreenIsLocked"] as? Bool == true {
            throw ToolError("screen_locked", "Unlock the screen before sending input")
        }
        if let element {
            guard element.isAlive else {
                throw ToolError("stale_element", "Element is gone or no longer belongs to this window")
            }
            try requireConfirmedOwnership(of: element)
            guard element.enabled else { throw ToolError("element_disabled", "Element is disabled") }
        }
    }

    enum WindowOwnership: Equatable {
        case owned
        case otherWindow
        case unknown
    }

    struct OwnershipChainNode {
        let windowID: CGWindowID
        let matchesTargetWindow: Bool
        let isApplication: Bool
    }

    static func evaluateOwnership(
        targetPID: pid_t,
        targetWindowID: CGWindowID,
        nodePID: pid_t,
        windowNodeID: CGWindowID?,
        windowNodeMatchesTarget: Bool,
        selfWindowID: CGWindowID,
        selfMatchesTarget: Bool,
        ancestors: [OwnershipChainNode]
    ) -> WindowOwnership {
        guard targetWindowID != 0, nodePID == targetPID else { return .otherWindow }
        if windowNodeMatchesTarget || selfMatchesTarget { return .owned }
        if let windowNodeID, windowNodeID != 0 {
            return windowNodeID == targetWindowID ? .owned : .otherWindow
        }
        if selfWindowID != 0 {
            return selfWindowID == targetWindowID ? .owned : .otherWindow
        }
        for ancestor in ancestors {
            if ancestor.isApplication { break }
            if ancestor.matchesTargetWindow { return .owned }
            if ancestor.windowID != 0 {
                return ancestor.windowID == targetWindowID ? .owned : .otherWindow
            }
        }
        return .unknown
    }

    static func evaluateOwnershipWithWindowMatching(
        targetPID: pid_t,
        targetWindowID: CGWindowID,
        nodePID: pid_t,
        windowNodeID: CGWindowID?,
        windowNodeCandidateIndex: Int?,
        selfWindowID: CGWindowID,
        selfCandidateIndex: Int?,
        ancestorWindowIDs: [(windowID: CGWindowID, candidateIndex: Int?, isApplication: Bool)],
        cgWindows: [WindowInfo],
        axWindowCandidates: [(id: CGWindowID, frame: CGRect?, title: String)]
    ) -> WindowOwnership {
        let indexedCandidates = axWindowCandidates.enumerated().map { idx, c in
            (id: c.id, frame: c.frame, title: c.title, payload: idx)
        }
        let resolvedIndex = ObserveTools.matchAXWindowsByIdOrUniqueFrame(
            windows: cgWindows,
            candidates: indexedCandidates
        )[targetWindowID]
        let winMatches = resolvedIndex != nil && windowNodeCandidateIndex == resolvedIndex
        let selfMatches = resolvedIndex != nil && selfCandidateIndex == resolvedIndex
        let ancestors = ancestorWindowIDs.map { item in
            OwnershipChainNode(
                windowID: item.windowID,
                matchesTargetWindow: resolvedIndex != nil && item.candidateIndex == resolvedIndex,
                isApplication: item.isApplication
            )
        }
        return evaluateOwnership(
            targetPID: targetPID,
            targetWindowID: targetWindowID,
            nodePID: nodePID,
            windowNodeID: windowNodeID,
            windowNodeMatchesTarget: winMatches,
            selfWindowID: selfWindowID,
            selfMatchesTarget: selfMatches,
            ancestors: ancestors
        )
    }

    func ownership(of node: AXNode) -> WindowOwnership {
        guard let window, window.windowId != 0, node.pid == window.pid else { return .otherWindow }
        let winNode = node.windowNode
        let winNodeID = winNode?.windowID
        if let winNodeID, winNodeID != 0 {
            return winNodeID == window.windowId ? .owned : .otherWindow
        }
        let selfID = node.windowID
        if selfID != 0 {
            return selfID == window.windowId ? .owned : .otherWindow
        }
        // Unknown window ID (0): require strict unique AXWindow match via kAXWindow or parent chain.
        let targetAXWindow = WindowList.axWindow(pid: window.pid, windowId: window.windowId, windowInfo: window)
        let winMatches = winNode.flatMap { wn in targetAXWindow.map { CFEqual(wn.element, $0.element) } } ?? false
        let selfMatches = targetAXWindow.map { CFEqual(node.element, $0.element) } ?? false
        if winMatches || selfMatches { return .owned }

        var ancestors: [OwnershipChainNode] = []
        var seen: [AXUIElement] = [node.element]
        var current = node.parent
        for _ in 0..<64 {
            guard let ancestor = current else { break }
            if seen.contains(where: { CFEqual($0, ancestor.element) }) { break }
            seen.append(ancestor.element)
            let isApp = ancestor.role == kAXApplicationRole
            let matches = targetAXWindow.map { CFEqual(ancestor.element, $0.element) } ?? false
            let cid = isApp ? 0 : ancestor.windowID
            ancestors.append(OwnershipChainNode(windowID: cid, matchesTargetWindow: matches, isApplication: isApp))
            if isApp || matches || cid != 0 { break }
            current = ancestor.parent
        }
        return Self.evaluateOwnership(
            targetPID: window.pid,
            targetWindowID: window.windowId,
            nodePID: node.pid,
            windowNodeID: winNodeID,
            windowNodeMatchesTarget: winMatches,
            selfWindowID: selfID,
            selfMatchesTarget: selfMatches,
            ancestors: ancestors
        )
    }

    func requireConfirmedOwnership(
        of node: AXNode,
        unknownMessage: String = "Cannot confirm element belongs to the target window"
    ) throws {
        switch ownership(of: node) {
        case .owned: return
        case .otherWindow:
            throw ToolError("stale_element", "Element is gone or no longer belongs to this window")
        case .unknown:
            throw ToolError("background_unavailable", unknownMessage)
        }
    }

    func owns(_ node: AXNode) -> Bool {
        ownership(of: node) == .owned
    }

    func hit(at point: CGPoint) -> AXNode? {
        guard let hit = app?.element(at: point), owns(hit), hit.frame?.contains(point) == true else { return nil }
        return hit
    }

    static func translated(_ image: PixelGeometry, captured: CGRect?, current: CGRect) throws -> PixelGeometry {
        guard let captured, !captured.isEmpty, !captured.isInfinite, current.size == captured.size,
              captured.minX.isFinite, captured.minY.isFinite, captured.width.isFinite, captured.height.isFinite,
              current.minX.isFinite, current.minY.isFinite, current.width.isFinite, current.height.isFinite,
              !image.frame.isEmpty, image.frame.minX.isFinite, image.frame.minY.isFinite,
              image.frame.width.isFinite, image.frame.height.isFinite, captured.contains(image.frame),
              image.imageSize.width.isFinite, image.imageSize.height.isFinite,
              image.imageSize.width > 0, image.imageSize.height > 0 else {
            throw ToolError("stale_snapshot", "Call get_window_state with a new screenshot and repeat zoom if needed")
        }
        let frame = image.frame.offsetBy(dx: current.minX - captured.minX, dy: current.minY - captured.minY)
        return PixelGeometry(frame: frame, imageSize: image.imageSize)
    }

    func pixel(_ args: ToolArgs, prefix: String = "") throws -> CGPoint {
        let x = try args.requireDouble(prefix + "x")
        let y = try args.requireDouble(prefix + "y")
        let screenshotId: String?
        if args.has("screenshot_id") {
            let raw = try args.requireString("screenshot_id").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !raw.isEmpty else {
                throw ToolError.invalid("screenshot_id must be a non-empty string; re-observe and pass a valid screenshot_id")
            }
            screenshotId = raw
        } else {
            screenshotId = nil
        }
        let geometry: PixelGeometry
        if let window {
            let explicitFromZoom = try args.bool("from_zoom")
            geometry = try SnapshotStore.shared.resolvePixelGeometry(
                screenshotId: screenshotId,
                pid: window.pid,
                windowId: window.windowId,
                currentBounds: window.bounds,
                fromZoom: fromZoom,
                explicitFromZoom: explicitFromZoom,
                translate: Self.translated
            )
        } else {
            let requestedDisplay = try TargetResolver.displayId(try args.object("target"))
            geometry = try SnapshotStore.shared.resolveDesktopPixelGeometry(
                screenshotId: screenshotId,
                displayId: requestedDisplay,
                fallback: desktop
            )
        }
        let point = geometry.toGlobal(x, y)
        guard geometry.containsPixel(x, y), geometry.frame.contains(point) else {
            throw ToolError("window_not_visible", "Point is outside the observed image")
        }
        return try visible(point)
    }

    /// A screen point as fractions (0…1) of the target window, origin top-left: the same frame a preview captures.
    /// Nil without a window or outside it.
    func pointer(at point: CGPoint?) -> JSONValue? {
        guard let point, let bounds = window?.bounds else { return nil }
        return Self.pointer(point, in: bounds)
    }

    static func pointer(_ point: CGPoint, in bounds: CGRect) -> JSONValue? {
        guard bounds.width > 0, bounds.height > 0 else { return nil }
        let x = (point.x - bounds.minX) / bounds.width, y = (point.y - bounds.minY) / bounds.height
        guard x.isFinite, y.isFinite, (0...1).contains(x), (0...1).contains(y) else { return nil }
        let rounded = { (v: CGFloat) in JSONValue.double((Double(v) * 10_000).rounded() / 10_000) }
        return .object(["x": rounded(x), "y": rounded(y)])
    }

    /// Where an element action lands: the element's center.
    var elementPoint: CGPoint? { element?.frame.map { CGPoint(x: $0.midX, y: $0.midY) } }

    func center() throws -> CGPoint {
        let frame = element == nil ? (window?.bounds ?? desktop?.frame) : element?.frame
        guard let frame, !frame.isEmpty else {
            throw ToolError("window_not_visible", "Cannot locate the element center")
        }
        return try visible(CGPoint(x: frame.midX, y: frame.midY))
    }

    static func checkDesktopPointer(
        topWindowPID: pid_t?,
        hitElementPID: pid_t?,
        protectedPIDs: Set<pid_t>
    ) throws {
        if let topWindowPID, protectedPIDs.contains(topWindowPID) {
            throw Apps.selfTargetError()
        }
        if let hitElementPID, hitElementPID > 0, protectedPIDs.contains(hitElementPID) {
            throw Apps.selfTargetError()
        }
    }

    static func checkDesktopKeyboard(
        frontmostPID: pid_t?,
        focusedElementPID: pid_t?,
        protectedPIDs: Set<pid_t>
    ) throws {
        if let frontmostPID, protectedPIDs.contains(frontmostPID) {
            throw Apps.selfTargetError()
        }
        if let focusedElementPID, focusedElementPID > 0, protectedPIDs.contains(focusedElementPID) {
            throw Apps.selfTargetError()
        }
    }

    private static func checkDesktopPointer(at point: CGPoint) throws {
        let topPID = WindowList.topmostWindowAt(point)?.pid
        let hitPID = AXNode.systemWide.element(at: point)?.pid
        var protected = Apps.protectedPIDs()
        for pid in [topPID, hitPID].compactMap({ $0 }) where pid > 1 {
            if Apps.isProtectedBundleID(Apps.running(pid: pid)?.bundleIdentifier) {
                protected.insert(pid)
            }
        }
        try checkDesktopPointer(topWindowPID: topPID, hitElementPID: hitPID, protectedPIDs: protected)
    }

    private static func checkDesktopKeyboard() throws {
        let frontPID = Apps.frontmost?.processIdentifier
        let focusedPID = AXNode.systemWide.focusedElement?.pid
        var protected = Apps.protectedPIDs()
        for pid in [frontPID, focusedPID].compactMap({ $0 }) where pid > 1 {
            if Apps.isProtectedBundleID(Apps.running(pid: pid)?.bundleIdentifier) {
                protected.insert(pid)
            }
        }
        try checkDesktopKeyboard(frontmostPID: frontPID, focusedElementPID: focusedPID, protectedPIDs: protected)
    }

    private func visible(_ point: CGPoint) throws -> CGPoint {
        if let window {
            guard window.isOnScreen, window.bounds.contains(point),
                  WindowList.axWindow(pid: window.pid, windowId: window.windowId, windowInfo: window)?.minimized != true else {
                throw ToolError("window_not_visible", "Target point must be inside an on-screen, unminimized window")
            }
        } else {
            try Self.checkDesktopPointer(at: point)
        }
        return point
    }

    static func requireKeyboardFocus(window: CGWindowID, focusedWindow: CGWindowID?,
                                     elementMatches: Bool, background: Bool) throws {
        let code = background ? "background_unavailable" : "timeout"
        guard window != 0, focusedWindow == window else {
            throw ToolError(code, "Cannot confirm keyboard focus in the target window")
        }
        guard elementMatches else {
            throw ToolError(code, "Cannot confirm focus on the target element")
        }
    }

    /// Recheck before each key pair, menu press or pointer action.
    func checkDestination(at point: CGPoint? = nil) throws {
        try ticket.check()
        if let window {
            if !background {
                guard Apps.frontmost?.processIdentifier == window.pid else {
                    throw ToolError("timeout", "Target is no longer frontmost")
                }
                if let point {
                    let top = WindowList.windowAt(point)
                    guard top?.windowId == window.windowId, top?.pid == window.pid,
                          AXNode.systemWide.element(at: point).map(owns) != false else {
                        throw ToolError("window_not_visible", "Point is covered or outside the target window")
                    }
                }
            }
            if point == nil {
                let id = app?.node(kAXFocusedWindowAttribute)?.windowID
                let matches = element.map { token in
                    app?.focusedElement.map { CFEqual(token.element, $0.element) } == true
                } ?? true
                try Self.requireKeyboardFocus(window: window.windowId, focusedWindow: id,
                                              elementMatches: matches, background: background)
                if foreground, Apps.frontmost?.processIdentifier != window.pid {
                    throw ToolError("timeout", "Target is no longer frontmost")
                }
            }
        } else if let point {
            try Self.checkDesktopPointer(at: point)
        } else {
            try Self.checkDesktopKeyboard()
        }
        // Accessibility hit testing may have blocked while Esc was pressed.
        try ticket.check()
    }

    enum RestoreDecision: Equatable {
        case none
        case restoreApp
        case restoreWindow
    }

    static func mayRestore(frontmost: pid_t?, focused: CGWindowID?, target: WindowInfo) -> Bool {
        frontmost == target.pid && focused == target.windowId && target.windowId != 0
    }

    static func restoreDecision(
        previousPID: pid_t?,
        previousWindowID: CGWindowID?,
        previousTerminated: Bool,
        frontmostPID: pid_t?,
        focusedWindowID: CGWindowID?,
        target: WindowInfo,
        appActivatedByUs: Bool
    ) -> RestoreDecision {
        guard let previousPID, !previousTerminated, frontmostPID == target.pid else { return .none }
        if previousPID == target.pid {
            guard let previousWindowID, previousWindowID != 0, previousWindowID != target.windowId else { return .none }
            return mayRestore(frontmost: frontmostPID, focused: focusedWindowID, target: target) ? .restoreWindow : .none
        }
        return appActivatedByUs ? .restoreApp : .none
    }

    static func deliverWithRestore(
        activate: () async throws -> Void,
        action: () async throws -> ToolResult,
        restore: () async -> Bool
    ) async throws -> ToolResult {
        let result: ToolResult
        do {
            try await activate()
            result = try await action()
        } catch var toolError as ToolError {
            if !(await restore()) {
                var fields = toolError.structured?.objectValue ?? [:]
                fields["focus_restored"] = .bool(false)
                toolError.structured = .object(fields)
            }
            throw toolError
        } catch {
            if !(await restore()) {
                throw ToolError("internal_error", "\(error)", structured: ["focus_restored": .bool(false)], completion: 2)
            }
            throw error
        }
        guard await restore() else {
            var fields = result.structured?.objectValue ?? [:]
            fields["focus_restored"] = .bool(false)
            throw ToolError("timeout", "Input sent but could not restore previous focus",
                            structured: .object(fields), completion: 2)
        }
        return result
    }

    /// Executes foreground activation and window raising with ticket checks immediately before each side effect
    /// inside the same `MainActor` closure (and between activation and raising). Any abort after a side effect
    /// has started throws `user_aborted` with `completion: 2`.
    static func activateAndRaiseForForeground(
        sameApp: Bool,
        timeoutSec: TimeInterval = 0.8,
        pollIntervalMs: Double = 15,
        now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
        checkTicket: @escaping (_ afterSideEffect: Bool) throws -> Void,
        runOnMain: (@escaping () throws -> Void) async throws -> Void = { body in
            try await MainActor.run { try body() }
        },
        activateApp: @escaping () -> Void,
        raiseWindow: @escaping () -> Void,
        markAppActivated: @escaping () -> Void,
        isFrontAndRaised: () -> Bool,
        pause: (Double) async throws -> Void
    ) async throws {
        try checkTicket(false)
        try await runOnMain {
            try checkTicket(false)
            if !sameApp { markAppActivated() }
            activateApp()
            try checkTicket(true)
            raiseWindow()
        }
        let deadline = now() + timeoutSec
        var raised = false
        while now() < deadline {
            try checkTicket(true)
            if isFrontAndRaised() {
                raised = true
                break
            }
            do {
                try await pause(pollIntervalMs)
            } catch var err as ToolError {
                err.completion = 2
                throw err
            } catch {
                throw ToolError("user_aborted", "Input stopped by the user", completion: 2)
            }
        }
        try checkTicket(true)
        guard raised else {
            throw ToolError("timeout", "Target window did not become frontmost within 800 ms")
        }
    }

    /// Restore previous foreground app/window when the switch was caused by this operation.
    func deliver(_ action: () async throws -> ToolResult) async throws -> ToolResult {
        try ticket.check()
        guard foreground, let window else { return try await action() }
        let target = try Apps.requireRunning(pid: window.pid)
        guard let axWindow = WindowList.axWindow(pid: window.pid, windowId: window.windowId, windowInfo: window) else {
            throw ToolError("timeout", "Cannot raise the requested window")
        }
        let previous = Apps.frontmost
        let previousPID = previous?.processIdentifier
        let sameApp = previousPID == window.pid
        let previousWindow = sameApp
            ? app?.node(kAXFocusedWindowAttribute)
            : previousPID.flatMap { AXNode.application(pid: $0).node(kAXFocusedWindowAttribute) }
        let previousID = previousWindow?.windowID
        var appActivatedByUs = false

        func restore() async -> Bool {
            let decision = Self.restoreDecision(
                previousPID: previousPID,
                previousWindowID: previousID,
                previousTerminated: previous?.isTerminated ?? true,
                frontmostPID: Apps.frontmost?.processIdentifier,
                focusedWindowID: app?.node(kAXFocusedWindowAttribute)?.windowID,
                target: window,
                appActivatedByUs: appActivatedByUs
            )
            switch decision {
            case .none:
                return true
            case .restoreWindow:
                guard let previousWindow, previousWindow.windowID == previousID else { return true }
                return previousWindow.perform(kAXRaiseAction)
            case .restoreApp:
                guard let previous else { return true }
                await MainActor.run {
                    if Apps.frontmost?.processIdentifier == window.pid {
                        _ = previous.activate(options: [])
                    }
                }
                let restored = await Task.detached { () -> Bool in
                    for _ in 0..<40 {
                        if let pid = Apps.frontmost?.processIdentifier, pid != window.pid { return true }
                        try? await Task.sleep(nanoseconds: 20_000_000)
                    }
                    return Apps.frontmost?.processIdentifier != window.pid
                }.value
                if restored, let previousWindow, let previousID, previousID != 0,
                   Apps.frontmost?.processIdentifier == previousPID,
                   AXNode.application(pid: previous.processIdentifier).node(kAXFocusedWindowAttribute)?.windowID != previousID {
                    _ = previousWindow.perform(kAXRaiseAction)
                }
                return restored
            }
        }

        return try await Self.deliverWithRestore(
            activate: {
                try await Self.activateAndRaiseForForeground(
                    sameApp: sameApp,
                    checkTicket: { afterSideEffect in
                        try ExecutionContext.checkWriteTicket(ticket, afterSideEffect: afterSideEffect)
                    },
                    activateApp: { _ = target.activate(options: []) },
                    raiseWindow: {
                        AXUIElementSetMessagingTimeout(axWindow.element, 0.3)
                        axWindow.perform(kAXRaiseAction)
                    },
                    markAppActivated: { appActivatedByUs = true },
                    isFrontAndRaised: {
                        Apps.frontmost?.processIdentifier == window.pid && isRaised(window)
                    },
                    pause: { ms in
                        try await ticket.pause(ms: ms)
                    }
                )
            },
            action: {
                do {
                    let result = try await action()
                    // Allow the WindowServer to route the final HID pair before restoring focus.
                    try? await Task.sleep(nanoseconds: 50_000_000)
                    return result
                } catch var err as ToolError where err.code == "user_aborted" {
                    err.completion = 2
                    throw err
                }
            },
            restore: restore
        )
    }

    private func isRaised(_ window: WindowInfo) -> Bool {
        if let id = app?.node(kAXFocusedWindowAttribute)?.windowID, id != 0 { return id == window.windowId }
        return WindowList.list(onScreenOnly: true, pid: window.pid).first { $0.layer == 0 }?.windowId == window.windowId
    }
}
