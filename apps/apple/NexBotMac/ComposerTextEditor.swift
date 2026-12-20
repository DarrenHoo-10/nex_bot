import AppKit
import SwiftUI

/// Routes shortcuts only after AppKit has finished the input method's marked text.
struct ComposerTextEditor: NSViewRepresentable {
    @Binding var text: String
    var focused: FocusState<Bool>.Binding
    /// Editor font passed in by the host so this file stays standalone for `ComposerTextEditorChecks`.
    var font: NSFont = .systemFont(ofSize: 14)
    /// Called with a picture pasted from the clipboard (PNG bytes and a file name).
    var onPasteImage: (Data, String) -> Void = { _, _ in }
    /// Called with file URLs pasted from the clipboard (images, videos, documents, archives, etc.). When nil, media URLs fall back to `onPasteImage`.
    var onPasteFiles: (([URL]) -> Void)? = nil
    /// Called with a long plain-text paste (> 200 chars). Returning true consumes the paste without mutating the editor.
    var onPasteLongText: (String) -> Bool = { _ in false }
    /// Called with the height of the laid-out text, so the composer can grow with wrapped and multi-line text.
    var onContentHeight: (CGFloat) -> Void = { _ in }
    /// Called whenever IME marked-text composition starts or finishes, so placeholders hide only during active IME input.
    var onComposing: (Bool) -> Void = { _ in }
    var onKey: (UInt16) -> Bool

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = NSScrollView()
        scroll.drawsBackground = false
        scroll.focusRingType = .none
        scroll.hasVerticalScroller = true
        let editor = ComposerNSTextView()
        editor.isRichText = false
        editor.drawsBackground = false
        editor.focusRingType = .none
        editor.font = font
        editor.textColor = .labelColor
        editor.isVerticallyResizable = true
        editor.isHorizontallyResizable = false
        editor.autoresizingMask = [.width]
        editor.textContainer?.widthTracksTextView = true
        editor.textContainer?.containerSize = NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude)
        editor.setAccessibilityLabel("发送给 Agent 的消息")
        editor.delegate = context.coordinator
        scroll.documentView = editor
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        context.coordinator.parent = self
        guard let editor = scroll.documentView as? ComposerNSTextView else { return }
        if editor.font != font { editor.font = font }
        editor.onKey = onKey
        editor.onPasteImage = onPasteImage
        editor.onPasteFiles = onPasteFiles
        editor.onPasteLongText = onPasteLongText
        editor.onContentHeight = onContentHeight
        editor.onComposing = onComposing
        editor.onFocus = { focused.wrappedValue = $0 }
        // Replacing marked text during an update cancels the candidate session.
        if editor.string != text && !editor.hasMarkedText() { editor.string = text }
        DispatchQueue.main.async { [weak editor] in editor?.reportContentHeight() }
        if focused.wrappedValue && editor.window?.firstResponder !== editor {
            DispatchQueue.main.async { [weak editor] in
                guard let editor else { return }
                editor.window?.makeFirstResponder(editor)
            }
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(parent: self) }

    final class Coordinator: NSObject, NSTextViewDelegate {
        var parent: ComposerTextEditor
        init(parent: ComposerTextEditor) { self.parent = parent }
        func textDidChange(_ notification: Notification) {
            guard let editor = notification.object as? NSTextView else { return }
            parent.text = editor.string
            (editor as? ComposerNSTextView)?.reportContentHeight()
        }
    }
}

final class ComposerNSTextView: NSTextView {
    var onKey: (UInt16) -> Bool = { _ in false }
    var onFocus: (Bool) -> Void = { _ in }
    var onPasteImage: (Data, String) -> Void = { _, _ in }
    var onPasteFiles: (([URL]) -> Void)? = nil
    var onPasteLongText: (String) -> Bool = { _ in false }
    var onContentHeight: (CGFloat) -> Void = { _ in }
    var onComposing: (Bool) -> Void = { _ in }
    private var reportedHeight: CGFloat = -1

    /// The laid-out text height; reported only when it changes, and again after a width change re-wraps the text.
    func reportContentHeight() {
        guard let container = textContainer, let layout = layoutManager else { return }
        layout.ensureLayout(for: container)
        let height = ceil(layout.usedRect(for: container).height)
        guard height != reportedHeight else { return }
        reportedHeight = height
        onContentHeight(height)
    }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        DispatchQueue.main.async { [weak self] in self?.reportContentHeight() }
    }

    /// ⌘V with a picture or file on the clipboard attaches it (as the web composer does); text pastes as usual.
    /// The clipboard ⌘V reads (a private pasteboard in checks).
    var pasteboard: NSPasteboard = .general
    override func paste(_ sender: Any?) {
        let board = pasteboard
        let files = (board.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
        if !files.isEmpty {
            let regularFiles = files.filter { (try? $0.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) != true }
            if let onPasteFiles {
                if !regularFiles.isEmpty { onPasteFiles(regularFiles) }
                return
            }
            let media = regularFiles.filter { ["png", "jpg", "jpeg", "gif", "webp", "heic", "tiff", "mp4", "m4v", "webm", "mov"].contains($0.pathExtension.lowercased()) }
            if !media.isEmpty {
                for url in media { if let data = try? Data(contentsOf: url) { onPasteImage(data, url.lastPathComponent) } }
                return
            }
        }
        let hasNonEmptyText = board.string(forType: .string)?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty == false
        if files.isEmpty, !hasNonEmptyText, board.availableType(from: [.png, .tiff]) != nil, let image = NSImage(pasteboard: board),
           let tiff = image.tiffRepresentation, let png = NSBitmapImageRep(data: tiff)?.representation(using: .png, properties: [:]) {
            let stamp = Date().formatted(.dateTime.year().month(.twoDigits).day(.twoDigits).hour(.twoDigits(amPM: .omitted)).minute(.twoDigits).second(.twoDigits))
            onPasteImage(png, "粘贴的图片 \(stamp.replacingOccurrences(of: "/", with: "-").replacingOccurrences(of: ":", with: "-")).png")
            return
        }
        if files.isEmpty, !hasNonEmptyText, let pdf = board.data(forType: .pdf), !pdf.isEmpty {
            let stamp = Date().formatted(.dateTime.year().month(.twoDigits).day(.twoDigits).hour(.twoDigits(amPM: .omitted)).minute(.twoDigits).second(.twoDigits))
            onPasteImage(pdf, "粘贴的文件 \(stamp.replacingOccurrences(of: "/", with: "-").replacingOccurrences(of: ":", with: "-")).pdf")
            return
        }
        if files.isEmpty, let text = board.string(forType: .string), text.count > 200, onPasteLongText(text) {
            return
        }
        super.paste(sender)
    }
    private var imeEndedAt: TimeInterval = -.infinity

    override func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        super.setMarkedText(string, selectedRange: selectedRange, replacementRange: replacementRange)
        onComposing(hasMarkedText())
    }

    override func insertText(_ insertString: Any, replacementRange: NSRange) {
        let wasComposing = hasMarkedText()
        super.insertText(insertString, replacementRange: replacementRange)
        onComposing(hasMarkedText())
        if wasComposing { imeEndedAt = ProcessInfo.processInfo.systemUptime }
    }

    override func unmarkText() {
        let wasComposing = hasMarkedText()
        super.unmarkText()
        onComposing(false)
        if wasComposing { imeEndedAt = ProcessInfo.processInfo.systemUptime }
    }

    override func keyDown(with event: NSEvent) {
        let isReturn = event.keyCode == 36 || event.keyCode == 76
        if hasMarkedText() {
            super.keyDown(with: event)
            return
        }
        if isReturn && event.modifierFlags.contains(.shift) {
            insertNewlineIgnoringFieldEditor(nil)
            return
        }
        if ProcessInfo.processInfo.systemUptime - imeEndedAt < 0.15 {
            if !isReturn { super.keyDown(with: event) }
            return
        }
        if onKey(event.keyCode) { return }
        super.keyDown(with: event)
    }

    override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()
        if accepted { onFocus(true) }
        return accepted
    }

    override func resignFirstResponder() -> Bool {
        let accepted = super.resignFirstResponder()
        if accepted { onFocus(false) }
        return accepted
    }
}
