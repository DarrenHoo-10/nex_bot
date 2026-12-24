import SwiftUI
#if os(macOS)
import AppKit
#else
import UIKit
#endif

enum LibraryFormat: String, CaseIterable {
    case heading = "标题", bold = "加粗", list = "列表", checklist = "清单", quote = "引用", code = "代码"

    var symbol: String {
        switch self {
        case .heading: "h.square"
        case .bold: "bold"
        case .list: "list.bullet"
        case .checklist: "checklist"
        case .quote: "text.quote"
        case .code: "chevron.left.forwardslash.chevron.right"
        }
    }

    fileprivate var marker: String {
        switch self {
        case .heading: "## "
        case .bold: "**"
        case .list: "- "
        case .checklist: "- [ ] "
        case .quote: "> "
        case .code: "`"
        }
    }
}

/// Both text systems report UTF-16 offsets. Apply one native replacement per
/// command so Undo, composed characters and selection stay in sync on iOS 17 / macOS 14.
@MainActor final class LibraryTextInput: NSObject {
    let draft: LibraryDraft
    private var linkRange: NSRange?
    var onCancel: (() -> Void)?
    #if os(macOS)
    weak var view: LibraryNSTextView?
    #else
    weak var view: PlainLibraryTextView?
    #endif

    var composing: Bool {
        get { draft.composing }
        set { if draft.composing != newValue { draft.composing = newValue } }
    }

    init(_ draft: LibraryDraft) { self.draft = draft }

    @discardableResult
    func focus() -> Bool {
        guard let view else { return false }
        #if os(macOS)
        return view.window?.makeFirstResponder(view) == true
        #else
        return view.isFirstResponder || view.becomeFirstResponder()
        #endif
    }

    private func selection() -> NSRange? {
        guard let view, !composing else { return nil }
        #if os(macOS)
        guard !view.hasMarkedText() else { return nil }
        let range = view.selectedRange()
        #else
        guard view.markedTextRange == nil else { return nil }
        let range = view.selectedRange
        #endif
        let length = draft.content.utf16.count
        if range.location != NSNotFound && NSMaxRange(range) <= length { return range }
        return NSRange(location: length, length: 0)
    }

    // Save the selection before the picker takes keyboard focus.
    func prepareLink(typed: Bool = false) -> Bool {
        guard var range = selection() else { return false }
        let text = draft.content as NSString
        var absorbClosing = false
        if range.length == 0 && range.location >= 2,
           text.substring(with: NSRange(location: range.location - 2, length: 2)) == "[[" {
            range.location -= 2
            range.length = 2
            absorbClosing = true
        } else if !typed && range.location >= 2 && NSMaxRange(range) + 2 <= text.length,
                  text.substring(with: NSRange(location: range.location - 2, length: 2)) == "[[",
                  text.substring(with: NSRange(location: NSMaxRange(range), length: 2)) == "]]" {
            range.location -= 2
            range.length += 4
        } else if typed {
            return false
        }
        if absorbClosing, NSMaxRange(range) + 2 <= text.length,
           text.substring(with: NSRange(location: NSMaxRange(range), length: 2)) == "]]" {
            range.length += 2
        }
        linkRange = range
        return true
    }

    func cancelLink() {
        linkRange = nil
    }

    func link(_ markup: String) {
        guard var range = linkRange else { return }
        linkRange = nil
        let text = draft.content as NSString
        guard NSMaxRange(range) <= text.length else { return }
        if range.length < 2 || text.substring(with: NSRange(location: NSMaxRange(range) - 2, length: 2)) != "]]",
           NSMaxRange(range) + 2 <= text.length,
           text.substring(with: NSRange(location: NSMaxRange(range), length: 2)) == "]]" {
            range.length += 2
        }
        replace(range, with: markup, selecting: NSRange(location: range.location + markup.utf16.count, length: 0))
    }

    func apply(_ format: LibraryFormat) {
        guard let range = selection() else { return }
        let text = draft.content as NSString
        let marker = format.marker
        let length = marker.utf16.count
        if format == .bold || format == .code {
            let value = text.substring(with: range)
            let start = range.location - length
            let end = NSMaxRange(range)
            if start >= 0 && end + length <= text.length,
               text.substring(with: NSRange(location: start, length: length)) == marker,
               text.substring(with: NSRange(location: end, length: length)) == marker {
                replace(NSRange(location: start, length: range.length + 2 * length), with: value,
                        selecting: NSRange(location: start, length: range.length))
            } else if range.length >= 2 * length, value.hasPrefix(marker), value.hasSuffix(marker),
                      !String(value.dropFirst(marker.count).dropLast(marker.count)).contains(marker) {
                let inner = String(value.dropFirst(marker.count).dropLast(marker.count))
                replace(range, with: inner, selecting: NSRange(location: range.location, length: inner.utf16.count))
            } else if range.length == 0, let unwrapped = enclosingInlineRange(in: text, at: range.location, marker: marker) {
                let inner = text.substring(with: NSRange(location: unwrapped.location + length, length: unwrapped.length - 2 * length))
                replace(unwrapped, with: inner, selecting: NSRange(location: range.location - length, length: 0))
            } else {
                replace(range, with: marker + value + marker,
                        selecting: NSRange(location: range.location + length, length: range.length))
            }
            return
        }

        let lines = text.lineRange(for: range)
        let value = text.substring(with: lines)
        var parts = value.components(separatedBy: "\n")
        let trailing = parts.count > 1 && parts.last == ""
        if trailing { parts.removeLast() }
        let checklistPrefix = #/^- \[[ xX]\] /#
        let anyLinePrefix = #/^(?:#{1,6} |- \[[ xX]\] |- |> )/#
        let remove = parts.allSatisfy { line in
            line.hasPrefix(marker) && !(format == .list && line.contains(checklistPrefix))
        }
        let formatted = parts.map { line in
            if remove { return String(line.dropFirst(marker.count)) }
            return marker + line.replacing(anyLinePrefix, with: "")
        }
        let updated = formatted.joined(separator: "\n")
        let delta = updated.utf16.count - value.utf16.count + (trailing ? 1 : 0)
        let caret = max(lines.location, range.location + delta)
        let selected = range.length == 0 ? NSRange(location: caret, length: 0)
            : NSRange(location: lines.location, length: updated.utf16.count)
        replace(lines, with: updated + (trailing ? "\n" : ""), selecting: selected)
    }

    private func enclosingInlineRange(in text: NSString, at location: Int, marker: String) -> NSRange? {
        let length = marker.utf16.count
        let line = text.lineRange(for: NSRange(location: location, length: 0))
        guard location - line.location >= length else { return nil }
        let before = NSRange(location: line.location, length: location - line.location)
        let left = text.range(of: marker, options: .backwards, range: before)
        guard left.location != NSNotFound else { return nil }
        let after = NSRange(location: location, length: NSMaxRange(line) - location)
        let right = text.range(of: marker, options: [], range: after)
        guard right.location != NSNotFound else { return nil }
        var count = 0
        var cursor = line.location
        while cursor < left.location {
            let hit = text.range(of: marker, options: [], range: NSRange(location: cursor, length: left.location - cursor))
            guard hit.location != NSNotFound else { break }
            count += 1
            cursor = NSMaxRange(hit)
        }
        guard count.isMultiple(of: 2) else { return nil }
        return NSRange(location: left.location, length: NSMaxRange(right) - left.location)
    }

    private func clamp(_ range: NSRange, to length: Int) -> NSRange {
        let location = min(max(0, range.location), length)
        let span = min(max(0, range.length), length - location)
        return NSRange(location: location, length: span)
    }

    private func replace(_ range: NSRange, with value: String, selecting next: NSRange) {
        guard let view, !draft.saving, draft.receipt == nil, !composing else { return }
        focus()
        #if os(macOS)
        view.insertText(value, replacementRange: range)
        let current = view.string
        if draft.content != current { draft.content = current }
        let clamped = clamp(next, to: current.utf16.count)
        view.setSelectedRange(clamped)
        view.scrollRangeToVisible(clamped)
        draft.selection = clamped
        #else
        if let start = view.position(from: view.beginningOfDocument, offset: range.location),
           let end = view.position(from: start, offset: range.length),
           let textRange = view.textRange(from: start, to: end) {
            view.replace(textRange, withText: value)
        } else if range.length > 0 && value.isEmpty {
            view.selectedRange = range
            view.deleteBackward()
        } else if !value.isEmpty {
            view.selectedRange = range
            view.insertText(value)
        }
        let current = view.text ?? ""
        if draft.content != current { draft.content = current }
        view.syncTypingAttributes(onlyTyping: !current.isEmpty)
        let clamped = clamp(next, to: current.utf16.count)
        view.selectedRange = clamped
        view.scrollRangeToVisible(clamped)
        draft.selection = clamped
        #endif
    }
}

#if os(macOS)
extension LibraryTextInput {
    fileprivate func syncFromView(_ textView: LibraryNSTextView) {
        guard !textView.hasMarkedText() else { return }
        composing = false
        let current = textView.string
        if draft.content != current { draft.content = current }
        draft.selection = textView.selectedRange()
        textView.applyPendingFontSizeIfNeeded()
    }
}

extension LibraryTextInput: NSTextViewDelegate {
    func textDidChange(_ notification: Notification) {
        guard let view = notification.object as? LibraryNSTextView else { return }
        if view.hasMarkedText() {
            composing = true
            return
        }
        syncFromView(view)
    }

    func textViewDidChangeSelection(_ notification: Notification) {
        guard let view = notification.object as? NSTextView, !view.hasMarkedText() else { return }
        draft.selection = view.selectedRange()
    }

    func textDidEndEditing(_ notification: Notification) {
        guard let view = notification.object as? LibraryNSTextView else { return }
        if view.hasMarkedText() {
            composing = true
        } else {
            syncFromView(view)
        }
    }
}

final class LibraryNSTextView: NSTextView {
    var onComposing: ((Bool) -> Void)?
    var onCancel: (() -> Void)?
    private var imeEndedAt: TimeInterval = -.infinity
    private(set) var appliedFontSize: CGFloat = 0
    private var desiredFontSize: CGFloat = 0

    static func textAttributes(for size: CGFloat) -> [NSAttributedString.Key: Any] {
        let style = NSMutableParagraphStyle()
        style.lineSpacing = size * 0.48
        return [
            .font: AppFonts.platformFont(size),
            .foregroundColor: NSColor(Theme.foreground),
            .paragraphStyle: style
        ]
    }

    func applyFontSize(_ size: CGFloat) {
        desiredFontSize = size
        guard abs(appliedFontSize - size) > 0.01 else { return }
        guard !hasMarkedText() else { return }
        appliedFontSize = size
        let attrs = Self.textAttributes(for: size)
        let savedRanges = selectedRanges
        undoManager?.disableUndoRegistration()
        defer { undoManager?.enableUndoRegistration() }
        defaultParagraphStyle = attrs[.paragraphStyle] as? NSParagraphStyle
        font = attrs[.font] as? NSFont
        textColor = attrs[.foregroundColor] as? NSColor
        if let storage = textStorage, storage.length > 0 {
            storage.beginEditing()
            storage.addAttributes(attrs, range: NSRange(location: 0, length: storage.length))
            storage.endEditing()
        }
        typingAttributes = attrs
        let length = string.utf16.count
        let valid = savedRanges.filter { NSMaxRange($0.rangeValue) <= length }
        if !valid.isEmpty {
            setSelectedRanges(valid, affinity: selectionAffinity, stillSelecting: false)
        }
    }

    func applyPendingFontSizeIfNeeded() {
        if desiredFontSize > 0, abs(appliedFontSize - desiredFontSize) > 0.01, !hasMarkedText() {
            applyFontSize(desiredFontSize)
        }
    }

    override func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        let wasComposing = hasMarkedText()
        super.setMarkedText(string, selectedRange: selectedRange, replacementRange: replacementRange)
        let nowComposing = hasMarkedText()
        if wasComposing && !nowComposing {
            imeEndedAt = ProcessInfo.processInfo.systemUptime
        }
        onComposing?(nowComposing)
    }

    override func insertText(_ insertString: Any, replacementRange: NSRange) {
        let wasComposing = hasMarkedText()
        super.insertText(insertString, replacementRange: replacementRange)
        let nowComposing = hasMarkedText()
        if wasComposing && !nowComposing {
            imeEndedAt = ProcessInfo.processInfo.systemUptime
        }
        onComposing?(nowComposing)
    }

    override func unmarkText() {
        let wasComposing = hasMarkedText()
        super.unmarkText()
        if wasComposing {
            imeEndedAt = ProcessInfo.processInfo.systemUptime
        }
        onComposing?(false)
    }

    override func cancelOperation(_ sender: Any?) {
        if hasMarkedText() || ProcessInfo.processInfo.systemUptime - imeEndedAt < 0.15 {
            super.cancelOperation(sender)
            return
        }
        onCancel?()
    }
}

private final class LibraryScrollView: NSScrollView {
    override func layout() {
        super.layout()
        guard let textView = documentView as? NSTextView else { return }
        let minHeight = contentView.bounds.height
        if textView.minSize.height != minHeight {
            textView.minSize = NSSize(width: 0, height: minHeight)
            if textView.frame.height < minHeight {
                textView.setFrameSize(NSSize(width: contentView.bounds.width, height: minHeight))
            }
        }
    }
}

struct MacEditorEscapeMonitor: NSViewRepresentable {
    let input: LibraryTextInput
    let active: Bool
    let onCancel: () -> Void

    func makeCoordinator() -> Coordinator { Coordinator(input: input, active: active, onCancel: onCancel) }

    func makeNSView(context: Context) -> NSView {
        let view = NSView(frame: .zero)
        view.isHidden = true
        context.coordinator.attach(to: view)
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        context.coordinator.input = input
        context.coordinator.active = active
        context.coordinator.onCancel = onCancel
        context.coordinator.attach(to: nsView)
    }

    static func dismantleNSView(_ nsView: NSView, coordinator: Coordinator) {
        coordinator.remove()
    }

    @MainActor
    final class Coordinator {
        weak var anchorView: NSView?
        var input: LibraryTextInput
        var active: Bool
        var onCancel: () -> Void
        private var token: Any?

        init(input: LibraryTextInput, active: Bool, onCancel: @escaping () -> Void) {
            self.input = input
            self.active = active
            self.onCancel = onCancel
        }

        func attach(to view: NSView) {
            anchorView = view
            guard token == nil else { return }
            token = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
                guard event.keyCode == 53 else { return event }
                let flags = event.modifierFlags.intersection([.shift, .control, .option, .command])
                guard flags.isEmpty else { return event }
                let handled = MainActor.assumeIsolated { () -> Bool in
                    guard let self, self.active,
                          let window = self.anchorView?.window,
                          event.window === window,
                          window.isKeyWindow,
                          window.attachedSheet == nil else { return false }
                    if let textView = self.input.view, window.firstResponder === textView {
                        return false
                    }
                    if let client = window.firstResponder as? any NSTextInputClient, client.hasMarkedText() {
                        return false
                    }
                    self.onCancel()
                    return true
                }
                return handled ? nil : event
            }
        }

        func remove() {
            if let token { NSEvent.removeMonitor(token) }
            token = nil
            anchorView = nil
        }
    }
}

struct LibraryTextEditor: NSViewRepresentable {
    let input: LibraryTextInput
    let size: CGFloat
    var onCancel: (() -> Void)? = nil
    @Environment(\.isEnabled) private var enabled

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = LibraryScrollView()
        scroll.drawsBackground = false
        scroll.borderType = .noBorder
        scroll.focusRingType = .none
        scroll.hasVerticalScroller = true
        scroll.hasHorizontalScroller = false
        scroll.autohidesScrollers = true
        let view = LibraryNSTextView()
        view.drawsBackground = false
        view.isRichText = false
        view.allowsUndo = true
        view.isAutomaticQuoteSubstitutionEnabled = false
        view.isAutomaticDashSubstitutionEnabled = false
        view.isAutomaticTextReplacementEnabled = false
        view.isAutomaticLinkDetectionEnabled = false
        view.isVerticallyResizable = true
        view.isHorizontallyResizable = false
        view.autoresizingMask = [.width]
        view.minSize = NSSize(width: 0, height: 0)
        view.maxSize = NSSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        view.textContainer?.widthTracksTextView = true
        view.textContainer?.containerSize = NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude)
        view.textContainerInset = .zero
        view.textContainer?.lineFragmentPadding = 0
        view.focusRingType = .none
        view.setAccessibilityLabel("正文")
        view.string = input.draft.content
        view.applyFontSize(size)
        view.isEditable = enabled
        if let selection = input.draft.selection, NSMaxRange(selection) <= view.string.utf16.count {
            view.setSelectedRange(selection)
            view.scrollRangeToVisible(selection)
        }
        view.onComposing = { [weak input, weak view] active in
            guard let input else { return }
            input.composing = active
            if !active, let view {
                input.syncFromView(view)
            }
        }
        view.onCancel = onCancel ?? input.onCancel
        input.view = view
        view.delegate = input
        scroll.documentView = view
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let view = scroll.documentView as? LibraryNSTextView else { return }
        if view.isEditable != enabled { view.isEditable = enabled }
        view.onCancel = onCancel ?? input.onCancel
        view.applyFontSize(size)
    }

    static func dismantleNSView(_ scroll: NSScrollView, coordinator: ()) {
        guard let view = scroll.documentView as? LibraryNSTextView else { return }
        if let input = view.delegate as? LibraryTextInput {
            if !view.hasMarkedText() {
                input.syncFromView(view)
            } else {
                input.composing = false
            }
            if input.view === view { input.view = nil }
        }
        view.delegate = nil
        view.onComposing = nil
        view.onCancel = nil
    }
}
#else
extension LibraryTextInput: UITextViewDelegate {
    func textViewDidChange(_ textView: UITextView) {
        if textView.markedTextRange != nil {
            composing = true
            return
        }
        composing = false
        let current = textView.text ?? ""
        if draft.content != current { draft.content = current }
        draft.selection = textView.selectedRange
        if let plain = textView as? PlainLibraryTextView {
            if plain.hasPendingFontSize {
                plain.applyPendingFontSizeIfNeeded()
            } else {
                plain.syncTypingAttributes(onlyTyping: !current.isEmpty)
            }
        }
    }

    func textViewDidChangeSelection(_ textView: UITextView) {
        guard textView.markedTextRange == nil else { return }
        draft.selection = textView.selectedRange
    }

    func textViewDidEndEditing(_ textView: UITextView) {
        let marked = textView.markedTextRange != nil
        composing = marked
        if !marked {
            let current = textView.text ?? ""
            if draft.content != current { draft.content = current }
            draft.selection = textView.selectedRange
            if let plain = textView as? PlainLibraryTextView {
                plain.applyPendingFontSizeIfNeeded()
            }
        }
    }
}

final class PlainLibraryTextView: UITextView {
    private(set) var appliedFontSize: CGFloat = 0
    private var desiredFontSize: CGFloat = 0

    var hasPendingFontSize: Bool {
        desiredFontSize > 0 && abs(appliedFontSize - desiredFontSize) > 0.01
    }

    static func textAttributes(for size: CGFloat) -> [NSAttributedString.Key: Any] {
        let style = NSMutableParagraphStyle()
        style.lineSpacing = size * 0.48
        return [
            .font: AppFonts.platformFont(size),
            .foregroundColor: UIColor(Theme.foreground),
            .paragraphStyle: style
        ]
    }

    func syncTypingAttributes(onlyTyping: Bool) {
        guard markedTextRange == nil, appliedFontSize > 0 else { return }
        let attrs = Self.textAttributes(for: appliedFontSize)
        if !onlyTyping {
            font = attrs[.font] as? UIFont
            textColor = attrs[.foregroundColor] as? UIColor
        }
        typingAttributes = attrs
    }

    func applyFontSize(_ size: CGFloat, initialContent: String? = nil) {
        desiredFontSize = size
        guard initialContent != nil || abs(appliedFontSize - size) > 0.01 else { return }
        guard markedTextRange == nil else { return }
        appliedFontSize = size
        let attrs = Self.textAttributes(for: size)
        undoManager?.disableUndoRegistration()
        defer { undoManager?.enableUndoRegistration() }
        if let initialContent {
            if initialContent.isEmpty {
                text = ""
                font = attrs[.font] as? UIFont
                textColor = attrs[.foregroundColor] as? UIColor
            } else {
                font = attrs[.font] as? UIFont
                textColor = attrs[.foregroundColor] as? UIColor
                attributedText = NSAttributedString(string: initialContent, attributes: attrs)
            }
            typingAttributes = attrs
            return
        }
        let savedSelection = selectedRange
        if (text ?? "").isEmpty {
            font = attrs[.font] as? UIFont
            textColor = attrs[.foregroundColor] as? UIColor
            typingAttributes = attrs
        } else {
            let fullRange = NSRange(location: 0, length: textStorage.length)
            textStorage.beginEditing()
            textStorage.addAttributes(attrs, range: fullRange)
            textStorage.endEditing()
            typingAttributes = attrs
            if NSMaxRange(savedSelection) <= textStorage.length {
                selectedRange = savedSelection
            }
        }
    }

    func applyPendingFontSizeIfNeeded() {
        if hasPendingFontSize && markedTextRange == nil {
            applyFontSize(desiredFontSize)
        }
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        if action == #selector(UIResponderStandardEditActions.paste(_:))
            || action == #selector(UIResponderStandardEditActions.pasteAndMatchStyle(_:)) {
            return isEditable && UIPasteboard.general.hasStrings
        }
        return super.canPerformAction(action, withSender: sender)
    }

    override func paste(_ sender: Any?) {
        pastePlainText()
    }

    override func pasteAndMatchStyle(_ sender: Any?) {
        pastePlainText()
    }

    private func pastePlainText() {
        guard isEditable, let raw = UIPasteboard.general.string, !raw.isEmpty else { return }
        let plain = raw
            .replacingOccurrences(of: "\r\n", with: "\n")
            .replacingOccurrences(of: "\r", with: "\n")
        if markedTextRange != nil { unmarkText() }
        syncTypingAttributes(onlyTyping: !(text ?? "").isEmpty)
        if let selected = selectedTextRange {
            replace(selected, withText: plain)
        } else {
            insertText(plain)
        }
    }
}

struct LibraryTextEditor: UIViewRepresentable {
    let input: LibraryTextInput
    let size: CGFloat
    var onCancel: (() -> Void)? = nil
    @Environment(\.isEnabled) private var enabled

    func makeUIView(context: Context) -> PlainLibraryTextView {
        let view = PlainLibraryTextView()
        view.backgroundColor = .clear
        view.allowsEditingTextAttributes = false
        view.textContainerInset = .zero
        view.textContainer.lineFragmentPadding = 0
        view.accessibilityLabel = "正文"
        view.smartQuotesType = .no
        view.smartDashesType = .no
        view.keyboardDismissMode = .interactive
        view.isEditable = enabled
        view.applyFontSize(size, initialContent: input.draft.content)
        if let selection = input.draft.selection, NSMaxRange(selection) <= (view.text ?? "").utf16.count {
            view.selectedRange = selection
            view.scrollRangeToVisible(selection)
        }
        input.view = view
        view.delegate = input
        return view
    }

    func updateUIView(_ view: PlainLibraryTextView, context: Context) {
        if view.isEditable != enabled { view.isEditable = enabled }
        view.applyFontSize(size)
    }

    static func dismantleUIView(_ view: PlainLibraryTextView, coordinator: ()) {
        if let input = view.delegate as? LibraryTextInput {
            if view.markedTextRange == nil {
                let current = view.text ?? ""
                if input.draft.content != current { input.draft.content = current }
                input.draft.selection = view.selectedRange
            }
            input.composing = false
            if input.view === view { input.view = nil }
        }
        view.delegate = nil
    }
}
#endif
