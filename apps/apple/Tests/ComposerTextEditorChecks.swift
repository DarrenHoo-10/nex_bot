import AppKit
import Foundation

/// Standalone AppKit regression: compile alongside NexBotMac/ComposerTextEditor.swift.
/// No account, server, window or user data is used.
@main
struct ComposerTextEditorChecks {
    @MainActor static func main() {
        let editor = ComposerNSTextView()
        var sends = 0
        editor.onKey = { key in
            guard key == 36 || key == 76 else { return false }
            sends += 1
            return true
        }
        func press(_ modifiers: NSEvent.ModifierFlags = [], key: UInt16 = 36) {
            let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                        timestamp: 0, windowNumber: 0, context: nil,
                                        characters: "\r", charactersIgnoringModifiers: "\r",
                                        isARepeat: false, keyCode: key)!
            editor.keyDown(with: event)
        }
        press()
        precondition(sends == 1, "Plain Enter sends")
        press(.shift)
        precondition(sends == 1 && editor.string.contains("\n"), "Shift+Enter inserts a newline")
        editor.string = ""
        editor.setMarkedText("中文", selectedRange: NSRange(location: 2, length: 0),
                             replacementRange: NSRange(location: NSNotFound, length: 0))
        precondition(editor.hasMarkedText(), "Fixture starts marked text")
        editor.insertText("中文", replacementRange: NSRange(location: NSNotFound, length: 0))
        press()
        precondition(sends == 1, "The confirmation Enter must not send")
        Thread.sleep(forTimeInterval: 0.16)
        press(key: 76)
        precondition(sends == 2, "A later keypad Enter sends")
        // ⌘V with a picture attaches it; a private pasteboard leaves the user's clipboard alone.
        var pasted: [(Data, String)] = []
        editor.onPasteImage = { pasted.append(($0, $1)) }
        editor.pasteboard = NSPasteboard(name: NSPasteboard.Name("nexbot-checks-\(UUID().uuidString)"))
        defer { editor.pasteboard.releaseGlobally() }
        let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 4, pixelsHigh: 3, bitsPerSample: 8, samplesPerPixel: 4,
                                      hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        editor.pasteboard.clearContents()
        editor.pasteboard.setData(bitmap.representation(using: .png, properties: [:])!, forType: .png)
        editor.string = ""
        editor.paste(nil)
        precondition(pasted.count == 1 && pasted[0].1.hasSuffix(".png") && NSImage(data: pasted[0].0)?.size == NSSize(width: 4, height: 3),
                     "A clipboard picture is attached as PNG")
        precondition(editor.string.isEmpty, "A pasted picture inserts no text")
        let file = FileManager.default.temporaryDirectory.appendingPathComponent("nexbot-check-\(UUID().uuidString).jpg")
        try! Data([0xFF, 0xD8, 0xFF, 0xD9]).write(to: file)
        defer { try? FileManager.default.removeItem(at: file) }
        editor.pasteboard.clearContents()
        editor.pasteboard.writeObjects([file as NSURL])
        editor.paste(nil)
        precondition(pasted.count == 2 && pasted[1].1 == file.lastPathComponent && pasted[1].0 == Data([0xFF, 0xD8, 0xFF, 0xD9]),
                     "A copied picture file is attached with its name and bytes")
        var longPasted: [String] = []
        editor.onPasteLongText = { longPasted.append($0); return true }
        let longText = "  line1\n    " + String(repeating: "a", count: 205)
        editor.string = "existing"
        editor.pasteboard.clearContents()
        editor.pasteboard.setString(longText, forType: .string)
        editor.paste(nil)
        precondition(longPasted == [longText] && editor.string == "existing", "A plain-text paste > 200 chars triggers onPasteLongText without mutating existing text")
        var pastedFiles: [URL] = []
        editor.onPasteFiles = { pastedFiles.append(contentsOf: $0) }
        let pdfFile = FileManager.default.temporaryDirectory.appendingPathComponent("nexbot-check-\(UUID().uuidString).pdf")
        try! Data([0x25, 0x50, 0x44, 0x46]).write(to: pdfFile)
        defer { try? FileManager.default.removeItem(at: pdfFile) }
        let tempDir = FileManager.default.temporaryDirectory.appendingPathComponent("nexbot-dir-\(UUID().uuidString)")
        try! FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }
        editor.pasteboard.clearContents()
        editor.pasteboard.writeObjects([pdfFile as NSURL, tempDir as NSURL])
        editor.paste(nil)
        precondition(pastedFiles == [pdfFile], "Copied non-media files go through onPasteFiles while directories are skipped")
        editor.pasteboard.clearContents()
        editor.pasteboard.setData(Data([0x25, 0x50, 0x44, 0x46]), forType: .pdf)
        editor.paste(nil)
        precondition(pasted.count == 3 && pasted[2].1.hasSuffix(".pdf") && pasted[2].0 == Data([0x25, 0x50, 0x44, 0x46]),
                     "Raw clipboard PDF data without text attaches as a PDF file")
        print("ComposerTextEditor: 10 checks passed")
    }
}
