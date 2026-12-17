// Portions adapted from Freefall (MIT, Copyright (c) 2026 Walid Boulanouar)
import AppKit
import ApplicationServices

extension AXNode {
    /// A transport timeout may mean the app acted without replying. Never replay it as a click.
    func inputAction(_ name: String, via: String, ticket: InputGuard.Ticket,
                     beforePerform: () throws -> Void = {}) throws -> Bool {
        guard enabled else { throw ToolError("element_disabled", "Element is disabled") }
        try beforePerform()
        try ticket.check()
        switch AXUIElementPerformAction(element, name as CFString) {
        case .success: return true
        case .invalidUIElement: throw ToolError("stale_element", "Element was destroyed")
        case .apiDisabled: throw ToolError("permission_denied", "Accessibility permission is required")
        case .cannotComplete:
            throw ToolError("timeout", "No reply to \(name)", structured: inputResult(via).structured, completion: 2)
        default: return false
        }
    }

    func ancestorForInput(_ match: (AXNode) -> Bool) -> AXNode? {
        var node: AXNode? = self
        for _ in 0...4 {
            guard let candidate = node, candidate.role != kAXApplicationRole else { break }
            if match(candidate) { return candidate }
            if candidate.role == kAXWindowRole { break }
            node = candidate.parent
        }
        return nil
    }
}

enum PointerInput {
    enum ClickKind { case click, double, right }

    struct FocusChangeHandle {
        private let restoreImpl: () -> Bool

        init(_ restoreImpl: @escaping () -> Bool) {
            self.restoreImpl = restoreImpl
        }

        @discardableResult
        func restoreIfUnchanged() -> Bool { restoreImpl() }
    }

    static let actions = [
        "press": kAXPressAction, "show_menu": kAXShowMenuAction, "pick": kAXPickAction,
        "confirm": kAXConfirmAction, "cancel": kAXCancelAction, "open": "AXOpen",
    ]

    static func validateExplicitAction(
        _ args: ToolArgs,
        kind: ClickKind,
        button: PointerButton,
        count: Int,
        flags: CGEventFlags
    ) throws -> String? {
        let requested = try args.string("action")
        guard let requested else { return nil }
        guard kind == .click else {
            throw ToolError.invalid("action is only supported by click")
        }
        guard actions[requested] != nil else {
            throw ToolError.invalid("Unsupported click action")
        }
        guard args.has("element_token") else {
            throw ToolError.invalid("action requires element_token")
        }
        guard try args.inputMode() == "background" else {
            throw ToolError.invalid("action is only supported in background delivery_mode")
        }
        let scope = try args.string("scope")
        let targetKind = try args.object("target")?.string("kind")
        guard scope != "desktop", targetKind != "desktop" else {
            throw ToolError.invalid("action cannot be used in desktop scope")
        }
        guard flags.isEmpty else {
            throw ToolError.invalid("action cannot be combined with modifier keys")
        }
        guard button == .left else {
            throw ToolError.invalid("action cannot be combined with button")
        }
        guard count == 1 else {
            throw ToolError.invalid("action cannot be combined with count > 1")
        }
        guard !args.has("x"), !args.has("y"), try (args.bool("from_zoom") ?? false) == false else {
            throw ToolError.invalid("action cannot be combined with pixel coordinates")
        }
        return requested
    }

    static func performExplicitAction(
        _ requested: String,
        supportedActions: [String],
        perform: (String) throws -> ToolResult?
    ) throws -> ToolResult {
        guard let axAction = actions[requested] else {
            throw ToolError.invalid("Unsupported click action")
        }
        guard supportedActions.contains(axAction) else {
            throw ToolError(
                "action_unsupported",
                "Element does not support action \(requested) (\(axAction))",
                structured: [
                    "action": .string(requested),
                    "ax_action": .string(axAction),
                    "available_actions": .array(supportedActions.map { .string($0) }),
                ]
            )
        }
        guard let result = try perform(axAction) else {
            throw ToolError(
                "action_unsupported",
                "Element rejected action \(requested) (\(axAction))",
                structured: [
                    "action": .string(requested),
                    "ax_action": .string(axAction),
                ]
            )
        }
        return result
    }

    static func click(_ args: ToolArgs, kind: ClickKind) async throws -> ToolResult {
        let button = try kind == .click ? PointerButton(args) : (kind == .right ? .right : .left)
        let count = try kind == .click ? args.inputInteger("count", default: 1, minimum: 1, maximum: 3)
                                       : (kind == .double ? 2 : 1)
        let flags = try KeyChord.flags(args)
        let requested = try validateExplicitAction(args, kind: kind, button: button, count: count, flags: flags)

        if let requested {
            let target = try InputTarget(args, allowDesktop: false)
            guard let node = target.element else {
                throw ToolError.invalid("action requires element_token")
            }
            try target.requireConfirmedOwnership(of: node)
            let landed = target.pointer(at: target.elementPoint)
            return try performExplicitAction(requested, supportedActions: node.actions) { axAction in
                try perform(axAction, on: node, target: target)
            }.pointing(landed)
        }

        let target = try InputTarget(args)
        let pixel = try target.element == nil ? target.pixel(args) : nil
        let landed = target.pointer(at: pixel ?? target.elementPoint)
        var focusChange: FocusChangeHandle?

        if target.background, flags.isEmpty {
            if let node = target.element {
                if button == .left, count == 1, node.isText || node.isSecure || target.secureToken {
                    try target.requireConfirmedOwnership(of: node)
                    _ = try await focusTextField(node: node, target: target)
                    return inputResult("ax-focus", confirmed: true).pointing(landed)
                }
                let action: String?
                switch (button, count) {
                case (.right, 1): action = "show_menu"
                case (.left, 2) where kind == .double: action = "open"
                case (.left, 1): action = "press"
                default: action = nil
                }
                if let key = action, let name = actions[key], node.actions.contains(name) {
                    try target.requireConfirmedOwnership(of: node)
                    if let result = try perform(name, on: node, target: target) {
                        return result.pointing(landed)
                    }
                }
            } else if let pixel, let hit = target.hit(at: pixel) {
                if button == .left, count == 1 {
                    focusChange = try await focusTextField(at: hit, target: target)
                }
                do {
                    let action: String?
                    switch kind {
                    case .double: action = "AXOpen"
                    case .right: action = kAXShowMenuAction
                    case .click: action = button == .left && count == 1 ? kAXPressAction : nil
                    }
                    if let action, let node = hit.ancestorForInput({ $0.actions.contains(action) }),
                       target.owns(node), let result = try perform(action, on: node, target: target) {
                        return result.pointing(landed)
                    }
                } catch {
                    _ = focusChange?.restoreIfUnchanged()
                    throw error
                }
            }
        }

        do {
            let point = try pixel ?? target.center()
            return try await target.deliver {
                try await InputEvents.run(target, flags: flags) { try await $0.click(at: point, button: button, count: count) }
            }.pointing(landed)
        } catch {
            _ = focusChange?.restoreIfUnchanged()
            throw error
        }
    }

    static func isFieldFocused(_ field: AXNode, app: AXNode?) -> Bool {
        if let current = app?.focusedElement {
            if CFEqual(current.element, field.element) { return true }
            if let parent = current.parent, CFEqual(parent.element, field.element) { return true }
            return false
        }
        return field.focused
    }

    static func focusTextField(
        alreadyFocused: () -> Bool,
        setFocused: () -> Bool,
        isFocusedNow: () -> Bool,
        canRestore: @escaping () -> Bool,
        restorePrevious: @escaping () -> Bool,
        ticket: InputGuard.Ticket,
        timeoutMs: Double = 300,
        pollIntervalMs: Double = 15
    ) async throws -> FocusChangeHandle? {
        if alreadyFocused() { return nil }
        try ticket.check()
        guard setFocused() else {
            throw ToolError("background_unavailable", "Target text field rejected background focus")
        }
        let handle = FocusChangeHandle {
            guard canRestore() else { return false }
            return restorePrevious()
        }
        let clampedTimeout = min(max(timeoutMs, 0), 300)
        let deadline = ProcessInfo.processInfo.systemUptime + clampedTimeout / 1000
        do {
            while true {
                if isFocusedNow() { return handle }
                try ticket.check()
                let remainingMs = (deadline - ProcessInfo.processInfo.systemUptime) * 1000
                if remainingMs <= 0 { break }
                try await ticket.pause(ms: min(pollIntervalMs, remainingMs))
            }
        } catch {
            if isFocusedNow() { _ = handle.restoreIfUnchanged() }
            throw error
        }
        if isFocusedNow() { return handle }
        throw ToolError("background_unavailable", "Could not confirm keyboard focus moved to the target text field")
    }

    /// Pid-targeted mouse events reach an app that is not active, but AppKit does not move keyboard focus for them,
    /// so text typed next would land in whichever field held focus before. Focus the clicked field through AX first
    /// and confirm the move; the pixel click still follows and places the caret.
    private static func focusTextField(at hit: AXNode, target: InputTarget) async throws -> FocusChangeHandle? {
        guard let field = hit.ancestorForInput({ $0.isText || $0.isSecure }), target.owns(field),
              field.enabled else { return nil }
        return try await focusTextField(node: field, target: target)
    }

    private static func focusTextField(node field: AXNode, target: InputTarget) async throws -> FocusChangeHandle? {
        let previous = target.app?.focusedElement
        let previousFrontmost = Apps.frontmost?.processIdentifier
        return try await focusTextField(
            alreadyFocused: { isFieldFocused(field, app: target.app) },
            setFocused: { field.set(kAXFocusedAttribute, kCFBooleanTrue) },
            isFocusedNow: { isFieldFocused(field, app: target.app) },
            canRestore: {
                guard let previous, let window = target.window,
                      previous.pid == window.pid, !CFEqual(previous.element, field.element) else { return false }
                guard Apps.frontmost?.processIdentifier == previousFrontmost else { return false }
                if let focusedWindow = target.app?.node(kAXFocusedWindowAttribute)?.windowID,
                   focusedWindow != 0, focusedWindow != window.windowId {
                    return false
                }
                return isFieldFocused(field, app: target.app)
            },
            restorePrevious: {
                guard let previous else { return false }
                return previous.set(kAXFocusedAttribute, kCFBooleanTrue)
            },
            ticket: target.ticket
        )
    }

    private static func perform(_ action: String, on node: AXNode, target: InputTarget) throws -> ToolResult? {
        let via: String
        switch action {
        case kAXConfirmAction: via = "ax-confirm"
        case kAXCancelAction: via = "ax-cancel"
        case kAXShowMenuAction: via = "ax-menu"
        default: via = "ax-press"
        }
        let canReadBefore = node.role == kAXCheckBoxRole
            && KeyboardInput.valueReadDecision(for: node, snapshotIsSecure: target.secureToken) == .allowed
        let before = canReadBefore ? node.value : nil
        guard try node.inputAction(action, via: via, ticket: target.ticket) else { return nil }
        if let before,
           KeyboardInput.valueReadDecision(for: node, snapshotIsSecure: target.secureToken) == .allowed,
           let after = node.value, before != after {
            return inputResult(via, confirmed: true)
        }
        return inputResult(via)
    }

    static func move(_ args: ToolArgs) async throws -> ToolResult {
        let target = try InputTarget(args)
        let point = try target.pixel(args)
        guard !target.background else { return inputResult("noop", confirmed: true) }
        return try await target.deliver {
            try await InputEvents.run(target) { try $0.move(to: point) }
        }.pointing(target.pointer(at: point))
    }

    static func scroll(_ args: ToolArgs) async throws -> ToolResult {
        let direction = try args.requireString("direction")
        let by = try args.string("by") ?? "line"
        guard ["up", "down", "left", "right"].contains(direction), ["line", "page"].contains(by) else {
            throw ToolError.invalid("Expected up/down/left/right and by=line/page")
        }
        let flags = try KeyChord.flags(args)
        let amount = try args.inputInteger("amount", default: 3, minimum: 1, maximum: Int(Int32.max))
        let target = try InputTarget(args)
        let pixel = try args.has("x") || args.has("y") ? target.pixel(args) : nil
        // A scroll without a point or element goes to the window center; that is not worth marking.
        let landed = target.pointer(at: pixel ?? target.elementPoint)
        if by == "page", target.background, flags.isEmpty {
            let action = "AXScroll\(direction.capitalized)ByPage"
            let initial = target.element ?? pixel.flatMap(target.hit)
            if let initial, let node = initial.ancestorForInput({ node in
                (CFEqual(node.element, initial.element) || node.role == kAXScrollAreaRole) && node.actions.contains(action)
            }), target.owns(node), try node.inputAction(action, via: "ax-scroll", ticket: target.ticket) {
                return inputResult("ax-scroll").pointing(landed)
            }
        }
        let point = try pixel ?? target.center()
        let dx = direction == "left" ? amount : (direction == "right" ? -amount : 0)
        let dy = direction == "up" ? amount : (direction == "down" ? -amount : 0)
        return try await target.deliver {
            try await InputEvents.run(target, flags: flags) { try $0.scroll(at: point, dx: Int32(dx), dy: Int32(dy)) }
        }.pointing(landed)
    }

    static func drag(_ args: ToolArgs) async throws -> ToolResult {
        let flags = try KeyChord.flags(args)
        let target = try InputTarget(args)
        let path = try DragPath(start: target.pixel(args, prefix: "from_"), end: target.pixel(args, prefix: "to_"),
                                button: PointerButton(args), duration: args.inputInteger("duration_ms", default: 300),
                                steps: args.inputInteger("steps", default: 12, minimum: 1, maximum: Int.max - 2))
        return try await target.deliver {
            try await InputEvents.run(target, flags: flags) { try await $0.drag(path) }
        }.pointing(target.pointer(at: path.end))
    }
}
