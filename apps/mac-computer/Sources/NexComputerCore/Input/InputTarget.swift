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

    /// TargetResolver uses narrowing initializers. Reject out-of-range IDs before calling it.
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
            guard element.isAlive, owns(element) else {
                throw ToolError("stale_element", "Element is gone or no longer belongs to this window")
            }
            guard element.enabled else { throw ToolError("element_disabled", "Element is disabled") }
        }
    }

    func owns(_ node: AXNode) -> Bool {
        guard let window, node.pid == window.pid else { return false }
        let id = node.windowNode?.windowID ?? node.windowID
        return id == 0 || id == window.windowId
    }

    func hit(at point: CGPoint) -> AXNode? {
        guard let hit = app?.element(at: point), owns(hit), hit.frame?.contains(point) == true else { return nil }
        return hit
    }

    static func translated(_ image: PixelGeometry, captured: CGRect?, current: CGRect) throws -> PixelGeometry {
        guard let captured, !captured.isEmpty, !captured.isInfinite, current.size == captured.size,
              current.minX.isFinite, current.minY.isFinite, !image.frame.isEmpty, captured.contains(image.frame),
              image.imageSize.width > 0, image.imageSize.height > 0 else {
            throw ToolError("stale_snapshot", "Call get_window_state with a new screenshot and repeat zoom if needed")
        }
        let frame = image.frame.offsetBy(dx: current.minX - captured.minX, dy: current.minY - captured.minY)
        return PixelGeometry(frame: frame, imageSize: image.imageSize)
    }

    func pixel(_ args: ToolArgs, prefix: String = "") throws -> CGPoint {
        let x = try args.requireDouble(prefix + "x")
        let y = try args.requireDouble(prefix + "y")
        let geometry: PixelGeometry?
        if let window {
            let store = SnapshotStore.shared
            if fromZoom {
                geometry = try store.zoomGeometry(pid: window.pid, windowId: window.windowId).map {
                    try Self.translated($0.geometry, captured: $0.windowFrame, current: window.bounds)
                }
            } else {
                geometry = try store.pixelGeometry(pid: window.pid, windowId: window.windowId).map {
                    try Self.translated($0, captured: $0.frame, current: window.bounds)
                }
            }
        } else {
            geometry = desktop
        }
        guard let geometry else {
            throw ToolError("no_screenshot_geometry", fromZoom ? "Call zoom first" : "Call get_window_state with a screenshot first")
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

    private func visible(_ point: CGPoint) throws -> CGPoint {
        if let window {
            guard window.isOnScreen, window.bounds.contains(point),
                  WindowList.axWindow(pid: window.pid, windowId: window.windowId)?.minimized != true else {
                throw ToolError("window_not_visible", "Target point must be inside an on-screen, unminimized window")
            }
        } else if let owner = WindowList.windowAt(point)?.pid {
            try Apps.assertNotSelf(owner)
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
        } else if let pid = Apps.frontmost?.processIdentifier, point == nil {
            try Apps.assertNotSelf(pid)
        }
        // Accessibility hit testing may have blocked while Esc was pressed.
        try ticket.check()
    }

    static func mayRestore(frontmost: pid_t?, focused: CGWindowID?, target: WindowInfo) -> Bool {
        frontmost == target.pid && focused == target.windowId && target.windowId != 0
    }

    /// Restore only while our target still owns the foreground.
    func deliver(_ action: () async throws -> ToolResult) async throws -> ToolResult {
        try ticket.check()
        guard foreground, let window else { return try await action() }
        let target = try Apps.requireRunning(pid: window.pid)
        guard let axWindow = WindowList.axWindow(pid: window.pid, windowId: window.windowId) else {
            throw ToolError("timeout", "Cannot raise the requested window")
        }
        let previous = Apps.frontmost
        let sameApp = previous?.processIdentifier == window.pid
        let previousWindow = sameApp ? app?.node(kAXFocusedWindowAttribute) : nil
        let previousID = previousWindow?.windowID
        func restore() async -> Bool {
            guard let previous, !previous.isTerminated,
                  Apps.frontmost?.processIdentifier == window.pid else { return true }
            if sameApp && (previousID == nil || previousID == 0 || previousID == window.windowId) { return true }
            let focused = app?.node(kAXFocusedWindowAttribute)?.windowID
            guard Self.mayRestore(frontmost: Apps.frontmost?.processIdentifier, focused: focused,
                                  target: window) else { return true }
            if let previousWindow {
                guard previousWindow.windowID == previousID else { return true }
                return previousWindow.perform(kAXRaiseAction)
            }
            await MainActor.run {
                if Apps.frontmost?.processIdentifier == window.pid { previous.activate(options: []) }
            }
            for _ in 0..<40 {
                if let pid = Apps.frontmost?.processIdentifier, pid != window.pid { return true }
                try? await Task.sleep(nanoseconds: 20_000_000)
            }
            return Apps.frontmost?.processIdentifier != window.pid
        }

        let result: ToolResult
        do {
            try ticket.check()
            let deadline = ProcessInfo.processInfo.systemUptime + 0.8
            _ = await MainActor.run { target.activate(options: []) }
            AXUIElementSetMessagingTimeout(axWindow.element, 0.3)
            axWindow.perform(kAXRaiseAction)
            while ProcessInfo.processInfo.systemUptime < deadline {
                if Apps.frontmost?.processIdentifier == window.pid && isRaised(window) { break }
                try await ticket.pause(ms: 15)
            }
            guard ProcessInfo.processInfo.systemUptime < deadline else {
                throw ToolError("timeout", "Target window did not become frontmost within 800 ms")
            }
            try ticket.check()
            result = try await action()
            // Allow the WindowServer to route the final HID pair before restoring focus.
            try? await Task.sleep(nanoseconds: 50_000_000)
        } catch {
            _ = await restore()
            throw error
        }
        guard await restore() else {
            throw ToolError("timeout", "Input sent but could not restore previous focus", structured: result.structured, completion: 2)
        }
        return result
    }

    private func isRaised(_ window: WindowInfo) -> Bool {
        if let id = app?.node(kAXFocusedWindowAttribute)?.windowID, id != 0 { return id == window.windowId }
        return WindowList.list(onScreenOnly: true, pid: window.pid).first { $0.layer == 0 }?.windowId == window.windowId
    }
}
