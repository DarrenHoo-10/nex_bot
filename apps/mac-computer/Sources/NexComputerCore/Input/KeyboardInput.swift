// Portions adapted from Freefall (MIT, Copyright (c) 2026 Walid Boulanouar)
import AppKit
import ApplicationServices
import Carbon.HIToolbox

enum KeyboardInput {
    enum ValueReadDecision: Equatable {
        case allowed
        case skipSecure
        case skipUncertain
    }

    static func classifyValueRead(
        snapshotIsSecure: Bool,
        roleError: AXError,
        roleValue: AnyObject?,
        subroleError: AXError,
        subroleValue: AnyObject?
    ) -> ValueReadDecision {
        if snapshotIsSecure { return .skipSecure }
        guard roleError == .success, let role = roleValue as? String, !role.isEmpty else {
            return .skipUncertain
        }
        if role == "AXSecureTextField" { return .skipSecure }
        switch subroleError {
        case .success:
            if let subrole = subroleValue as? String {
                return subrole == "AXSecureTextField" ? .skipSecure : .allowed
            }
            if subroleValue == nil || subroleValue is NSNull {
                return .allowed
            }
            return .skipUncertain
        case .attributeUnsupported, .noValue:
            return .allowed
        default:
            return .skipUncertain
        }
    }

    static func valueReadDecision(for node: AXNode, snapshotIsSecure: Bool) -> ValueReadDecision {
        if snapshotIsSecure { return .skipSecure }
        var rawRole: CFTypeRef?
        let roleErr = AXUIElementCopyAttributeValue(node.element, kAXRoleAttribute as CFString, &rawRole)
        var rawSubrole: CFTypeRef?
        let subroleErr = AXUIElementCopyAttributeValue(node.element, kAXSubroleAttribute as CFString, &rawSubrole)
        return classifyValueRead(
            snapshotIsSecure: snapshotIsSecure,
            roleError: roleErr,
            roleValue: rawRole,
            subroleError: subroleErr,
            subroleValue: rawSubrole
        )
    }

    static func applySetValue(
        initialDecision: ValueReadDecision,
        writeValue: () throws -> Bool,
        readbackDecision: () -> ValueReadDecision,
        readValue: () -> String?,
        expected: String,
        background: Bool
    ) throws -> ToolResult {
        guard try writeValue() else {
            throw ToolError(background ? "background_unavailable" : "invalid_arguments", "Element rejected AXValue")
        }
        if initialDecision != .allowed || readbackDecision() != .allowed {
            return inputResult("ax-value")
        }
        guard readValue() == expected else {
            throw ToolError("internal_error", "AXValue read-back did not match",
                            structured: inputResult("ax-value").structured, completion: 2)
        }
        return inputResult("ax-value", confirmed: true)
    }

    /// Only target the token's element for AX writes. For key events we also need verified focus.
    private static func withFocus(_ target: InputTarget, action: (AXNode?) async throws -> ToolResult) async throws -> ToolResult {
        try await target.deliver {
            guard let node = target.element else {
                return try await action(target.app?.focusedElement)
            }
            try target.requireConfirmedOwnership(of: node)
            if node.focused { return try await action(node) }
            let previous = target.background ? target.app?.focusedElement : nil
            let frontmost = previous == nil ? nil : Apps.frontmost?.processIdentifier
            try target.ticket.check()
            let changed = node.set(kAXFocusedAttribute, kCFBooleanTrue)
            defer {
                if changed, let previous, let window = target.window, let frontmost,
                   previous.pid == window.pid, !CFEqual(previous.element, node.element),
                   target.app?.node(kAXFocusedWindowAttribute)?.windowID == window.windowId,
                   PointerInput.isFieldFocused(node, app: target.app),
                   Apps.frontmost?.processIdentifier == frontmost {
                    previous.set(kAXFocusedAttribute, kCFBooleanTrue)
                }
            }
            return try await action(node)
        }
    }

    private static func requireFocus(_ target: InputTarget) throws {
        guard let node = target.element else { return }
        if PointerInput.isFieldFocused(node, app: target.app) { return }
        throw ToolError(target.background ? "background_unavailable" : "timeout",
                        "Cannot confirm focus on the target element")
    }

    static func press(_ args: ToolArgs, hotkey: Bool) async throws -> ToolResult {
        let chord: KeyChord
        if hotkey {
            chord = try KeyChord(keys: args.strings("keys") ?? [])
        } else {
            chord = try KeyChord(key: args.requireString("key"), flags: KeyChord.flags(args))
        }
        let target = try InputTarget(args)
        return try await withFocus(target) { node in
            try requireFocus(target)
            if target.background {
                if hotkey, let result = try MenuInput.shortcut(chord, target: target) {
                    return result
                }
                if !hotkey, chord.flags.isEmpty, let node, target.owns(node), chord.code == kVK_Return || chord.code == kVK_Escape {
                    let cancel = chord.code == kVK_Escape
                    let action = cancel ? kAXCancelAction : kAXConfirmAction
                    let via = cancel ? "ax-cancel" : "ax-confirm"
                    if node.actions.contains(action), try node.inputAction(action, via: via, ticket: target.ticket) {
                        return inputResult(via)
                    }
                }
            }
            return try await InputEvents.run(target, flags: chord.flags) { try $0.key(chord.code) }
        }
    }

    static func type(_ args: ToolArgs) async throws -> ToolResult {
        let text = try args.requireString("text")
        let delay = try args.inputInteger("delay_ms", default: 30)
        let target = try InputTarget(args)
        if text.isEmpty { return inputResult("noop", confirmed: true) }
        return try await withFocus(target) { node in
            if target.background, let node {
                switch target.ownership(of: node) {
                case .owned:
                    if node.isText || node.isSecure || target.secureToken || node.isSettable(kAXSelectedTextAttribute) {
                        guard node.enabled else { throw ToolError("element_disabled", "Text field is disabled") }
                        if target.element == nil,
                           let focusedWindow = target.app?.node(kAXFocusedWindowAttribute)?.windowID,
                           focusedWindow != 0, let window = target.window, focusedWindow != window.windowId {
                            throw ToolError("background_unavailable", "Focused element is not in the target window")
                        }
                        let initialDecision = valueReadDecision(for: node, snapshotIsSecure: target.secureToken)
                        let result = try await insert(text, ticket: target.ticket, secure: initialDecision != .allowed, read: {
                            valueReadDecision(for: node, snapshotIsSecure: target.secureToken) == .allowed ? node.value : nil
                        }, write: { attribute, value, via in
                            guard node.isSettable(attribute) else { return false }
                            return try write(value as CFString, attribute: attribute, node: node, via: via, ticket: target.ticket)
                        })
                        if let result { return result }
                    }
                case .unknown:
                    throw ToolError("background_unavailable", "Cannot confirm focused element belongs to the target window")
                case .otherWindow:
                    break
                }
            }
            try requireFocus(target)
            return try await InputEvents.run(target) { try await $0.type(text, delay: delay) }
        }
    }

    private static func write(_ value: CFTypeRef, attribute: String, node: AXNode, via: String,
                              ticket: InputGuard.Ticket) throws -> Bool {
        try ticket.check()
        switch AXUIElementSetAttributeValue(node.element, attribute as CFString, value) {
        case .success: return true
        case .apiDisabled: throw ToolError("permission_denied", "Accessibility permission is required")
        case .invalidUIElement: throw ToolError("stale_element", "Element was destroyed")
        case .cannotComplete:
            throw ToolError("timeout", "No reply to AX text write", structured: inputResult(via).structured, completion: 2)
        case .illegalArgument, .attributeUnsupported, .notImplemented: return false
        default:
            throw ToolError("unverifiable", "Unknown AX write outcome", structured: inputResult(via).structured, completion: 2)
        }
    }

    static func insert(_ text: String, ticket: InputGuard.Ticket, secure: Bool, read: () -> String?,
                       write: (String, String, String) throws -> Bool) async throws -> ToolResult? {
        let before = secure ? nil : read()
        let via: String
        let expected: String?
        if try write(kAXSelectedTextAttribute, text, "ax-insert") {
            via = "ax-insert"
            expected = nil
        } else if let before, try write(kAXValueAttribute, before + text, "ax-value") {
            via = "ax-value"
            expected = before + text
        } else {
            return nil
        }
        // Acknowledged writes can become visible later. Only retry the read.
        if !secure {
            for attempt in 0...3 {
                if attempt > 0, (try? await ticket.pause(ms: 20)) == nil { break }
                guard let after = read() else { break }
                if expected.map({ after == $0 }) ?? (after != before && after.contains(text)) {
                    return inputResult(via, confirmed: true)
                }
            }
        }
        return inputResult(via)
    }

    static func setValue(_ args: ToolArgs) async throws -> ToolResult {
        guard args.has("element_token"), let value = args.raw["value"], !value.isNull else {
            throw ToolError.invalid("set_value requires element_token and value")
        }
        let target = try InputTarget(args, allowDesktop: false)
        guard let node = target.element else { throw ToolError.invalid("Missing element_token") }
        let expected: String
        let payload: CFTypeRef
        if node.role == kAXCheckBoxRole {
            let checked: Bool
            switch value {
            case .string("1"), .bool(true): checked = true
            case .string("0"), .bool(false): checked = false
            default: throw ToolError.invalid("Checkbox value must be \"0\", \"1\", true or false")
            }
            expected = checked ? "1" : "0"
            payload = NSNumber(value: checked ? 1 : 0)
        } else {
            guard let string = value.stringValue else { throw ToolError.invalid("value must be a string") }
            expected = string
            payload = string as CFString
        }
        let apply: (AXNode?) async throws -> ToolResult = { _ in
            try target.requireConfirmedOwnership(of: node)
            let initialDecision = valueReadDecision(for: node, snapshotIsSecure: target.secureToken)
            return try applySetValue(
                initialDecision: initialDecision,
                writeValue: { try write(payload, attribute: kAXValueAttribute, node: node, via: "ax-value", ticket: target.ticket) },
                readbackDecision: { valueReadDecision(for: node, snapshotIsSecure: target.secureToken) },
                readValue: { node.value },
                expected: expected,
                background: target.background
            )
        }
        // A text field runs the app's edit handlers (delegates, bindings) only while it is being edited.
        // Writing AXValue to an idle field changes what it shows but the app never hears about it.
        if node.isText || node.isSecure || target.secureToken { return try await withFocus(target, action: apply) }
        return try await target.deliver { try await apply(node) }
    }
}
