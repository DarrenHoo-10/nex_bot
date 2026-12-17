import AppKit
import ApplicationServices
import Foundation

extension ElementRef {
    /// Local secure-field check covering both subrole and role (mirrors `AXNode.isSecure`).
    var isSecureField: Bool {
        subrole == "AXSecureTextField" || role == "AXSecureTextField"
    }
}

/// Result of reading one Accessibility attribute with error classification.
public enum AXAttrResult<T> {
    case value(T)
    /// Attribute is unsupported on this element or explicitly has no value.
    case missing(AXError)
    /// The underlying AXUIElement has been destroyed (`kAXErrorInvalidUIElement`).
    case elementGone
    /// Communication failure (e.g. `.cannotComplete`, `.apiDisabled`), timeout, or unexpected value type.
    case failed(AXError)

    public var valueOrNil: T? {
        if case .value(let v) = self { return v }
        return nil
    }

    /// True when reading failed due to communication/system error or element destruction (not benign missing).
    public var isReadError: Bool {
        switch self {
        case .failed, .elementGone: return true
        case .value, .missing: return false
        }
    }
}

extension AXAttrResult: Equatable where T: Equatable {}

/// Decision on whether reading `kAXValueAttribute` is safe with respect to password/secure fields.
public enum SecureValueAccess: Equatable {
    /// Confirmed secure text field (from snapshot metadata or live role/subrole). Never read `AXValue`.
    case secure
    /// Live role/subrole could not be reliably confirmed (e.g. communication failure). Skip `AXValue`.
    case uncertain
    /// Confirmed non-secure element; safe to read `AXValue`.
    case allowed
}

/// Shared Accessibility reading helpers for the Observe area: error classification,
/// unified secure-field guarding, and deadline-bounded messaging timeouts.
public enum AXSafeReader {
    public static let minMessagingTimeoutSec: Float = 0.05

    /// Classifies an `AXError` into `.elementGone`, `.missing` (unsupported / noValue), or `.failed`.
    public static func classifyError<T>(_ error: AXError) -> AXAttrResult<T> {
        switch error {
        case .invalidUIElement:
            return .elementGone
        case .cannotComplete, .apiDisabled:
            // Only these mean "could not talk to the app": the answer is unknown, not absent.
            return .failed(error)
        default:
            // attributeUnsupported, noValue, and the generic kAXErrorFailure / illegalArgument many apps return for
            // attributes they simply do not implement. Treating those as failures made every real window look
            // incompletely searched, so text_present misses became `unknown` instead of `unsatisfied`.
            return .missing(error)
        }
    }

    /// Unified secure-field check combining snapshot metadata and live `role`/`subrole` reads.
    /// Never allows reading `AXValue` when secure or when role/subrole could not be confirmed.
    /// For `subrole`, ONLY an explicit non-secure value or a normal missing attribute
    /// (`.attributeUnsupported` / `.noValue`) permits reading `AXValue`; any other error (including generic
    /// `.failure` / `.illegalArgument` / `.notImplemented`) returns `.uncertain`.
    public static func classifySecureAccess(
        snapshotIsSecure: Bool,
        role: AXAttrResult<String>,
        subrole: AXAttrResult<String>
    ) -> SecureValueAccess {
        if snapshotIsSecure { return .secure }
        if case .value(let r) = role, r == "AXSecureTextField" { return .secure }
        if case .value(let s) = subrole, s == "AXSecureTextField" { return .secure }

        // Require a confirmed non-empty live role before reading AXValue.
        guard case .value(let r) = role, !r.isEmpty else {
            return .uncertain
        }
        // Subrole must be explicitly non-secure or cleanly unsupported/noValue.
        switch subrole {
        case .value:
            return .allowed
        case .missing(let err):
            switch err {
            case .attributeUnsupported, .noValue:
                return .allowed
            default:
                return .uncertain
            }
        case .failed, .elementGone:
            return .uncertain
        }
    }

    /// Extracts an embedded `AXError` from an `AXUIElementCopyMultipleAttributeValues` entry.
    public static func extractAXError(_ obj: AnyObject) -> AXError? {
        guard CFGetTypeID(obj) == AXValueGetTypeID() else { return nil }
        let axVal = obj as! AXValue
        let kind = AXValueGetType(axVal)
        if kind == .axError {
            var err = AXError.failure
            if AXValueGetValue(axVal, .axError, &err) {
                return err
            }
            return .failure
        }
        if kind == .illegal {
            return .failure
        }
        return nil
    }

    public static func decodeString(_ obj: AnyObject?) -> AXAttrResult<String> {
        guard let obj else { return .missing(.noValue) }
        if let err = extractAXError(obj) { return classifyError(err) }
        if let s = obj as? String { return .value(s) }
        if let n = obj as? NSNumber { return .value(n.stringValue) }
        if let a = obj as? NSAttributedString { return .value(a.string) }
        return .missing(.noValue)  // NSNull or a non-text value: nothing to read, not a communication failure
    }

    /// Strict decoder for `kAXRoleAttribute` and `kAXSubroleAttribute` used in secure-field classification:
    /// preserves exact `AXError` values and treats unexpected non-string types as `.failed(.illegalArgument)`
    /// rather than benign `.missing(.noValue)`.
    public static func decodeRoleOrSubrole(_ obj: AnyObject?) -> AXAttrResult<String> {
        guard let obj else { return .missing(.noValue) }
        if obj is NSNull { return .missing(.noValue) }
        if let err = extractAXError(obj) { return classifyError(err) }
        if let s = obj as? String { return .value(s) }
        return .failed(.illegalArgument)
    }

    public static func readRole(_ node: AXNode) -> AXAttrResult<String> {
        var raw: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(node.element, kAXRoleAttribute as CFString, &raw)
        guard err == .success else { return classifyError(err) }
        return decodeRoleOrSubrole(raw)
    }

    public static func readSubrole(_ node: AXNode) -> AXAttrResult<String> {
        var raw: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(node.element, kAXSubroleAttribute as CFString, &raw)
        guard err == .success else { return classifyError(err) }
        return decodeRoleOrSubrole(raw)
    }

    public static func decodeBool(_ obj: AnyObject?) -> AXAttrResult<Bool> {
        guard let obj else { return .missing(.noValue) }
        if let err = extractAXError(obj) { return classifyError(err) }
        if let b = obj as? Bool { return .value(b) }
        if let n = obj as? NSNumber { return .value(n.boolValue) }
        return .missing(.noValue)
    }

    public static func decodeNode(_ obj: AnyObject?) -> AXAttrResult<AXNode> {
        guard let obj else { return .missing(.noValue) }
        if let err = extractAXError(obj) { return classifyError(err) }
        if CFGetTypeID(obj) == AXUIElementGetTypeID() {
            return .value(AXNode(obj as! AXUIElement))
        }
        return .failed(.failure)
    }

    public static func decodeNodes(_ obj: AnyObject?) -> AXAttrResult<[AXNode]> {
        guard let obj else { return .missing(.noValue) }
        if let err = extractAXError(obj) { return classifyError(err) }
        guard let arr = obj as? [AnyObject] else { return .failed(.failure) }
        let nodes = arr.compactMap { v in
            CFGetTypeID(v) == AXUIElementGetTypeID() ? AXNode(v as! AXUIElement) : nil
        }
        return .value(nodes)
    }

    public static func decodeRect(pos: AnyObject?, size: AnyObject?) -> CGRect? {
        guard let pos, let size, extractAXError(pos) == nil, extractAXError(size) == nil,
              CFGetTypeID(pos) == AXValueGetTypeID(), CFGetTypeID(size) == AXValueGetTypeID()
        else { return nil }
        var p = CGPoint.zero
        var s = CGSize.zero
        guard AXValueGetValue(pos as! AXValue, .cgPoint, &p),
              AXValueGetValue(size as! AXValue, .cgSize, &s)
        else { return nil }
        return CGRect(origin: p, size: s)
    }

    public static func readString(_ node: AXNode, _ attr: String) -> AXAttrResult<String> {
        var raw: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(node.element, attr as CFString, &raw)
        guard err == .success else { return classifyError(err) }
        return decodeString(raw)
    }

    public static func readBool(_ node: AXNode, _ attr: String) -> AXAttrResult<Bool> {
        var raw: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(node.element, attr as CFString, &raw)
        guard err == .success else { return classifyError(err) }
        return decodeBool(raw)
    }

    public static func readNode(_ node: AXNode, _ attr: String) -> AXAttrResult<AXNode> {
        var raw: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(node.element, attr as CFString, &raw)
        guard err == .success else { return classifyError(err) }
        return decodeNode(raw)
    }

    public static func readNodes(_ node: AXNode, _ attr: String) -> AXAttrResult<[AXNode]> {
        var raw: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(node.element, attr as CFString, &raw)
        guard err == .success else { return classifyError(err) }
        return decodeNodes(raw)
    }

    /// Computes a positive bounded AX messaging timeout (in seconds) from an optional deadline.
    /// Returns `nil` when already cancelled or past `deadlineNs`.
    public static func boundedTimeoutSec(
        deadlineNs: UInt64?,
        maxTimeoutSec: Float,
        nowNs: UInt64 = DispatchTime.now().uptimeNanoseconds,
        isCancelled: () -> Bool = { Task.isCancelled }
    ) -> Float? {
        if isCancelled() { return nil }
        guard let deadlineNs else { return max(minMessagingTimeoutSec, maxTimeoutSec) }
        if nowNs >= deadlineNs { return nil }
        let remainingSec = Float(deadlineNs - nowNs) / 1_000_000_000.0
        return max(minMessagingTimeoutSec, min(maxTimeoutSec, remainingSec))
    }

    /// Applies a deadline-bounded `AXUIElementSetMessagingTimeout` to `element`.
    /// Returns `false` if already cancelled or past `deadlineNs` (caller should skip the IPC).
    @discardableResult
    public static func applyBoundedTimeout(
        to element: AXUIElement,
        deadlineNs: UInt64?,
        maxTimeoutSec: Float,
        isCancelled: () -> Bool = { Task.isCancelled }
    ) -> Bool {
        guard let timeout = boundedTimeoutSec(
            deadlineNs: deadlineNs,
            maxTimeoutSec: maxTimeoutSec,
            isCancelled: isCancelled
        ) else {
            return false
        }
        AXUIElementSetMessagingTimeout(element, timeout)
        return true
    }

    /// Bounded variant of `AXNode.enableManualAccessibility(pid:)` so stalled apps cannot block indefinitely.
    public static func enableManualAccessibility(
        pid: pid_t,
        deadlineNs: UInt64?,
        maxTimeoutSec: Float = 0.25,
        isCancelled: () -> Bool = { Task.isCancelled }
    ) {
        let app = AXUIElementCreateApplication(pid)
        guard applyBoundedTimeout(to: app, deadlineNs: deadlineNs, maxTimeoutSec: maxTimeoutSec, isCancelled: isCancelled) else {
            return
        }
        AXUIElementSetAttributeValue(app, "AXManualAccessibility" as CFString, kCFBooleanTrue)
    }
}

/// Snapshot of attributes read from one accessibility node.
public struct WalkNodeAttributes {
    public var element: AXUIElement
    public var role: String
    public var subrole: String
    public var title: String
    public var descriptionText: String
    public var placeholder: String
    public var help: String
    public var identifier: String
    /// Nil for secure text fields (never read from AX) and elements without a value.
    public var value: String?
    public var frame: CGRect?
    public var enabled: Bool
    public var focused: Bool
    public var selected: Bool
    public var actions: [String]
    /// True when reading one or more attributes failed due to AX communication failure, timeout, or cancellation.
    public var hadReadError: Bool

    public init(
        element: AXUIElement = AXUIElementCreateSystemWide(),
        role: String,
        subrole: String = "",
        title: String = "",
        descriptionText: String = "",
        placeholder: String = "",
        help: String = "",
        identifier: String = "",
        value: String? = nil,
        frame: CGRect? = nil,
        enabled: Bool = true,
        focused: Bool = false,
        selected: Bool = false,
        actions: [String] = [],
        hadReadError: Bool = false
    ) {
        self.element = element
        self.role = role
        self.subrole = subrole
        self.title = title
        self.descriptionText = descriptionText
        self.placeholder = placeholder
        self.help = help
        self.identifier = identifier
        self.value = value
        self.frame = frame
        self.enabled = enabled
        self.focused = focused
        self.selected = selected
        self.actions = actions
        self.hadReadError = hadReadError
    }

    public var isSecure: Bool {
        subrole == "AXSecureTextField" || role == "AXSecureTextField"
    }

    public var label: String {
        for s in [title, descriptionText, placeholder, help] where !s.isEmpty { return s }
        return ""
    }
}

/// Result of reading a node's children, tracking whether enumeration was complete or hit a read error.
public struct TreeChildrenResult<Node> {
    public var children: [Node]
    public var complete: Bool

    public init(children: [Node], complete: Bool = true) {
        self.children = children
        self.complete = complete
    }
}

/// Abstract node source so `AXTreeWalker` works on both live `AXNode`s and synthetic trees in unit tests.
public protocol TreeNodeSource {
    associatedtype Identity: Hashable
    var identity: Identity { get }
    func readAttributes() -> WalkNodeAttributes
    func readChildren() -> [Self]
    func readChildrenResult() -> TreeChildrenResult<Self>
}

public extension TreeNodeSource {
    func readChildrenResult() -> TreeChildrenResult<Self> {
        TreeChildrenResult(children: readChildren(), complete: true)
    }
}

struct AXElementIdentity: Hashable {
    let element: AXUIElement
    func hash(into hasher: inout Hasher) {
        hasher.combine(CFHash(element))
    }
    static func == (lhs: AXElementIdentity, rhs: AXElementIdentity) -> Bool {
        CFEqual(lhs.element, rhs.element)
    }
}

/// Live Accessibility node source using `AXUIElementCopyMultipleAttributeValues` to minimize IPC round-trips.
/// Never queries `kAXValueAttribute` on `AXSecureTextField` or when role/subrole cannot be confirmed.
final class LiveAXNodeSource: TreeNodeSource {
    let node: AXNode
    let includeActions: Bool
    let deadlineNs: UInt64?
    let maxCallTimeoutSec: Float
    let isCancelled: () -> Bool
    private var cachedChildren: [AXNode]?
    private var childrenComplete: Bool = true

    init(
        _ node: AXNode,
        includeActions: Bool = true,
        deadlineNs: UInt64? = nil,
        maxCallTimeoutSec: Float = 0.5,
        isCancelled: @escaping () -> Bool = { Task.isCancelled }
    ) {
        self.node = node
        self.includeActions = includeActions
        self.deadlineNs = deadlineNs
        self.maxCallTimeoutSec = maxCallTimeoutSec
        self.isCancelled = isCancelled
    }

    var identity: AXElementIdentity { AXElementIdentity(element: node.element) }

    private static let batchAttributes: [String] = [
        kAXRoleAttribute,
        kAXSubroleAttribute,
        kAXTitleAttribute,
        kAXDescriptionAttribute,
        kAXPlaceholderValueAttribute,
        kAXHelpAttribute,
        kAXIdentifierAttribute,
        kAXEnabledAttribute,
        kAXFocusedAttribute,
        kAXSelectedAttribute,
        kAXPositionAttribute,
        kAXSizeAttribute,
        kAXChildrenAttribute,
    ]

    private func applyTimeout() -> Bool {
        AXSafeReader.applyBoundedTimeout(
            to: node.element,
            deadlineNs: deadlineNs,
            maxTimeoutSec: maxCallTimeoutSec,
            isCancelled: isCancelled
        )
    }

    func readAttributes() -> WalkNodeAttributes {
        guard applyTimeout() else {
            cachedChildren = []
            childrenComplete = false
            return WalkNodeAttributes(element: node.element, role: "", hadReadError: true)
        }

        var rawValues: CFArray?
        let err = AXUIElementCopyMultipleAttributeValues(
            node.element,
            Self.batchAttributes as CFArray,
            [],
            &rawValues
        )

        let roleRes: AXAttrResult<String>
        let subroleRes: AXAttrResult<String>
        let titleRes: AXAttrResult<String>
        let descRes: AXAttrResult<String>
        let placeholderRes: AXAttrResult<String>
        let helpRes: AXAttrResult<String>
        let identifierRes: AXAttrResult<String>
        let enabledRes: AXAttrResult<Bool>
        let focusedRes: AXAttrResult<Bool>
        let selectedRes: AXAttrResult<Bool>
        let frame: CGRect?
        var hadReadError = false

        if err == .success, let arr = rawValues as? [AnyObject], arr.count == Self.batchAttributes.count {
            roleRes = AXSafeReader.decodeRoleOrSubrole(arr[0])
            subroleRes = AXSafeReader.decodeRoleOrSubrole(arr[1])
            titleRes = AXSafeReader.decodeString(arr[2])
            descRes = AXSafeReader.decodeString(arr[3])
            placeholderRes = AXSafeReader.decodeString(arr[4])
            helpRes = AXSafeReader.decodeString(arr[5])
            identifierRes = AXSafeReader.decodeString(arr[6])
            enabledRes = AXSafeReader.decodeBool(arr[7])
            focusedRes = AXSafeReader.decodeBool(arr[8])
            selectedRes = AXSafeReader.decodeBool(arr[9])
            frame = AXSafeReader.decodeRect(pos: arr[10], size: arr[11])
            if let posErr = AXSafeReader.extractAXError(arr[10]),
               AXSafeReader.classifyError(posErr) as AXAttrResult<String> != .missing(posErr)
            {
                hadReadError = true
            }
            if let sizeErr = AXSafeReader.extractAXError(arr[11]),
               AXSafeReader.classifyError(sizeErr) as AXAttrResult<String> != .missing(sizeErr)
            {
                hadReadError = true
            }

            let childrenRes = AXSafeReader.decodeNodes(arr[12])
            switch childrenRes {
            case .value(let kids):
                cachedChildren = kids
                childrenComplete = true
            case .missing:
                cachedChildren = []
                childrenComplete = true
            case .failed, .elementGone:
                cachedChildren = []
                childrenComplete = false
                hadReadError = true
            }

            if roleRes.isReadError || subroleRes.isReadError || titleRes.isReadError
                || descRes.isReadError || placeholderRes.isReadError || helpRes.isReadError
                || identifierRes.isReadError || enabledRes.isReadError
                || focusedRes.isReadError || selectedRes.isReadError
            {
                hadReadError = true
            }
        } else if err == .notImplemented || err == .attributeUnsupported {
            // Element does not support batch attribute fetch: fall back to individual reads with timeout checks.
            func readStr(_ attr: String) -> AXAttrResult<String> {
                guard applyTimeout() else { return .failed(.cannotComplete) }
                return AXSafeReader.readString(node, attr)
            }
            func readBoolAttr(_ attr: String) -> AXAttrResult<Bool> {
                guard applyTimeout() else { return .failed(.cannotComplete) }
                return AXSafeReader.readBool(node, attr)
            }
            roleRes = applyTimeout() ? AXSafeReader.readRole(node) : .failed(.cannotComplete)
            subroleRes = applyTimeout() ? AXSafeReader.readSubrole(node) : .failed(.cannotComplete)
            titleRes = readStr(kAXTitleAttribute)
            descRes = readStr(kAXDescriptionAttribute)
            placeholderRes = readStr(kAXPlaceholderValueAttribute)
            helpRes = readStr(kAXHelpAttribute)
            identifierRes = readStr(kAXIdentifierAttribute)
            enabledRes = readBoolAttr(kAXEnabledAttribute)
            focusedRes = readBoolAttr(kAXFocusedAttribute)
            selectedRes = readBoolAttr(kAXSelectedAttribute)
            if applyTimeout() {
                frame = node.frame
            } else {
                frame = nil
                hadReadError = true
            }
            if roleRes.isReadError || subroleRes.isReadError || titleRes.isReadError
                || descRes.isReadError || placeholderRes.isReadError || helpRes.isReadError
                || identifierRes.isReadError || enabledRes.isReadError
                || focusedRes.isReadError || selectedRes.isReadError
            {
                hadReadError = true
            }
        } else {
            // Communication failure / timeout / invalid element / apiDisabled: do not issue a dozen blocking retries.
            cachedChildren = []
            childrenComplete = false
            return WalkNodeAttributes(element: node.element, role: "", hadReadError: true)
        }

        let role = roleRes.valueOrNil ?? ""
        let subrole = subroleRes.valueOrNil ?? ""
        let title = titleRes.valueOrNil ?? ""
        let desc = descRes.valueOrNil ?? ""
        let placeholder = placeholderRes.valueOrNil ?? ""
        let help = helpRes.valueOrNil ?? ""
        let identifier = identifierRes.valueOrNil ?? ""
        let enabled = enabledRes.valueOrNil ?? true
        let focused = focusedRes.valueOrNil ?? false
        let selected = selectedRes.valueOrNil ?? false

        // Unified secure-field guard: never touch kAXValueAttribute if secure or if role/subrole is unconfirmed.
        let value: String?
        switch AXSafeReader.classifySecureAccess(snapshotIsSecure: false, role: roleRes, subrole: subroleRes) {
        case .secure:
            value = nil
        case .uncertain:
            value = nil
            hadReadError = true
        case .allowed:
            if applyTimeout() {
                let valueRes = AXSafeReader.readString(node, kAXValueAttribute)
                switch valueRes {
                case .value(let v):
                    value = v
                case .missing:
                    value = nil
                case .failed, .elementGone:
                    value = nil
                    hadReadError = true
                }
            } else {
                value = nil
                hadReadError = true
            }
        }

        let actions: [String]
        if includeActions && !hadReadError && applyTimeout() {
            actions = node.actions
        } else {
            actions = []
        }

        return WalkNodeAttributes(
            element: node.element,
            role: role,
            subrole: subrole,
            title: title,
            descriptionText: desc,
            placeholder: placeholder,
            help: help,
            identifier: identifier,
            value: value,
            frame: frame,
            enabled: enabled,
            focused: focused,
            selected: selected,
            actions: actions,
            hadReadError: hadReadError
        )
    }

    func readChildrenResult() -> TreeChildrenResult<LiveAXNodeSource> {
        let wrap: (AXNode) -> LiveAXNodeSource = { [includeActions, deadlineNs, maxCallTimeoutSec, isCancelled] child in
            LiveAXNodeSource(
                child,
                includeActions: includeActions,
                deadlineNs: deadlineNs,
                maxCallTimeoutSec: maxCallTimeoutSec,
                isCancelled: isCancelled
            )
        }
        if let cached = cachedChildren {
            return TreeChildrenResult(children: cached.map(wrap), complete: childrenComplete)
        }
        guard applyTimeout() else {
            return TreeChildrenResult(children: [], complete: false)
        }
        switch AXSafeReader.readNodes(node, kAXChildrenAttribute) {
        case .value(let kids):
            return TreeChildrenResult(children: kids.map(wrap), complete: true)
        case .missing:
            return TreeChildrenResult(children: [], complete: true)
        case .failed, .elementGone:
            return TreeChildrenResult(children: [], complete: false)
        }
    }

    func readChildren() -> [LiveAXNodeSource] {
        readChildrenResult().children
    }
}

/// Output of walking an accessibility tree.
public struct AXTreeWalkResult {
    /// Emitted elements (after optional `query` filtering, preserving original `[index]` numbering).
    public var elements: [ElementRef]
    /// Total elements emitted before `query` filtering.
    public var totalWalkedElements: Int
    public var truncated: Bool
    public var truncationReason: String?
    /// Number of visited nodes where one or more attribute reads failed.
    public var attributeReadErrorCount: Int
    /// Number of visited nodes whose children enumeration was incomplete.
    public var incompleteChildrenCount: Int
    /// Signature paths of subtrees that encountered attribute read failures or incomplete child enumeration.
    public var incompleteSubtreeSignatures: Set<String>
    /// Degradation reasons produced by AX read errors during the walk.
    public var degradedReasons: [String]

    public var hasReadErrors: Bool {
        attributeReadErrorCount > 0 || incompleteChildrenCount > 0
    }

    public var isPartial: Bool {
        truncated || hasReadErrors
    }

    public init(
        elements: [ElementRef],
        totalWalkedElements: Int,
        truncated: Bool,
        truncationReason: String?,
        attributeReadErrorCount: Int = 0,
        incompleteChildrenCount: Int = 0,
        incompleteSubtreeSignatures: Set<String> = [],
        degradedReasons: [String] = []
    ) {
        self.elements = elements
        self.totalWalkedElements = totalWalkedElements
        self.truncated = truncated
        self.truncationReason = truncationReason
        self.attributeReadErrorCount = attributeReadErrorCount
        self.incompleteChildrenCount = incompleteChildrenCount
        self.incompleteSubtreeSignatures = incompleteSubtreeSignatures
        self.degradedReasons = degradedReasons
    }
}

public enum AXTreeWalker {
    /// Container roles omitted from the tree when they carry no label, value, focus/selection, or meaningful actions.
    public static let collapsibleContainers: Set<String> = [
        "AXGroup", "AXSplitGroup", "AXLayoutArea", "AXUnknown",
    ]

    /// Non-interactive helper actions that do not make an empty container worth emitting.
    private static let passiveActions: Set<String> = [
        "AXScrollToVisible",
    ]

    /// Escapes delimiter characters inside a single signature segment.
    public static func signatureComponent(role: String, label: String, identifier: String, ordinal: Int) -> String {
        func esc(_ s: String) -> String {
            if !s.contains("|") && !s.contains("/") && !s.contains("#") { return s }
            return s
                .replacingOccurrences(of: "|", with: "%7C")
                .replacingOccurrences(of: "/", with: "%2F")
                .replacingOccurrences(of: "#", with: "%23")
        }
        return "\(esc(role))|\(esc(label))|\(esc(identifier))#\(ordinal)"
    }

    /// True if a non-root node is an empty transparent container that should be traversed through without numbering.
    public static func shouldSkipContainer(_ attrs: WalkNodeAttributes, isRoot: Bool) -> Bool {
        guard !isRoot else { return false }
        guard collapsibleContainers.contains(attrs.role) else { return false }
        guard attrs.label.isEmpty else { return false }
        if !attrs.isSecure, let v = attrs.value, !v.isEmpty { return false }
        if attrs.focused || attrs.selected { return false }
        let meaningful = attrs.actions.contains { !passiveActions.contains($0) }
        return !meaningful
    }

    private struct SiblingKey: Hashable {
        let role: String
        let label: String
    }

    /// Walks an accessibility tree depth-first, building numbered `ElementRef`s with stable signatures.
    public static func walk<N: TreeNodeSource>(
        root: N,
        maxElements: Int = 250,
        maxDepth: Int = 25,
        query: String? = nil,
        timeoutMs: Int = 2000,
        deadlineNs explicitDeadlineNs: UInt64? = nil,
        isCancelled: () -> Bool = { Task.isCancelled }
    ) -> AXTreeWalkResult {
        let startNs = DispatchTime.now().uptimeNanoseconds
        let budgetNs = UInt64(max(1, timeoutMs)) * 1_000_000
        let deadlineNs = explicitDeadlineNs ?? (startNs &+ budgetNs)

        var elements: [ElementRef] = []
        var visited: Set<N.Identity> = []
        var truncated = false
        var truncationReason: String?
        var attributeReadErrorCount = 0
        var incompleteChildrenCount = 0
        var incompleteSubtreeSignatures: Set<String> = []
        var rootSignature: String? = nil

        func checkStop() -> Bool {
            if truncated { return true }
            if isCancelled() {
                truncated = true
                truncationReason = "cancelled"
                return true
            }
            if DispatchTime.now().uptimeNanoseconds >= deadlineNs {
                truncated = true
                truncationReason = "timeout"
                return true
            }
            return false
        }

        func dfs(
            node: N,
            rawDepth: Int,
            emittedDepth: Int,
            parentIndex: Int?,
            parentSignaturePath: String?,
            siblingCounts: inout [SiblingKey: Int],
            isRoot: Bool
        ) {
            if checkStop() { return }
            guard visited.insert(node.identity).inserted else { return }

            let attrs = node.readAttributes()
            if checkStop() { return }

            let key = SiblingKey(role: attrs.role, label: attrs.label)
            let ordinal = siblingCounts[key, default: 0]
            siblingCounts[key] = ordinal + 1

            let seg = signatureComponent(role: attrs.role, label: attrs.label, identifier: attrs.identifier, ordinal: ordinal)
            let sig = parentSignaturePath.map { "\($0)/\(seg)" } ?? seg
            if isRoot {
                rootSignature = sig
            }

            if attrs.hadReadError {
                attributeReadErrorCount += 1
                incompleteSubtreeSignatures.insert(sig)
                if attrs.role.isEmpty, let parentSignaturePath {
                    incompleteSubtreeSignatures.insert(parentSignaturePath)
                }
            }

            let skip = shouldSkipContainer(attrs, isRoot: isRoot)
            let nextParentIndex: Int?
            let nextEmittedDepth: Int

            if skip {
                nextParentIndex = parentIndex
                nextEmittedDepth = emittedDepth
            } else {
                if elements.count >= maxElements {
                    truncated = true
                    truncationReason = "max_elements"
                    return
                }
                let idx = elements.count
                let el = ElementRef(
                    index: idx,
                    element: attrs.element,
                    role: attrs.role,
                    subrole: attrs.subrole,
                    label: attrs.label,
                    identifier: attrs.identifier,
                    value: attrs.isSecure ? nil : attrs.value,
                    frame: attrs.frame,
                    enabled: attrs.enabled,
                    focused: attrs.focused,
                    selected: attrs.selected,
                    actions: attrs.actions,
                    depth: emittedDepth,
                    parentIndex: parentIndex,
                    signature: sig
                )
                elements.append(el)
                nextParentIndex = idx
                nextEmittedDepth = emittedDepth + 1
            }

            if rawDepth >= maxDepth { return }
            if checkStop() { return }

            let childrenResult = node.readChildrenResult()
            if !childrenResult.complete {
                incompleteChildrenCount += 1
                incompleteSubtreeSignatures.insert(sig)
            }
            let children = childrenResult.children
            if children.isEmpty { return }
            var childSiblingCounts: [SiblingKey: Int] = [:]
            for child in children {
                if checkStop() { return }
                dfs(
                    node: child,
                    rawDepth: rawDepth + 1,
                    emittedDepth: nextEmittedDepth,
                    parentIndex: nextParentIndex,
                    parentSignaturePath: sig,
                    siblingCounts: &childSiblingCounts,
                    isRoot: false
                )
            }
        }

        var rootCounts: [SiblingKey: Int] = [:]
        dfs(
            node: root,
            rawDepth: 0,
            emittedDepth: 0,
            parentIndex: nil,
            parentSignaturePath: nil,
            siblingCounts: &rootCounts,
            isRoot: true
        )

        if truncated, let rootSignature {
            incompleteSubtreeSignatures.insert(rootSignature)
        }

        let totalWalked = elements.count
        let filtered: [ElementRef]
        if let q = query?.trimmingCharacters(in: .whitespacesAndNewlines), !q.isEmpty {
            filtered = filterByQuery(elements, query: q)
        } else {
            filtered = elements
        }

        var degradedReasons: [String] = []
        if attributeReadErrorCount > 0 {
            degradedReasons.append("ax_attr_read_error")
        }
        if incompleteChildrenCount > 0 {
            degradedReasons.append("ax_children_incomplete")
        }

        return AXTreeWalkResult(
            elements: filtered,
            totalWalkedElements: totalWalked,
            truncated: truncated,
            truncationReason: truncationReason,
            attributeReadErrorCount: attributeReadErrorCount,
            incompleteChildrenCount: incompleteChildrenCount,
            incompleteSubtreeSignatures: incompleteSubtreeSignatures,
            degradedReasons: degradedReasons
        )
    }

    /// Convenience wrapper for walking a live `AXNode` window.
    public static func walkLive(
        window: AXNode,
        pid: pid_t,
        maxElements: Int = 250,
        maxDepth: Int = 25,
        query: String? = nil,
        timeoutMs: Int = 2000,
        isCancelled: @escaping () -> Bool = { Task.isCancelled }
    ) -> AXTreeWalkResult {
        let startNs = DispatchTime.now().uptimeNanoseconds
        let budgetNs = UInt64(max(1, timeoutMs)) * 1_000_000
        let deadlineNs = startNs &+ budgetNs

        AXSafeReader.enableManualAccessibility(
            pid: pid,
            deadlineNs: deadlineNs,
            maxTimeoutSec: 0.5,
            isCancelled: isCancelled
        )
        return walk(
            root: LiveAXNodeSource(
                window,
                includeActions: true,
                deadlineNs: deadlineNs,
                maxCallTimeoutSec: 0.5,
                isCancelled: isCancelled
            ),
            maxElements: maxElements,
            maxDepth: maxDepth,
            query: query,
            timeoutMs: timeoutMs,
            deadlineNs: deadlineNs,
            isCancelled: isCancelled
        )
    }

    /// Case-insensitive match against role, label, value (non-secure only), and identifier.
    /// Keeps matching elements plus all of their ancestors, preserving DFS order and original `[index]` numbers.
    public static func filterByQuery(_ elements: [ElementRef], query: String) -> [ElementRef] {
        let needle = query.lowercased()
        guard !needle.isEmpty else { return elements }

        var byIndex: [Int: ElementRef] = [:]
        byIndex.reserveCapacity(elements.count)
        for el in elements { byIndex[el.index] = el }

        var keep: Set<Int> = []
        for el in elements {
            let matched = el.role.lowercased().contains(needle)
                || el.label.lowercased().contains(needle)
                || el.identifier.lowercased().contains(needle)
                || (!el.isSecureField && (el.value?.lowercased().contains(needle) ?? false))
            if matched {
                var cur: ElementRef? = el
                while let c = cur {
                    if !keep.insert(c.index).inserted { break }
                    cur = c.parentIndex.flatMap { byIndex[$0] }
                }
            }
        }
        return elements.filter { keep.contains($0.index) }
    }

    /// Walks up to `maxNodes` nodes looking for case-insensitive substring matches in label/title/value
    /// (excluding secure fields). Used by `verify_state` (`text_present` / `text_absent`).
    public static func searchText<N: TreeNodeSource>(
        root: N,
        needle: String,
        maxNodes: Int = 2000,
        deadlineNs: UInt64? = nil,
        isCancelled: () -> Bool = { Task.isCancelled }
    ) -> (found: Bool, matchedText: String?, exhaustive: Bool) {
        let q = needle.lowercased()
        var visited: Set<N.Identity> = []
        var stack: [N] = [root]
        var seen = 0
        var complete = true

        while let node = stack.popLast() {
            if isCancelled() {
                return (false, nil, false)
            }
            if let deadlineNs, DispatchTime.now().uptimeNanoseconds >= deadlineNs {
                return (false, nil, false)
            }
            if seen >= maxNodes {
                return (false, nil, false)
            }
            guard visited.insert(node.identity).inserted else { continue }
            seen += 1

            let attrs = node.readAttributes()
            if attrs.hadReadError {
                complete = false
            }
            var candidates: [String] = [attrs.title, attrs.descriptionText, attrs.placeholder, attrs.help]
            if !attrs.isSecure, let v = attrs.value {
                candidates.append(v)
            }
            for c in candidates where !c.isEmpty {
                if c.lowercased().contains(q) {
                    return (true, c, complete)
                }
            }

            if isCancelled() {
                return (false, nil, false)
            }
            if let deadlineNs, DispatchTime.now().uptimeNanoseconds >= deadlineNs {
                return (false, nil, false)
            }

            let childRes = node.readChildrenResult()
            if !childRes.complete {
                complete = false
            }
            if !childRes.children.isEmpty {
                stack.append(contentsOf: childRes.children.reversed())
            }
        }
        return (false, nil, complete)
    }

    /// Collects searchable text strings from up to `maxNodes` nodes once per verification tick,
    /// so multiple `text_present`/`text_absent` predicates share a single AX tree walk.
    public static func collectSearchableTexts<N: TreeNodeSource>(
        root: N,
        maxNodes: Int = 2000,
        deadlineNs: UInt64? = nil,
        isCancelled: () -> Bool = { Task.isCancelled }
    ) -> (texts: [String], exhaustive: Bool) {
        var visited: Set<N.Identity> = []
        var stack: [N] = [root]
        var seen = 0
        var texts: [String] = []
        var complete = true

        while let node = stack.popLast() {
            if isCancelled() {
                return (texts, false)
            }
            if let deadlineNs, DispatchTime.now().uptimeNanoseconds >= deadlineNs {
                return (texts, false)
            }
            if seen >= maxNodes {
                return (texts, false)
            }
            guard visited.insert(node.identity).inserted else { continue }
            seen += 1

            let attrs = node.readAttributes()
            if attrs.hadReadError {
                complete = false
            }
            for c in [attrs.title, attrs.descriptionText, attrs.placeholder, attrs.help] where !c.isEmpty {
                texts.append(c)
            }
            if !attrs.isSecure, let v = attrs.value, !v.isEmpty {
                texts.append(v)
            }

            if isCancelled() {
                return (texts, false)
            }
            if let deadlineNs, DispatchTime.now().uptimeNanoseconds >= deadlineNs {
                return (texts, false)
            }

            let childRes = node.readChildrenResult()
            if !childRes.complete {
                complete = false
            }
            if !childRes.children.isEmpty {
                stack.append(contentsOf: childRes.children.reversed())
            }
        }
        return (texts, complete)
    }
}
