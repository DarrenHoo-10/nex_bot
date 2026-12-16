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

    static let actions = [
        "press": kAXPressAction, "show_menu": kAXShowMenuAction, "pick": kAXPickAction,
        "confirm": kAXConfirmAction, "cancel": kAXCancelAction, "open": "AXOpen",
    ]

    static func click(_ args: ToolArgs, kind: ClickKind) async throws -> ToolResult {
        let button = try kind == .click ? PointerButton(args) : (kind == .right ? .right : .left)
        let count = try kind == .click ? args.inputInteger("count", default: 1, minimum: 1, maximum: 3)
                                       : (kind == .double ? 2 : 1)
        let flags = try KeyChord.flags(args)
        let requested = try kind == .click ? args.string("action") : nil
        if let requested, actions[requested] == nil { throw ToolError.invalid("Unsupported click action") }
        let target = try InputTarget(args)
        let pixel = try target.element == nil ? target.pixel(args) : nil
        let landed = target.pointer(at: pixel ?? target.elementPoint)
        if target.background, flags.isEmpty {
            if let node = target.element {
                if requested == nil, button == .left, count == 1, node.isText || node.isSecure {
                    try target.ticket.check()
                    if node.set(kAXFocusedAttribute, kCFBooleanTrue) {
                        return inputResult("ax-focus", confirmed: node.focused).pointing(landed)
                    }
                }
                let action: String?
                switch (button, count) {
                case (.right, 1): action = "show_menu"
                case (.left, 2) where kind == .double: action = "open"
                case (.left, 1): action = "press"
                default: action = nil
                }
                if let key = requested ?? action, let name = actions[key],
                   requested != nil || node.actions.contains(name),
                   let result = try perform(name, on: node, target: target) { return result.pointing(landed) }
            } else if let pixel, let hit = target.hit(at: pixel) {
                if requested == nil, button == .left, count == 1 {
                    try focusTextField(at: hit, target: target)
                }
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
            }
        }

        let point = try pixel ?? target.center()
        return try await target.deliver {
            try await InputEvents.run(target, flags: flags) { try await $0.click(at: point, button: button, count: count) }
        }.pointing(landed)
    }

    /// Pid-targeted mouse events reach an app that is not active, but AppKit does not move keyboard focus for them,
    /// so text typed next would land in whichever field held focus before. Focus the clicked field through AX first;
    /// the pixel click still follows and places the caret.
    private static func focusTextField(at hit: AXNode, target: InputTarget) throws {
        guard let field = hit.ancestorForInput({ $0.isText || $0.isSecure }), target.owns(field),
              field.enabled, !field.focused else { return }
        try target.ticket.check()
        _ = field.set(kAXFocusedAttribute, kCFBooleanTrue)
    }

    private static func perform(_ action: String, on node: AXNode, target: InputTarget) throws -> ToolResult? {
        let via: String
        switch action {
        case kAXConfirmAction: via = "ax-confirm"
        case kAXCancelAction: via = "ax-cancel"
        case kAXShowMenuAction: via = "ax-menu"
        default: via = "ax-press"
        }
        let before = node.role == kAXCheckBoxRole && !node.isSecure ? node.value : nil
        guard try node.inputAction(action, via: via, ticket: target.ticket) else { return nil }
        if let before, let after = node.value, before != after { return inputResult(via, confirmed: true) }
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
