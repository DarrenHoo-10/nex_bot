import AppKit
import ApplicationServices
import Foundation

/// Evaluation outcome of a single `verify_state` predicate.
public enum PredicateStatus: String, Equatable {
    case satisfied
    case unsatisfied
    case unknown
}

/// Element-level assertion on a resolved `element_token`.
public enum ElementAssertion: Equatable {
    case exists(Bool)
    case enabled(Bool)
    case focused(Bool)
    case selected(Bool)
    case valueEquals(String)
    case valueContains(String)
}

/// One parsed predicate from `verify_state.expect`.
public enum StatePredicate: Equatable {
    case element(token: String, assertion: ElementAssertion)
    case textPresent(String)
    case textAbsent(String)
    case windowTitleContains(String)
    case focusedRole(String)
}

/// Result of evaluating one predicate.
public struct PredicateEvaluation: Equatable {
    public var index: Int
    public var predicateJSON: JSONValue
    public var summary: String
    public var status: PredicateStatus
    public var actual: JSONValue?

    public init(index: Int, predicateJSON: JSONValue, summary: String, status: PredicateStatus, actual: JSONValue? = nil) {
        self.index = index
        self.predicateJSON = predicateJSON
        self.summary = summary
        self.status = status
        self.actual = actual
    }

    public var json: JSONValue {
        var o: [String: JSONValue] = [
            "index": .int(index),
            "predicate": predicateJSON,
            "status": .string(status.rawValue),
        ]
        if let actual { o["actual"] = actual }
        return .object(o)
    }
}

/// Live element snapshot read at evaluation time.
public struct LiveElementState: Equatable {
    public var exists: Bool
    public var isSecure: Bool
    /// True when live role/subrole could not be confirmed non-secure (e.g. subrole read error); expected values
    /// must not be echoed in evaluation results.
    public var secureUncertain: Bool
    public var enabled: Bool?
    public var focused: Bool?
    public var selected: Bool?
    /// `nil` if the attribute could not be read (unsupported/error); `""` for empty string / noValue.
    public var value: String?

    public init(exists: Bool, isSecure: Bool = false, secureUncertain: Bool = false, enabled: Bool? = nil, focused: Bool? = nil,
                selected: Bool? = nil, value: String? = nil)
    {
        self.exists = exists
        self.isSecure = isSecure
        self.secureUncertain = secureUncertain
        self.enabled = enabled
        self.focused = focused
        self.selected = selected
        self.value = value
    }
}

/// Result of querying the focused element's role within the target window.
public enum FocusedRoleResult: Equatable {
    /// Confirmed focused element inside the target window with the given AXRole.
    case role(String)
    /// Confirmed no focused element inside the target window (or focus belongs to another window).
    case none
    /// Focus state or window ownership could not be determined (e.g. AX communication failure).
    case unknown
}

/// Data source for `StateVerifier`, decoupled from live AX APIs for deterministic offline unit tests.
public protocol VerifyStateSource {
    func readElement(token: String) -> LiveElementState?
    func readElement(token: String, for assertion: ElementAssertion) -> LiveElementState?
    func searchableTexts() -> (texts: [String], exhaustive: Bool)?
    func windowTitle() -> String?
    func focusedRole() -> String?
    func focusedRoleResult() -> FocusedRoleResult
}

public extension VerifyStateSource {
    func readElement(token: String, for assertion: ElementAssertion) -> LiveElementState? {
        readElement(token: token)
    }

    func focusedRoleResult() -> FocusedRoleResult {
        if let r = focusedRole() { return .role(r) }
        return .none
    }
}

/// Live macOS AX/WindowServer source for one tick of `verify_state`.
final class LiveVerifyStateSource: VerifyStateSource {
    let pid: pid_t
    let windowId: CGWindowID
    let windowInfo: WindowInfo?
    let resolvedElements: [String: ElementRef]
    let deadlineNs: UInt64?
    let maxCallTimeoutSec: Float
    let isCancelled: () -> Bool
    let enableManualAccessibilityOnWalk: Bool
    private var cachedTexts: (texts: [String], exhaustive: Bool)??
    private var cachedAxWindow: AXNode??
    private var cachedFocusedElementResult: AXAttrResult<AXNode>?

    init(
        pid: pid_t,
        windowId: CGWindowID,
        windowInfo: WindowInfo? = nil,
        resolvedElements: [String: ElementRef],
        deadlineNs: UInt64? = nil,
        maxCallTimeoutSec: Float = 0.25,
        isCancelled: @escaping () -> Bool = { Task.isCancelled },
        enableManualAccessibilityOnWalk: Bool = true
    ) {
        self.pid = pid
        self.windowId = windowId
        self.windowInfo = windowInfo
        self.resolvedElements = resolvedElements
        self.deadlineNs = deadlineNs
        self.maxCallTimeoutSec = maxCallTimeoutSec
        self.isCancelled = isCancelled
        self.enableManualAccessibilityOnWalk = enableManualAccessibilityOnWalk
    }

    private func remainingTimeoutSec() -> Float? {
        AXSafeReader.boundedTimeoutSec(
            deadlineNs: deadlineNs,
            maxTimeoutSec: maxCallTimeoutSec,
            isCancelled: isCancelled
        )
    }

    private func applyTimeout(to element: AXUIElement) -> Bool {
        AXSafeReader.applyBoundedTimeout(
            to: element,
            deadlineNs: deadlineNs,
            maxTimeoutSec: maxCallTimeoutSec,
            isCancelled: isCancelled
        )
    }

    private func axWindow() -> AXNode? {
        if let cached = cachedAxWindow { return cached }
        guard let timeout = remainingTimeoutSec() else { return nil }
        let w = ObserveTools.resolveAXWindow(
            pid: pid,
            windowId: windowId,
            windowInfo: windowInfo,
            timeoutSec: timeout
        )
        cachedAxWindow = w
        return w
    }

    private func appFocusedElementResult() -> AXAttrResult<AXNode> {
        if let cached = cachedFocusedElementResult { return cached }
        let appEl = AXUIElementCreateApplication(pid)
        guard applyTimeout(to: appEl) else {
            return .failed(.cannotComplete)
        }
        let res = AXSafeReader.readNode(AXNode(appEl), kAXFocusedUIElementAttribute)
        cachedFocusedElementResult = res
        return res
    }

    private func appFocusedMatches(_ target: AXNode) -> Bool? {
        switch appFocusedElementResult() {
        case .value(let appFocused):
            return CFEqual(appFocused.element, target.element)
        case .missing, .failed, .elementGone:
            // Do not fabricate `false` when focus cannot be read from either the element or the app.
            return nil
        }
    }

    func readElement(token: String) -> LiveElementState? {
        readElement(token: token, needsEnabled: true, needsFocused: true, needsSelected: true, needsValue: true)
    }

    func readElement(token: String, for assertion: ElementAssertion) -> LiveElementState? {
        switch assertion {
        case .exists:
            return readElement(token: token, needsEnabled: false, needsFocused: false, needsSelected: false, needsValue: false)
        case .enabled:
            return readElement(token: token, needsEnabled: true, needsFocused: false, needsSelected: false, needsValue: false)
        case .focused:
            return readElement(token: token, needsEnabled: false, needsFocused: true, needsSelected: false, needsValue: false)
        case .selected:
            return readElement(token: token, needsEnabled: false, needsFocused: false, needsSelected: true, needsValue: false)
        case .valueEquals, .valueContains:
            return readElement(token: token, needsEnabled: false, needsFocused: false, needsSelected: false, needsValue: true)
        }
    }

    private func readElement(
        token: String,
        needsEnabled: Bool,
        needsFocused: Bool,
        needsSelected: Bool,
        needsValue: Bool
    ) -> LiveElementState? {
        guard let ref = resolvedElements[token] else { return nil }
        let node = ref.node
        guard applyTimeout(to: node.element) else { return nil }

        let roleRes = AXSafeReader.readRole(node)
        switch roleRes {
        case .elementGone:
            return LiveElementState(exists: false, isSecure: ref.isSecureField)
        case .failed:
            return nil
        case .value, .missing:
            break
        }

        // Only query subrole when we might read value (or to detect live switch to AXSecureTextField).
        let subroleRes: AXAttrResult<String>
        if needsValue {
            guard applyTimeout(to: node.element) else { return nil }
            subroleRes = AXSafeReader.readSubrole(node)
        } else {
            subroleRes = .missing(.noValue)
        }

        let enabledRes: AXAttrResult<Bool>
        if needsEnabled {
            guard applyTimeout(to: node.element) else { return nil }
            enabledRes = AXSafeReader.readBool(node, kAXEnabledAttribute)
        } else {
            enabledRes = .missing(.noValue)
        }

        let directFocusedRes: AXAttrResult<Bool>
        let appMatches: Bool?
        if needsFocused {
            guard applyTimeout(to: node.element) else { return nil }
            directFocusedRes = AXSafeReader.readBool(node, kAXFocusedAttribute)
            if case .missing = directFocusedRes {
                appMatches = appFocusedMatches(node)
            } else {
                appMatches = nil
            }
        } else {
            directFocusedRes = .missing(.noValue)
            appMatches = nil
        }

        let selectedRes: AXAttrResult<Bool>
        if needsSelected {
            guard applyTimeout(to: node.element) else { return nil }
            selectedRes = AXSafeReader.readBool(node, kAXSelectedAttribute)
        } else {
            selectedRes = .missing(.noValue)
        }

        // Never query kAXValueAttribute unless value is needed AND live+snapshot secure check allows it.
        let valueRes: AXAttrResult<String>?
        if needsValue {
            let access = AXSafeReader.classifySecureAccess(
                snapshotIsSecure: ref.isSecureField,
                role: roleRes,
                subrole: subroleRes
            )
            if access == .allowed {
                guard applyTimeout(to: node.element) else { return nil }
                valueRes = AXSafeReader.readString(node, kAXValueAttribute)
            } else {
                valueRes = nil
            }
        } else {
            valueRes = nil
        }

        return StateVerifier.buildLiveElementState(
            snapshotIsSecure: ref.isSecureField,
            role: roleRes,
            subrole: subroleRes,
            enabled: enabledRes,
            directFocused: directFocusedRes,
            appFocusedMatches: appMatches,
            selected: selectedRes,
            value: valueRes
        )
    }

    func searchableTexts() -> (texts: [String], exhaustive: Bool)? {
        if let cached = cachedTexts { return cached }
        guard remainingTimeoutSec() != nil else { return nil }
        guard let win = axWindow() else {
            cachedTexts = .some(nil)
            return nil
        }
        if enableManualAccessibilityOnWalk {
            AXSafeReader.enableManualAccessibility(
                pid: pid,
                deadlineNs: deadlineNs,
                maxTimeoutSec: maxCallTimeoutSec,
                isCancelled: isCancelled
            )
        }
        let res = AXTreeWalker.collectSearchableTexts(
            root: LiveAXNodeSource(
                win,
                includeActions: false,
                deadlineNs: deadlineNs,
                maxCallTimeoutSec: maxCallTimeoutSec,
                isCancelled: isCancelled
            ),
            maxNodes: 2000,
            deadlineNs: deadlineNs,
            isCancelled: isCancelled
        )
        cachedTexts = res
        return res
    }

    func windowTitle() -> String? {
        guard remainingTimeoutSec() != nil else { return nil }
        if AXPermission.trusted, let win = axWindow(), applyTimeout(to: win.element) {
            switch AXSafeReader.readString(win, kAXTitleAttribute) {
            case .value(let t):
                if !t.isEmpty { return t }
                if ScreenCapture.hasScreenRecordingPermission, let wsTitle = WindowList.find(windowId: windowId)?.title, !wsTitle.isEmpty {
                    return wsTitle
                }
                return t
            case .missing:
                if ScreenCapture.hasScreenRecordingPermission, let wsTitle = WindowList.find(windowId: windowId)?.title {
                    return wsTitle
                }
                return ""
            case .failed, .elementGone:
                // AX failed: fall back to WindowServer title only if Screen Recording allows reading it; otherwise unknown.
                if ScreenCapture.hasScreenRecordingPermission {
                    return WindowList.find(windowId: windowId)?.title
                }
                return nil
            }
        }
        if ScreenCapture.hasScreenRecordingPermission {
            return WindowList.find(windowId: windowId)?.title
        }
        return nil
    }

    func focusedRole() -> String? {
        if case .role(let r) = focusedRoleResult() { return r }
        return nil
    }

    /// Checks whether `candidateWindow` matches the target `(pid, windowId)`.
    private func matchesTargetWindow(_ candidateWindow: AXNode, targetAxWin: AXNode?) -> Bool? {
        let sameEl = targetAxWin.map { CFEqual(candidateWindow.element, $0.element) } ?? false
        return StateVerifier.classifyWindowOwnership(
            elementPid: candidateWindow.pid,
            targetPid: pid,
            elementWindowId: candidateWindow.windowID,
            targetWindowId: windowId,
            isSameAXWindow: sameEl
        )
    }

    /// Confirms whether a focused AX element belongs to the target `(pid, windowId)`.
    /// Returns `true` if confirmed inside target window, `false` if confirmed in another window/process,
    /// or `nil` if ownership cannot be determined.
    private func verifyElementInTargetWindow(_ element: AXNode, targetAxWin: AXNode?) -> Bool? {
        let elPid = element.pid
        if elPid != 0 && elPid != pid { return false }
        guard applyTimeout(to: element.element) else { return nil }

        // 1. Direct kAXWindowAttribute on the focused element.
        switch AXSafeReader.readNode(element, kAXWindowAttribute) {
        case .value(let winNode):
            return matchesTargetWindow(winNode, targetAxWin: targetAxWin)
        case .failed, .elementGone:
            return nil
        case .missing:
            break
        }

        // 2. The focused element itself might be an AXWindow.
        if let sameEl = targetAxWin.map({ CFEqual(element.element, $0.element) }), sameEl {
            return true
        }
        let directWinId = element.windowID
        if directWinId != 0 {
            return directWinId == windowId
        }

        // 3. Walk up parents (bounded depth) to find an owning AXWindow.
        var cur = element
        for _ in 0 ..< 32 {
            guard applyTimeout(to: cur.element) else { return nil }
            switch AXSafeReader.readNode(cur, kAXParentAttribute) {
            case .value(let parent):
                if let targetAxWin, CFEqual(parent.element, targetAxWin.element) {
                    return true
                }
                let pWinId = parent.windowID
                if pWinId != 0 {
                    return pWinId == windowId
                }
                guard applyTimeout(to: parent.element) else { return nil }
                switch AXSafeReader.readString(parent, kAXRoleAttribute) {
                case .value(kAXWindowRole):
                    return matchesTargetWindow(parent, targetAxWin: targetAxWin)
                case .failed, .elementGone:
                    return nil
                case .value, .missing:
                    cur = parent
                }
            case .failed, .elementGone:
                return nil
            case .missing:
                // Reached top without finding an AXWindow (e.g. menu bar / non-window element).
                let appEl = AXUIElementCreateApplication(pid)
                if applyTimeout(to: appEl),
                   case .value(let focusedWin) = AXSafeReader.readNode(AXNode(appEl), kAXFocusedWindowAttribute)
                {
                    let fwId = focusedWin.windowID
                    if fwId != 0 && fwId != windowId {
                        return false
                    }
                }
                return nil
            }
        }
        return nil
    }

    private func readRoleOutcome(of focused: AXNode) -> FocusedRoleResult {
        guard applyTimeout(to: focused.element) else { return .unknown }
        switch AXSafeReader.readString(focused, kAXRoleAttribute) {
        case .value(let r):
            return r.isEmpty ? .none : .role(r)
        case .missing:
            return .none
        case .failed, .elementGone:
            return .unknown
        }
    }

    func focusedRoleResult() -> FocusedRoleResult {
        guard remainingTimeoutSec() != nil else { return .unknown }
        let targetAxWin = axWindow()

        switch appFocusedElementResult() {
        case .failed, .elementGone:
            return .unknown
        case .value(let focused):
            switch verifyElementInTargetWindow(focused, targetAxWin: targetAxWin) {
            case true?:
                return readRoleOutcome(of: focused)
            case false?:
                // Focus belongs to another window of this app (or another process); target window has no focus.
                return .none
            case nil:
                return .unknown
            }
        case .missing:
            guard let win = targetAxWin else { return .unknown }
            guard applyTimeout(to: win.element) else { return .unknown }
            switch AXSafeReader.readNode(win, kAXFocusedUIElementAttribute) {
            case .value(let focused):
                switch verifyElementInTargetWindow(focused, targetAxWin: win) {
                case true?:
                    return readRoleOutcome(of: focused)
                case false?:
                    return .none
                case nil:
                    return .unknown
                }
            case .missing:
                return .none
            case .failed, .elementGone:
                return .unknown
            }
        }
    }
}

public enum StateVerifier {
    /// Builds a `LiveElementState` from classified AX attribute reads, distinguishing destroyed elements
    /// (`.elementGone`), missing attributes (`.missing`), and communication failures (`.failed` -> `nil`/`unknown`).
    public static func buildLiveElementState(
        snapshotIsSecure: Bool,
        role: AXAttrResult<String>,
        subrole: AXAttrResult<String>,
        enabled: AXAttrResult<Bool>,
        directFocused: AXAttrResult<Bool>,
        appFocusedMatches: Bool?,
        selected: AXAttrResult<Bool>,
        value: AXAttrResult<String>?
    ) -> LiveElementState? {
        switch role {
        case .elementGone:
            return LiveElementState(exists: false, isSecure: snapshotIsSecure)
        case .failed:
            return nil
        case .value, .missing:
            break
        }

        let secureAccess = AXSafeReader.classifySecureAccess(
            snapshotIsSecure: snapshotIsSecure,
            role: role,
            subrole: subrole
        )
        let isSecure = (secureAccess == .secure)

        // If any subsequent read discovered the element was destroyed, report exists=false.
        if case .elementGone = subrole { return LiveElementState(exists: false, isSecure: isSecure) }
        if case .elementGone = enabled { return LiveElementState(exists: false, isSecure: isSecure) }
        if case .elementGone = directFocused { return LiveElementState(exists: false, isSecure: isSecure) }
        if case .elementGone = selected { return LiveElementState(exists: false, isSecure: isSecure) }
        if let value, case .elementGone = value { return LiveElementState(exists: false, isSecure: isSecure) }

        let enabledVal: Bool? = enabled.valueOrNil
        let selectedVal: Bool? = selected.valueOrNil
        let focusedVal: Bool?
        switch directFocused {
        case .value(let b):
            focusedVal = b
        case .missing:
            focusedVal = appFocusedMatches
        case .failed, .elementGone:
            focusedVal = nil
        }

        let valueVal: String?
        if secureAccess != .allowed {
            valueVal = nil
        } else if let value {
            switch value {
            case .value(let s):
                valueVal = s
            case .missing(.noValue):
                valueVal = ""
            case .missing, .failed, .elementGone:
                valueVal = nil
            }
        } else {
            valueVal = nil
        }

        return LiveElementState(
            exists: true,
            isSecure: isSecure,
            secureUncertain: secureAccess == .uncertain,
            enabled: enabledVal,
            focused: focusedVal,
            selected: selectedVal,
            value: valueVal
        )
    }

    /// Pure helper deciding whether a focused element's owning window matches `(targetPid, targetWindowId)`.
    /// Returns `true` when confirmed same window, `false` when confirmed different process/window, `nil` when uncertain.
    public static func classifyWindowOwnership(
        elementPid: pid_t,
        targetPid: pid_t,
        elementWindowId: CGWindowID,
        targetWindowId: CGWindowID,
        isSameAXWindow: Bool
    ) -> Bool? {
        if elementPid != 0 && elementPid != targetPid {
            return false
        }
        if isSameAXWindow {
            return true
        }
        if elementWindowId != 0 {
            return elementWindowId == targetWindowId
        }
        return nil
    }

    /// Redacts sensitive expected values on `value_equals` / `value_contains` predicates for secure fields.
    public static func redactPredicate(
        raw: JSONValue,
        token: String,
        assertion: ElementAssertion
    ) -> (raw: JSONValue, summary: String) {
        switch assertion {
        case .valueEquals:
            var obj = raw.objectValue ?? [:]
            obj["value_equals"] = .string("<redacted>")
            return (.object(obj), "\(token) value_equals=<redacted>")
        case .valueContains:
            var obj = raw.objectValue ?? [:]
            obj["value_contains"] = .string("<redacted>")
            return (.object(obj), "\(token) value_contains=<redacted>")
        case .exists, .enabled, .focused, .selected:
            return (raw, "\(token)")
        }
    }

    /// Parses one predicate JSON object from `verify_state.expect`.
    public static func parsePredicate(_ value: JSONValue, at index: Int) throws -> (predicate: StatePredicate, summary: String) {
        guard let obj = value.objectValue else {
            throw ToolError.invalid("expect[\(index)] must be an object")
        }
        let args = ToolArgs(obj)

        if let token = try args.string("element_token") {
            var assertions: [(ElementAssertion, String)] = []
            if let b = try args.bool("exists") {
                assertions.append((.exists(b), "\(token) exists=\(b)"))
            }
            if let b = try args.bool("enabled") {
                assertions.append((.enabled(b), "\(token) enabled=\(b)"))
            }
            if let b = try args.bool("focused") {
                assertions.append((.focused(b), "\(token) focused=\(b)"))
            }
            if let b = try args.bool("selected") {
                assertions.append((.selected(b), "\(token) selected=\(b)"))
            }
            if let s = try args.string("value_equals") {
                assertions.append((.valueEquals(s), "\(token) value_equals=\(TreeFormatter.quote(s))"))
            }
            if let s = try args.string("value_contains") {
                assertions.append((.valueContains(s), "\(token) value_contains=\(TreeFormatter.quote(s))"))
            }
            guard assertions.count == 1 else {
                if assertions.isEmpty {
                    throw ToolError.invalid("expect[\(index)] with element_token needs one of: exists, enabled, focused, selected, value_equals, value_contains")
                }
                throw ToolError.invalid("expect[\(index)] must specify only one assertion per predicate object")
            }
            return (.element(token: token, assertion: assertions[0].0), assertions[0].1)
        }

        var kinds: [(StatePredicate, String)] = []
        if let s = try args.string("text_present") {
            guard !s.isEmpty else { throw ToolError.invalid("expect[\(index)].text_present cannot be empty") }
            kinds.append((.textPresent(s), "text_present=\(TreeFormatter.quote(s))"))
        }
        if let s = try args.string("text_absent") {
            guard !s.isEmpty else { throw ToolError.invalid("expect[\(index)].text_absent cannot be empty") }
            kinds.append((.textAbsent(s), "text_absent=\(TreeFormatter.quote(s))"))
        }
        if let s = try args.string("window_title_contains") {
            guard !s.isEmpty else { throw ToolError.invalid("expect[\(index)].window_title_contains cannot be empty") }
            kinds.append((.windowTitleContains(s), "window_title_contains=\(TreeFormatter.quote(s))"))
        }
        if let s = try args.string("focused_role") {
            guard !s.isEmpty else { throw ToolError.invalid("expect[\(index)].focused_role cannot be empty") }
            kinds.append((.focusedRole(s), "focused_role=\(TreeFormatter.quote(s))"))
        }

        guard kinds.count == 1 else {
            if kinds.isEmpty {
                throw ToolError.invalid("expect[\(index)] has no recognized predicate key")
            }
            throw ToolError.invalid("expect[\(index)] must specify only one predicate form")
        }
        return kinds[0]
    }

    /// Evaluates one predicate against `source`.
    public static func evaluate(
        _ predicate: StatePredicate,
        index: Int,
        raw: JSONValue,
        summary: String,
        source: VerifyStateSource
    ) -> PredicateEvaluation {
        switch predicate {
        case .element(let token, let assertion):
            guard let state = source.readElement(token: token, for: assertion) else {
                return PredicateEvaluation(index: index, predicateJSON: raw, summary: summary, status: .unknown)
            }
            switch assertion {
            case .exists(let expected):
                let ok = (state.exists == expected)
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: ok ? .satisfied : .unsatisfied, actual: .bool(state.exists)
                )
            case .enabled(let expected):
                guard state.exists, let actual = state.enabled else {
                    return PredicateEvaluation(
                        index: index, predicateJSON: raw, summary: summary,
                        status: .unknown, actual: state.exists ? nil : .string("element_gone")
                    )
                }
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: (actual == expected) ? .satisfied : .unsatisfied, actual: .bool(actual)
                )
            case .focused(let expected):
                guard state.exists, let actual = state.focused else {
                    return PredicateEvaluation(
                        index: index, predicateJSON: raw, summary: summary,
                        status: .unknown, actual: state.exists ? nil : .string("element_gone")
                    )
                }
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: (actual == expected) ? .satisfied : .unsatisfied, actual: .bool(actual)
                )
            case .selected(let expected):
                guard state.exists, let actual = state.selected else {
                    return PredicateEvaluation(
                        index: index, predicateJSON: raw, summary: summary,
                        status: .unknown, actual: state.exists ? nil : .string("element_gone")
                    )
                }
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: (actual == expected) ? .satisfied : .unsatisfied, actual: .bool(actual)
                )
            case .valueEquals(let expected):
                if state.isSecure {
                    let redacted = redactPredicate(raw: raw, token: token, assertion: assertion)
                    return PredicateEvaluation(
                        index: index, predicateJSON: redacted.raw, summary: redacted.summary,
                        status: .unknown, actual: .string("<redacted>")
                    )
                }
                if state.secureUncertain {
                    let redacted = redactPredicate(raw: raw, token: token, assertion: assertion)
                    return PredicateEvaluation(
                        index: index, predicateJSON: redacted.raw, summary: redacted.summary,
                        status: .unknown, actual: nil
                    )
                }
                guard state.exists, let actual = state.value else {
                    return PredicateEvaluation(
                        index: index, predicateJSON: raw, summary: summary,
                        status: .unknown, actual: state.exists ? nil : .string("element_gone")
                    )
                }
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: (actual == expected) ? .satisfied : .unsatisfied, actual: .string(actual)
                )
            case .valueContains(let needle):
                if state.isSecure {
                    let redacted = redactPredicate(raw: raw, token: token, assertion: assertion)
                    return PredicateEvaluation(
                        index: index, predicateJSON: redacted.raw, summary: redacted.summary,
                        status: .unknown, actual: .string("<redacted>")
                    )
                }
                if state.secureUncertain {
                    let redacted = redactPredicate(raw: raw, token: token, assertion: assertion)
                    return PredicateEvaluation(
                        index: index, predicateJSON: redacted.raw, summary: redacted.summary,
                        status: .unknown, actual: nil
                    )
                }
                guard state.exists, let actual = state.value else {
                    return PredicateEvaluation(
                        index: index, predicateJSON: raw, summary: summary,
                        status: .unknown, actual: state.exists ? nil : .string("element_gone")
                    )
                }
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: actual.contains(needle) ? .satisfied : .unsatisfied, actual: .string(actual)
                )
            }

        case .textPresent(let needle):
            guard let search = source.searchableTexts() else {
                return PredicateEvaluation(index: index, predicateJSON: raw, summary: summary, status: .unknown)
            }
            let q = needle.lowercased()
            if let hit = search.texts.first(where: { $0.lowercased().contains(q) }) {
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: .satisfied, actual: .string(TreeFormatter.truncateValue(hit))
                )
            }
            return PredicateEvaluation(
                index: index, predicateJSON: raw, summary: summary,
                status: search.exhaustive ? .unsatisfied : .unknown
            )

        case .textAbsent(let needle):
            guard let search = source.searchableTexts() else {
                return PredicateEvaluation(index: index, predicateJSON: raw, summary: summary, status: .unknown)
            }
            let q = needle.lowercased()
            if let hit = search.texts.first(where: { $0.lowercased().contains(q) }) {
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: .unsatisfied, actual: .string(TreeFormatter.truncateValue(hit))
                )
            }
            return PredicateEvaluation(
                index: index, predicateJSON: raw, summary: summary,
                status: search.exhaustive ? .satisfied : .unknown
            )

        case .windowTitleContains(let needle):
            guard let title = source.windowTitle() else {
                return PredicateEvaluation(index: index, predicateJSON: raw, summary: summary, status: .unknown)
            }
            let ok = title.localizedCaseInsensitiveContains(needle)
            return PredicateEvaluation(
                index: index, predicateJSON: raw, summary: summary,
                status: ok ? .satisfied : .unsatisfied, actual: .string(title)
            )

        case .focusedRole(let expected):
            switch source.focusedRoleResult() {
            case .unknown:
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: .unknown
                )
            case .none:
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: .unsatisfied, actual: .null
                )
            case .role(let role):
                let ok = role.caseInsensitiveCompare(expected) == .orderedSame
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: ok ? .satisfied : .unsatisfied, actual: .string(role)
                )
            }
        }
    }

    /// Permanently redacts all value-based predicates targeting `token` in `items` so later rounds,
    /// timeouts, and read-failure branches never echo the sensitive expected value.
    public static func redactToken(
        _ token: String,
        in items: inout [(predicate: StatePredicate, raw: JSONValue, summary: String)]
    ) {
        for i in items.indices {
            if case .element(let itemToken, let assertion) = items[i].predicate, itemToken == token {
                switch assertion {
                case .valueEquals, .valueContains:
                    let redacted = redactPredicate(raw: items[i].raw, token: itemToken, assertion: assertion)
                    items[i].raw = redacted.raw
                    items[i].summary = redacted.summary
                case .exists, .enabled, .focused, .selected:
                    break
                }
            }
        }
    }

    /// Evaluates a list of parsed predicates in one pass, persisting secure-field redaction into `items`
    /// and `knownSecureTokens` whenever any predicate observes a secure field.
    public static func evaluateAll(
        updating items: inout [(predicate: StatePredicate, raw: JSONValue, summary: String)],
        knownSecureTokens: inout Set<String>,
        source: VerifyStateSource,
        shouldStop: () -> Bool = { false }
    ) -> (satisfied: Bool, results: [PredicateEvaluation]) {
        for token in knownSecureTokens {
            redactToken(token, in: &items)
        }
        var results: [PredicateEvaluation] = []
        results.reserveCapacity(items.count)
        for idx in items.indices {
            let item = items[idx]
            if shouldStop() {
                results.append(PredicateEvaluation(index: idx, predicateJSON: item.raw, summary: item.summary, status: .unknown))
                continue
            }
            if case .element(let token, let assertion) = item.predicate {
                if knownSecureTokens.contains(token) {
                    switch assertion {
                    case .valueEquals, .valueContains:
                        let redacted = redactPredicate(raw: item.raw, token: token, assertion: assertion)
                        items[idx].raw = redacted.raw
                        items[idx].summary = redacted.summary
                        results.append(PredicateEvaluation(
                            index: idx,
                            predicateJSON: redacted.raw,
                            summary: redacted.summary,
                            status: .unknown,
                            actual: .string("<redacted>")
                        ))
                        continue
                    case .exists, .enabled, .focused, .selected:
                        break
                    }
                }
                guard let state = source.readElement(token: token, for: assertion) else {
                    results.append(PredicateEvaluation(index: idx, predicateJSON: item.raw, summary: item.summary, status: .unknown))
                    continue
                }
                if state.isSecure {
                    knownSecureTokens.insert(token)
                    redactToken(token, in: &items)
                }
                let updatedItem = items[idx]
                let eval = evaluateElement(
                    token: token,
                    assertion: assertion,
                    state: state,
                    index: idx,
                    raw: updatedItem.raw,
                    summary: updatedItem.summary
                )
                results.append(eval)
            } else {
                results.append(evaluate(item.predicate, index: idx, raw: item.raw, summary: item.summary, source: source))
            }
        }
        let allSatisfied = !results.isEmpty && results.allSatisfy { $0.status == .satisfied }
        return (allSatisfied, results)
    }

    private static func evaluateElement(
        token: String,
        assertion: ElementAssertion,
        state: LiveElementState,
        index: Int,
        raw: JSONValue,
        summary: String
    ) -> PredicateEvaluation {
        switch assertion {
        case .exists(let expected):
            let ok = (state.exists == expected)
            return PredicateEvaluation(
                index: index, predicateJSON: raw, summary: summary,
                status: ok ? .satisfied : .unsatisfied, actual: .bool(state.exists)
            )
        case .enabled(let expected):
            guard state.exists, let actual = state.enabled else {
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: .unknown, actual: state.exists ? nil : .string("element_gone")
                )
            }
            return PredicateEvaluation(
                index: index, predicateJSON: raw, summary: summary,
                status: (actual == expected) ? .satisfied : .unsatisfied, actual: .bool(actual)
            )
        case .focused(let expected):
            guard state.exists, let actual = state.focused else {
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: .unknown, actual: state.exists ? nil : .string("element_gone")
                )
            }
            return PredicateEvaluation(
                index: index, predicateJSON: raw, summary: summary,
                status: (actual == expected) ? .satisfied : .unsatisfied, actual: .bool(actual)
            )
        case .selected(let expected):
            guard state.exists, let actual = state.selected else {
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: .unknown, actual: state.exists ? nil : .string("element_gone")
                )
            }
            return PredicateEvaluation(
                index: index, predicateJSON: raw, summary: summary,
                status: (actual == expected) ? .satisfied : .unsatisfied, actual: .bool(actual)
            )
        case .valueEquals(let expected):
            if state.isSecure {
                let redacted = redactPredicate(raw: raw, token: token, assertion: assertion)
                return PredicateEvaluation(
                    index: index, predicateJSON: redacted.raw, summary: redacted.summary,
                    status: .unknown, actual: .string("<redacted>")
                )
            }
            if state.secureUncertain {
                let redacted = redactPredicate(raw: raw, token: token, assertion: assertion)
                return PredicateEvaluation(
                    index: index, predicateJSON: redacted.raw, summary: redacted.summary,
                    status: .unknown, actual: nil
                )
            }
            guard state.exists, let actual = state.value else {
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: .unknown, actual: state.exists ? nil : .string("element_gone")
                )
            }
            return PredicateEvaluation(
                index: index, predicateJSON: raw, summary: summary,
                status: (actual == expected) ? .satisfied : .unsatisfied, actual: .string(actual)
            )
        case .valueContains(let needle):
            if state.isSecure {
                let redacted = redactPredicate(raw: raw, token: token, assertion: assertion)
                return PredicateEvaluation(
                    index: index, predicateJSON: redacted.raw, summary: redacted.summary,
                    status: .unknown, actual: .string("<redacted>")
                )
            }
            if state.secureUncertain {
                let redacted = redactPredicate(raw: raw, token: token, assertion: assertion)
                return PredicateEvaluation(
                    index: index, predicateJSON: redacted.raw, summary: redacted.summary,
                    status: .unknown, actual: nil
                )
            }
            guard state.exists, let actual = state.value else {
                return PredicateEvaluation(
                    index: index, predicateJSON: raw, summary: summary,
                    status: .unknown, actual: state.exists ? nil : .string("element_gone")
                )
            }
            return PredicateEvaluation(
                index: index, predicateJSON: raw, summary: summary,
                status: actual.contains(needle) ? .satisfied : .unsatisfied, actual: .string(actual)
            )
        }
    }

    /// Evaluates a list of parsed predicates in one pass, stopping early with `.unknown` when `shouldStop()` triggers.
    public static func evaluateAll(
        _ items: [(predicate: StatePredicate, raw: JSONValue, summary: String)],
        source: VerifyStateSource,
        shouldStop: () -> Bool = { false }
    ) -> (satisfied: Bool, results: [PredicateEvaluation]) {
        var mutable = items
        var secureTokens: Set<String> = []
        return evaluateAll(updating: &mutable, knownSecureTokens: &secureTokens, source: source, shouldStop: shouldStop)
    }

    /// Multi-round evaluation loop shared by `verify_state` and offline tests; ensures any dynamically
    /// discovered secure field stays permanently redacted across subsequent rounds, read failures, and timeouts.
    public static func evaluatePolling(
        _ items: [(predicate: StatePredicate, raw: JSONValue, summary: String)],
        initialSecureTokens: Set<String> = [],
        timeoutMs: Int,
        pollIntervalNs: UInt64 = 150_000_000,
        makeSource: (UInt64?) -> VerifyStateSource,
        nowNs: () -> UInt64 = { DispatchTime.now().uptimeNanoseconds },
        isCancelled: () -> Bool = { Task.isCancelled },
        sleep: (UInt64) async throws -> Void = { try await Task.sleep(nanoseconds: $0) }
    ) async throws -> (satisfied: Bool, results: [PredicateEvaluation]) {
        var mutable = items
        var secureTokens = initialSecureTokens
        for token in secureTokens {
            redactToken(token, in: &mutable)
        }
        let start = nowNs()
        let deadlineNs: UInt64? = (timeoutMs > 0) ? (start &+ UInt64(timeoutMs) * 1_000_000) : nil

        var evaluation: (satisfied: Bool, results: [PredicateEvaluation])
        while true {
            if isCancelled() {
                throw ToolError("user_aborted", "verify_state cancelled")
            }
            let source = makeSource(deadlineNs)
            evaluation = evaluateAll(updating: &mutable, knownSecureTokens: &secureTokens, source: source) {
                if isCancelled() { return true }
                if let deadlineNs, nowNs() >= deadlineNs { return true }
                return false
            }
            if isCancelled() {
                throw ToolError("user_aborted", "verify_state cancelled")
            }
            if evaluation.satisfied || timeoutMs == 0 { break }
            guard let deadlineNs else { break }
            let now = nowNs()
            if now >= deadlineNs { break }
            let remaining = deadlineNs - now
            do {
                try await sleep(min(pollIntervalNs, remaining))
            } catch is CancellationError {
                throw ToolError("user_aborted", "verify_state cancelled")
            }
        }
        return evaluation
    }

    /// Formats the compact text output for `verify_state`.
    public static func formatText(satisfied: Bool, results: [PredicateEvaluation]) -> String {
        let okCount = results.filter { $0.status == .satisfied }.count
        if satisfied {
            return "satisfied (\(okCount)/\(results.count))"
        }
        var lines = ["unsatisfied (\(okCount)/\(results.count))"]
        for r in results where r.status != .satisfied {
            var line = "- [\(r.index)] \(r.summary): \(r.status.rawValue)"
            if let actual = r.actual {
                line += " (actual=\(actual.serialized()))"
            }
            lines.append(line)
        }
        return lines.joined(separator: "\n")
    }
}
