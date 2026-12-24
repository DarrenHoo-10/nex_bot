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
    #if os(macOS)
    weak var view: NSTextView?
    #else
    weak var view: UITextView?
    #endif

    init(_ draft: LibraryDraft) { self.draft = draft }

    func focus() {
        guard let view else { return }
        #if os(macOS)
        view.window?.makeFirstResponder(view)
        #else
        view.becomeFirstResponder()
        #endif
    }

    private func selection() -> NSRange? {
        guard let view else { return nil }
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
        if range.length == 0 && range.location >= 2,
           text.substring(with: NSRange(location: range.location - 2, length: 2)) == "[[" {
            range.location -= 2
            range.length = 2
        } else if typed { return false }
        linkRange = range
        return true
    }

    func link(_ markup: String) {
        guard let range = linkRange, NSMaxRange(range) <= draft.content.utf16.count else { return }
        linkRange = nil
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
        let remove = parts.allSatisfy { $0.hasPrefix(marker) && !(format == .list && $0.hasPrefix("- [ ] ")) }
        let formatted = parts.map { line in
            if remove { return String(line.dropFirst(marker.count)) }
            if format == .checklist && line.hasPrefix("- ") { return marker + String(line.dropFirst(2)) }
            if format == .list && line.hasPrefix("- [ ] ") { return marker + String(line.dropFirst(6)) }
            return marker + line
        }
        let updated = formatted.joined(separator: "\n")
        let delta = updated.utf16.count - value.utf16.count + (trailing ? 1 : 0)
        let caret = max(lines.location, range.location + delta)
        let selected = range.length == 0 ? NSRange(location: caret, length: 0)
            : NSRange(location: lines.location, length: updated.utf16.count)
        replace(lines, with: updated + (trailing ? "\n" : ""), selecting: selected)
    }

    private func replace(_ range: NSRange, with value: String, selecting next: NSRange) {
        guard let view, !draft.saving, draft.receipt == nil else { return }
        focus()
        #if os(macOS)
        view.insertText(value, replacementRange: range)
        guard NSMaxRange(next) <= view.string.utf16.count else { return }
        view.setSelectedRange(next)
        view.scrollRangeToVisible(next)
        draft.content = view.string
        #else
        view.selectedRange = range
        view.insertText(value)
        guard NSMaxRange(next) <= view.text.utf16.count else { return }
        view.selectedRange = next
        view.scrollRangeToVisible(next)
        draft.content = view.text
        #endif
        draft.selection = next
    }
}

#if os(macOS)
extension LibraryTextInput: NSTextViewDelegate {
    func textDidChange(_ notification: Notification) {
        guard let view else { return }
        draft.content = view.string
        draft.selection = view.selectedRange()
    }

    func textViewDidChangeSelection(_ notification: Notification) {
        draft.selection = view?.selectedRange()
    }
}

struct LibraryTextEditor: NSViewRepresentable {
    let input: LibraryTextInput
    let size: CGFloat
    @Environment(\.isEnabled) private var enabled

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSTextView.scrollableTextView()
        scroll.drawsBackground = false
        guard let view = scroll.documentView as? NSTextView else { return scroll }
        view.drawsBackground = false
        view.isRichText = false
        view.allowsUndo = true
        view.isAutomaticQuoteSubstitutionEnabled = false
        view.isAutomaticDashSubstitutionEnabled = false
        view.isAutomaticTextReplacementEnabled = false
        view.isAutomaticLinkDetectionEnabled = false
        view.textContainerInset = .zero
        view.textContainer?.lineFragmentPadding = 0
        view.focusRingType = .none
        view.setAccessibilityLabel("正文")
        let style = NSMutableParagraphStyle()
        style.lineSpacing = size * 0.48
        view.defaultParagraphStyle = style
        view.string = input.draft.content
        view.font = AppFonts.platformFont(size)
        view.textColor = NSColor(Theme.foreground)
        if let selection = input.draft.selection, NSMaxRange(selection) <= view.string.utf16.count {
            view.setSelectedRange(selection)
            view.scrollRangeToVisible(selection)
        }
        input.view = view
        view.delegate = input
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        if let view = input.view, view.isEditable != enabled { view.isEditable = enabled }
    }
}
#else
extension LibraryTextInput: UITextViewDelegate {
    func textViewDidChange(_ textView: UITextView) {
        draft.content = textView.text
        draft.selection = textView.selectedRange
    }

    func textViewDidChangeSelection(_ textView: UITextView) {
        draft.selection = textView.selectedRange
    }
}

struct LibraryTextEditor: UIViewRepresentable {
    let input: LibraryTextInput
    let size: CGFloat
    @Environment(\.isEnabled) private var enabled

    func makeUIView(context: Context) -> UITextView {
        let view = UITextView()
        view.backgroundColor = .clear
        view.textContainerInset = .zero
        view.textContainer.lineFragmentPadding = 0
        view.accessibilityLabel = "正文"
        view.smartQuotesType = .no
        view.smartDashesType = .no
        view.keyboardDismissMode = .interactive
        let style = NSMutableParagraphStyle()
        style.lineSpacing = size * 0.48
        let attributes: [NSAttributedString.Key: Any] = [
            .font: AppFonts.platformFont(size), .foregroundColor: UIColor(Theme.foreground), .paragraphStyle: style
        ]
        view.attributedText = NSAttributedString(string: input.draft.content, attributes: attributes)
        view.typingAttributes = attributes
        if let selection = input.draft.selection, NSMaxRange(selection) <= view.text.utf16.count {
            view.selectedRange = selection
            view.scrollRangeToVisible(selection)
        }
        input.view = view
        view.delegate = input
        return view
    }

    func updateUIView(_ view: UITextView, context: Context) {
        if view.isEditable != enabled { view.isEditable = enabled }
    }
}
#endif
