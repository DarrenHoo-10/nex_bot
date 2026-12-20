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
            } else if let pixel, let rawHit = target.app?.element(at: pixel) {
                if button == .left, count == 1 {
                    focusChange = try await focusBackgroundPixelTextField(at: rawHit, pixel: pixel, target: target)
                }
                if target.owns(rawHit), rawHit.frame?.contains(pixel) == true {
                    do {
                        let action: String?
                        switch kind {
                        case .double: action = "AXOpen"
                        case .right: action = kAXShowMenuAction
                        case .click: action = button == .left && count == 1 ? kAXPressAction : nil
                        }
                        if let action, let node = rawHit.ancestorForInput({ $0.actions.contains(action) }),
                           target.owns(node), let result = try perform(action, on: node, target: target) {
                            return result.pointing(landed)
                        }
                    } catch {
                        _ = focusChange?.restoreIfUnchanged()
                        throw error
                    }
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

    enum BackgroundPixelTextHitDecision: Equatable {
        case notTextField
        case unconfirmedOwnership
        case disabled
        case focusable
    }

    static func classifyBackgroundPixelTextHit(
        hasTextField: Bool,
        hitFrame: CGRect?,
        fieldFrame: CGRect?,
        pixel: CGPoint,
        hitOwnership: InputTarget.WindowOwnership,
        fieldOwnership: InputTarget.WindowOwnership,
        fieldEnabled: Bool
    ) -> BackgroundPixelTextHitDecision {
        guard hasTextField else { return .notTextField }
        if hitOwnership == .otherWindow || fieldOwnership == .otherWindow {
            return .notTextField
        }
        if hitFrame != nil || fieldFrame != nil {
            let hitContains = hitFrame?.contains(pixel) == true
            let fieldContains = fieldFrame?.contains(pixel) == true
            if !hitContains && !fieldContains {
                return .notTextField
            }
        }
        if hitOwnership == .unknown || fieldOwnership == .unknown {
            return .unconfirmedOwnership
        }
        if !fieldEnabled {
            return .disabled
        }
        return .focusable
    }

    static func isFieldFocused(_ field: AXNode, app: AXNode?, messagingTimeoutSec: Float? = nil) -> Bool {
        if let timeout = messagingTimeoutSec {
            let bounded = max(AXSafeReader.minMessagingTimeoutSec, timeout)
            if let app { AXUIElementSetMessagingTimeout(app.element, bounded) }
            AXUIElementSetMessagingTimeout(field.element, bounded)
        }
        if let current = app?.focusedElement {
            if CFEqual(current.element, field.element) { return true }
            if let timeout = messagingTimeoutSec {
                AXUIElementSetMessagingTimeout(current.element, max(AXSafeReader.minMessagingTimeoutSec, timeout))
            }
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
        pollIntervalMs: Double = 15,
        now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
        pause: ((Double) async throws -> Void)? = nil
    ) async throws -> FocusChangeHandle? {
        try await focusTextFieldWithBudget(
            alreadyFocused: alreadyFocused,
            setFocused: setFocused,
            isFocusedNow: { _ in isFocusedNow() },
            canRestore: canRestore,
            restorePrevious: restorePrevious,
            ticket: ticket,
            timeoutMs: timeoutMs,
            pollIntervalMs: pollIntervalMs,
            now: now,
            pause: pause
        )
    }

    static func focusTextFieldWithBudget(
        alreadyFocused: () -> Bool,
        setFocused: () -> Bool,
        isFocusedNow: (TimeInterval) -> Bool,
        canRestore: @escaping () -> Bool,
        restorePrevious: @escaping () -> Bool,
        ticket: InputGuard.Ticket,
        timeoutMs: Double = 300,
        pollIntervalMs: Double = 15,
        now: @escaping () -> TimeInterval = { ProcessInfo.processInfo.systemUptime },
        pause: ((Double) async throws -> Void)? = nil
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
        let deadline = now() + clampedTimeout / 1000
        let budgetEpsilonSec: TimeInterval = 1e-6
        let sleepStep: (Double) async throws -> Void = pause ?? { ms in
            try await ticket.pause(ms: ms)
        }
        var checkedOnce = false
        while true {
            let remainingBefore = deadline - now()
            if checkedOnce {
                if remainingBefore <= budgetEpsilonSec { break }
            } else if clampedTimeout > 0 ? (remainingBefore <= budgetEpsilonSec) : (remainingBefore < 0) {
                break
            }
            checkedOnce = true
            let focused = isFocusedNow(max(0, remainingBefore))
            do {
                try ticket.check()
            } catch {
                if focused { _ = handle.restoreIfUnchanged() }
                throw error
            }
            let remainingAfter = deadline - now()
            if focused {
                if remainingAfter >= 0 {
                    return handle
                }
                // Confirmation arrived only after the 300ms budget expired; treat as unconfirmed and try restoring.
                _ = handle.restoreIfUnchanged()
                break
            }
            if remainingAfter <= budgetEpsilonSec { break }
            do {
                try await sleepStep(min(pollIntervalMs, remainingAfter * 1000))
                try ticket.check()
            } catch {
                if isFocusedNow(Double(AXSafeReader.minMessagingTimeoutSec)) {
                    _ = handle.restoreIfUnchanged()
                }
                throw error
            }
        }
        throw ToolError("background_unavailable", "Could not confirm keyboard focus moved to the target text field")
    }

    /// Pid-targeted mouse events reach an app that is not active, but AppKit does not move keyboard focus for them,
    /// so text typed next would land in whichever field held focus before. Focus the clicked field through AX first
    /// and confirm the move; refuse to post pixel events if a text field's ownership is unconfirmed or it is disabled.
    private static func focusBackgroundPixelTextField(
        at hit: AXNode,
        pixel: CGPoint,
        target: InputTarget
    ) async throws -> FocusChangeHandle? {
        guard let field = hit.ancestorForInput({ $0.isText || $0.isSecure }) else { return nil }
        let hitOwnership = target.ownership(of: hit)
        let fieldOwnership = CFEqual(field.element, hit.element) ? hitOwnership : target.ownership(of: field)
        let decision = classifyBackgroundPixelTextHit(
            hasTextField: true,
            hitFrame: hit.frame,
            fieldFrame: CFEqual(field.element, hit.element) ? nil : field.frame,
            pixel: pixel,
            hitOwnership: hitOwnership,
            fieldOwnership: fieldOwnership,
            fieldEnabled: (hitOwnership == .owned && fieldOwnership == .owned) ? field.enabled : true
        )
        switch decision {
        case .notTextField:
            return nil
        case .unconfirmedOwnership:
            throw ToolError("background_unavailable", "Cannot confirm target text field belongs to the target window")
        case .disabled:
            throw ToolError("element_disabled", "Text field is disabled")
        case .focusable:
            return try await focusTextField(node: field, target: target)
        }
    }

    private static func focusTextField(node field: AXNode, target: InputTarget) async throws -> FocusChangeHandle? {
        let focusApp: AXNode? = target.window.map { AXNode(AXUIElementCreateApplication($0.pid)) } ?? target.app
        defer {
            AXUIElementSetMessagingTimeout(field.element, 0)
            if target.window == nil, let app = target.app {
                AXUIElementSetMessagingTimeout(app.element, 1.5)
            }
        }
        let previous = target.app?.focusedElement
        let previousFrontmost = Apps.frontmost?.processIdentifier
        return try await focusTextFieldWithBudget(
            alreadyFocused: { isFieldFocused(field, app: focusApp, messagingTimeoutSec: 0.3) },
            setFocused: {
                AXUIElementSetMessagingTimeout(field.element, 0.3)
                return field.set(kAXFocusedAttribute, kCFBooleanTrue)
            },
            isFocusedNow: { remainingSec in
                let bounded = Float(min(max(remainingSec, Double(AXSafeReader.minMessagingTimeoutSec)), 0.3))
                return isFieldFocused(field, app: focusApp, messagingTimeoutSec: bounded)
            },
            canRestore: {
                guard let previous, let window = target.window,
                      previous.pid == window.pid, !CFEqual(previous.element, field.element) else { return false }
                guard Apps.frontmost?.processIdentifier == previousFrontmost else { return false }
                if let focusedWindow = focusApp?.node(kAXFocusedWindowAttribute)?.windowID,
                   focusedWindow != 0, focusedWindow != window.windowId {
                    return false
                }
                defer { AXUIElementSetMessagingTimeout(field.element, 0) }
                return isFieldFocused(field, app: focusApp, messagingTimeoutSec: 0.2)
            },
            restorePrevious: {
                guard let previous else { return false }
                AXUIElementSetMessagingTimeout(previous.element, 0.2)
                defer { AXUIElementSetMessagingTimeout(previous.element, 0) }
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
