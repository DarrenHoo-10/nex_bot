import AppKit
import ApplicationServices

// Parts of this file follow the approach of Freefall (https://github.com/walidboulanouar/freefall, MIT,
// Copyright (c) 2026 Walid Boulanouar): a thin, fail-soft wrapper over the Accessibility API.

/// Private but long-stable SPI (used by yabai, Hammerspoon, AltTab): the CGWindowID behind an AXWindow.
/// Resolved with dlsym as a C function: declaring it with @_silgen_name gives it the Swift calling convention,
/// which happens to work in debug builds and returns nothing in optimized ones.
private typealias AXGetWindow = @convention(c) (AXUIElement, UnsafeMutablePointer<CGWindowID>) -> AXError
private let axGetWindow: AXGetWindow? = {
    guard let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "_AXUIElementGetWindow") else { return nil }
    return unsafeBitCast(symbol, to: AXGetWindow.self)
}()

/// Fail-soft Accessibility wrapper: every read returns nil/false instead of throwing, so callers can fall back.
public struct AXNode: CustomStringConvertible {
    public let element: AXUIElement

    public init(_ element: AXUIElement) { self.element = element }

    public static func application(pid: pid_t) -> AXNode {
        let app = AXUIElementCreateApplication(pid)
        AXUIElementSetMessagingTimeout(app, 1.5)
        return AXNode(app)
    }

    public static var systemWide: AXNode { AXNode(AXUIElementCreateSystemWide()) }

    // MARK: raw access

    public func attr(_ name: String) -> CFTypeRef? {
        var value: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(element, name as CFString, &value)
        return err == .success ? value : nil
    }

    /// Distinguishes "element is gone" from "attribute missing".
    public func attrError(_ name: String) -> AXError {
        var value: CFTypeRef?
        return AXUIElementCopyAttributeValue(element, name as CFString, &value)
    }

    public func string(_ name: String) -> String? {
        guard let v = attr(name) else { return nil }
        if let s = v as? String { return s }
        if let n = v as? NSNumber { return n.stringValue }
        if let a = v as? NSAttributedString { return a.string }
        return nil
    }

    public func bool(_ name: String) -> Bool? {
        guard let v = attr(name) else { return nil }
        if let b = v as? Bool { return b }
        if let n = v as? NSNumber { return n.boolValue }
        return nil
    }

    func node(_ name: String) -> AXNode? {
        guard let v = attr(name), CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
        return AXNode(v as! AXUIElement)
    }

    func nodes(_ name: String) -> [AXNode] {
        guard let arr = attr(name) as? [AnyObject] else { return [] }
        return arr.compactMap { v in
            CFGetTypeID(v) == AXUIElementGetTypeID() ? AXNode(v as! AXUIElement) : nil
        }
    }

    // MARK: common attributes

    public var role: String { string(kAXRoleAttribute) ?? "" }
    public var subrole: String { string(kAXSubroleAttribute) ?? "" }
    public var roleDescription: String { string(kAXRoleDescriptionAttribute) ?? "" }
    public var title: String { string(kAXTitleAttribute) ?? "" }
    public var identifier: String { string(kAXIdentifierAttribute) ?? "" }
    public var help: String { string(kAXHelpAttribute) ?? "" }
    public var descriptionText: String { string(kAXDescriptionAttribute) ?? "" }
    public var placeholder: String { string(kAXPlaceholderValueAttribute) ?? "" }
    /// Strict secure-field access check: allows reading `kAXValueAttribute` only when `role` is confirmed
    /// non-empty and non-secure, and `subrole` is either an explicit non-secure value or a benign missing
    /// attribute (`.attributeUnsupported` / `.noValue`). All other errors return `.uncertain`.
    public var secureValueAccess: SecureValueAccess {
        AXSafeReader.classifySecureAccess(
            snapshotIsSecure: false,
            role: AXSafeReader.readRole(self),
            subrole: AXSafeReader.readSubrole(self)
        )
    }
    /// Pure helper mirroring `secureValueAccess` for deterministic offline testing.
    public static func classifySecureValueAccess(
        role: AXAttrResult<String>,
        subrole: AXAttrResult<String>
    ) -> SecureValueAccess {
        AXSafeReader.classifySecureAccess(snapshotIsSecure: false, role: role, subrole: subrole)
    }
    public var value: String? {
        guard secureValueAccess == .allowed else { return nil }
        return string(kAXValueAttribute)
    }
    public var enabled: Bool { bool(kAXEnabledAttribute) ?? true }
    public var focused: Bool { bool(kAXFocusedAttribute) ?? false }
    public var selected: Bool { bool(kAXSelectedAttribute) ?? false }
    public var minimized: Bool { bool(kAXMinimizedAttribute) ?? false }

    public var pid: pid_t {
        var p: pid_t = 0
        AXUIElementGetPid(element, &p)
        return p
    }

    public var children: [AXNode] { nodes(kAXChildrenAttribute) }
    public var parent: AXNode? { node(kAXParentAttribute) }
    public var focusedElement: AXNode? { node(kAXFocusedUIElementAttribute) }
    public var windows: [AXNode] { nodes(kAXWindowsAttribute) }
    public var menuBar: AXNode? { node(kAXMenuBarAttribute) }
    public var windowNode: AXNode? { node(kAXWindowAttribute) }

    /// A short human label: title, else description, else placeholder, else identifier.
    public var label: String {
        for s in [title, descriptionText, placeholder, help] where !s.isEmpty { return s }
        return ""
    }

    /// Whether `windowID` can work on this system (the private symbol resolved).
    static var canResolveWindowIDs: Bool { axGetWindow != nil }

    /// The CGWindowID of an AXWindow element (0 when unknown).
    public var windowID: CGWindowID {
        var id: CGWindowID = 0
        guard let axGetWindow, axGetWindow(element, &id) == .success else { return 0 }
        return id
    }

    /// Every window reachable: AXWindows plus main/focused window and window children (AXWindows can be empty
    /// while the app's windows are on another Space).
    public var allWindows: [AXNode] {
        var out = windows
        let extra = [node(kAXMainWindowAttribute), node(kAXFocusedWindowAttribute), focusedElement?.windowNode]
        for case let w? in extra where !out.contains(where: { CFEqual($0.element, w.element) }) { out.append(w) }
        for c in children where c.role == kAXWindowRole && !out.contains(where: { CFEqual($0.element, c.element) }) {
            out.append(c)
        }
        return out
    }

    /// Frame in Quartz global points (top-left origin of the main display).
    public var frame: CGRect? {
        guard let p = attr(kAXPositionAttribute), let s = attr(kAXSizeAttribute),
              CFGetTypeID(p) == AXValueGetTypeID(), CFGetTypeID(s) == AXValueGetTypeID() else { return nil }
        var point = CGPoint.zero
        var size = CGSize.zero
        AXValueGetValue(p as! AXValue, .cgPoint, &point)
        AXValueGetValue(s as! AXValue, .cgSize, &size)
        return CGRect(origin: point, size: size)
    }

    public var actions: [String] {
        var names: CFArray?
        guard AXUIElementCopyActionNames(element, &names) == .success, let arr = names as? [String] else { return [] }
        return arr
    }

    public func isSettable(_ name: String) -> Bool {
        var settable = DarwinBoolean(false)
        return AXUIElementIsAttributeSettable(element, name as CFString, &settable) == .success && settable.boolValue
    }

    @discardableResult
    public func perform(_ action: String) -> Bool {
        AXUIElementPerformAction(element, action as CFString) == .success
    }

    @discardableResult
    public func set(_ name: String, _ value: CFTypeRef) -> Bool {
        AXUIElementSetAttributeValue(element, name as CFString, value) == .success
    }

    @discardableResult
    public func setPosition(_ p: CGPoint) -> Bool {
        var pt = p
        guard let v = AXValueCreate(.cgPoint, &pt) else { return false }
        return set(kAXPositionAttribute, v)
    }

    @discardableResult
    public func setSize(_ s: CGSize) -> Bool {
        var sz = s
        guard let v = AXValueCreate(.cgSize, &sz) else { return false }
        return set(kAXSizeAttribute, v)
    }

    /// True while the element still answers (a destroyed element returns invalidUIElement).
    public var isAlive: Bool {
        let e = attrError(kAXRoleAttribute)
        return e != .invalidUIElement && e != .cannotComplete
    }

    /// Hit test on this element (use an application element: the app answers even when covered).
    public func element(at point: CGPoint) -> AXNode? {
        var out: AXUIElement?
        guard AXUIElementCopyElementAtPosition(element, Float(point.x), Float(point.y), &out) == .success,
              let e = out else { return nil }
        return AXNode(e)
    }

    // MARK: classification

    public static let textRoles: Set<String> = ["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"]
    public static let pressRoles: Set<String> = [
        "AXButton", "AXCheckBox", "AXRadioButton", "AXMenuItem", "AXMenuButton", "AXPopUpButton",
        "AXLink", "AXDisclosureTriangle", "AXMenuBarItem", "AXTab", "AXSegmentedControl",
    ]

    public var isText: Bool { Self.textRoles.contains(role) }
    /// NSSecureTextField reports AXTextField + AXSecureTextField. Its value is never read back or reported.
    public var isSecure: Bool { subrole == "AXSecureTextField" || role == "AXSecureTextField" }

    /// Electron and some Chromium shells only expose their tree after this is set. Harmless elsewhere.
    public static func enableManualAccessibility(pid: pid_t) {
        let app = AXUIElementCreateApplication(pid)
        AXUIElementSetAttributeValue(app, "AXManualAccessibility" as CFString, kCFBooleanTrue)
    }

    public var description: String {
        let name = label.isEmpty ? identifier : label
        return "\(role)\(name.isEmpty ? "" : " \"\(name)\"")"
    }
}

public enum AXPermission {
    public static var trusted: Bool { AXIsProcessTrusted() }

    /// Shows the system prompt only when `prompt` is true.
    @discardableResult
    public static func check(prompt: Bool) -> Bool {
        let key = kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String
        return AXIsProcessTrustedWithOptions([key: prompt] as CFDictionary)
    }
}
