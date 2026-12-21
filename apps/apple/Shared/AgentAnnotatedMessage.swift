import Foundation
import SwiftUI
import NexClientKit
import NexMarkdown
#if os(macOS)
import AppKit
typealias AgentPlatformColor = NSColor
typealias AgentPlatformFont = NSFont
typealias AgentPlatformView = NSView
#else
import UIKit
typealias AgentPlatformColor = UIColor
typealias AgentPlatformFont = UIFont
typealias AgentPlatformView = UIView
#endif

// MARK: - Note Context Anchoring (parity with src/personal/cli-agents/note-anchor.ts)

struct AgentNoteContext: Sendable, Hashable {
    let prefix: String
    let suffix: String
}

struct AgentNoteAnchorRecord: Sendable, Hashable {
    let blockID: String
    let start: Int
    let end: Int
    let context: AgentNoteContext
}

@MainActor final class AgentNoteAnchorCache {
    static let shared = AgentNoteAnchorCache()
    private var records: [String: AgentNoteAnchorRecord] = [:]

    func record(_ anchor: AgentNoteAnchorRecord, for noteID: String) {
        records[noteID] = anchor
    }

    func anchor(for noteID: String) -> AgentNoteAnchorRecord? {
        records[noteID]
    }

    func remove(_ noteID: String) {
        records.removeValue(forKey: noteID)
    }

    func prune(keeping ids: Set<String>) {
        if records.count > 256 {
            records = records.filter { ids.contains($0.key) }
        }
    }
}

enum AgentNoteAnchor {
    static let contextLength = 24

    static func context(in text: NSString, start: Int, end: Int) -> AgentNoteContext {
        let len = text.length
        let clampedStart = max(0, min(start, len))
        let clampedEnd = max(clampedStart, min(end, len))
        let prefixStart = max(0, clampedStart - contextLength)
        let suffixEnd = min(len, clampedEnd + contextLength)
        var prefix = text.substring(with: NSRange(location: prefixStart, length: clampedStart - prefixStart))
        var suffix = text.substring(with: NSRange(location: clampedEnd, length: suffixEnd - clampedEnd))
        // Avoid slicing a UTF-16 surrogate pair at the far edge.
        if let first = prefix.utf16.first, (0xDC00...0xDFFF).contains(first) {
            prefix = String(prefix.utf16.dropFirst()) ?? ""
        }
        if let last = suffix.utf16.last, (0xD800...0xDBFF).contains(last) {
            suffix = String(suffix.utf16.dropLast()) ?? ""
        }
        return AgentNoteContext(prefix: prefix, suffix: suffix)
    }

    static func offset(
        in text: NSString,
        quote: String,
        start: Int?,
        end: Int?,
        context: AgentNoteContext?
    ) -> Int? {
        let quoteLen = (quote as NSString).length
        guard quoteLen > 0, text.length >= quoteLen else { return nil }

        if let start, let end,
           start >= 0,
           end == start + quoteLen,
           end <= text.length,
           text.substring(with: NSRange(location: start, length: quoteLen)) == quote {
            if let context {
                let prefixOK = matchesPrefix(text, at: start, prefix: context.prefix)
                let suffixOK = matchesSuffix(text, at: end, suffix: context.suffix)
                if prefixOK && suffixOK { return start }
            } else {
                return start
            }
        }

        let first = text.range(of: quote, options: .literal, range: NSRange(location: 0, length: text.length))
        guard first.location != NSNotFound else { return nil }

        let nextSearchStart = first.location + 1
        let second = nextSearchStart < text.length
            ? text.range(of: quote, options: .literal, range: NSRange(location: nextSearchStart, length: text.length - nextSearchStart))
            : NSRange(location: NSNotFound, length: 0)
        if second.location == NSNotFound { return first.location }
        guard let context else { return nil }

        var best: Int?
        var bestScore = 0
        var searchLoc = first.location
        while searchLoc != NSNotFound && searchLoc + quoteLen <= text.length {
            let found = text.range(of: quote, options: .literal, range: NSRange(location: searchLoc, length: text.length - searchLoc))
            guard found.location != NSNotFound else { break }
            let score = contextScore(text: text, start: found.location, end: found.location + quoteLen, context: context)
            if score > bestScore {
                best = found.location
                bestScore = score
            } else if score == bestScore && score > 0 {
                best = nil
            }
            searchLoc = found.location + 1
        }
        return best
    }

    private static func matchesPrefix(_ text: NSString, at start: Int, prefix: String) -> Bool {
        let pLen = (prefix as NSString).length
        guard pLen > 0 else { return true }
        guard start >= pLen else { return false }
        return text.substring(with: NSRange(location: start - pLen, length: pLen)) == prefix
    }

    private static func matchesSuffix(_ text: NSString, at end: Int, suffix: String) -> Bool {
        let sLen = (suffix as NSString).length
        guard sLen > 0 else { return true }
        guard end + sLen <= text.length else { return false }
        return text.substring(with: NSRange(location: end, length: sLen)) == suffix
    }

    private static func contextScore(text: NSString, start: Int, end: Int, context: AgentNoteContext) -> Int {
        let pNS = context.prefix as NSString
        let sNS = context.suffix as NSString
        var left = 0
        while left < pNS.length && start - 1 - left >= 0
                && pNS.character(at: pNS.length - 1 - left) == text.character(at: start - 1 - left) {
            left += 1
        }
        var right = 0
        while right < sNS.length && end + right < text.length
                && sNS.character(at: right) == text.character(at: end + right) {
            right += 1
        }
        guard left + right > 0 else { return 0 }
        let matchedLeft = left > 0 ? text.substring(with: NSRange(location: start - left, length: left)) : ""
        let matchedRight = right > 0 ? text.substring(with: NSRange(location: end, length: right)) : ""
        let matched = matchedLeft + matchedRight
        let hasAlphaNum = matched.unicodeScalars.contains { CharacterSet.alphanumerics.contains($0) }
        return hasAlphaNum ? left + right : 0
    }
}

// MARK: - Selection & Annotation Coordinator

struct AgentMessageAnnotation: Equatable, Identifiable {
    let note: CliNote
    let num: Int
    let isDraft: Bool
    let isActive: Bool
    let anchor: AgentNoteAnchorRecord?
    var id: String { note.id }
}

@Observable
@MainActor final class AgentSelectionCoordinator {
    struct ActiveSelection: Equatable {
        let ownerID: UUID
        let messageID: String
        let blockID: String
        let quote: String
        let start: Int
        let end: Int
        let context: AgentNoteContext
        let anchorRect: CGRect
        let existingNoteID: String?
    }

    struct EditingNote: Equatable {
        let note: CliNote
        let blockID: String?
        let context: AgentNoteContext?
        let isExisting: Bool
        let anchorRect: CGRect
        var draftBody: String
    }

    struct IndexedNote: Equatable {
        let note: CliNote
        let num: Int
    }

    var activeSelection: ActiveSelection? = nil
    var editingNote: EditingNote? = nil
    var copyError: String = ""
    var sideError: String = ""
    var sidePending: Bool = false

    private(set) var indexedNotesByMessage: [String: [IndexedNote]] = [:]
    private(set) var totalNotesCount: Int = 0
    private var maxNoteNum: Int = 0

    @ObservationIgnored weak var hostView: AgentPlatformView?
    #if os(macOS)
    @ObservationIgnored var activeMenuFrame: CGRect = .zero
    #endif
    @ObservationIgnored private var clearSelectionHandlers: [UUID: () -> Void] = [:]

    func syncNotes(_ notes: [CliNote]) {
        var grouped: [String: [IndexedNote]] = [:]
        var maxNum = 0
        for (index, note) in notes.enumerated() {
            grouped[note.message, default: []].append(IndexedNote(note: note, num: index + 1))
            if note.num > maxNum { maxNum = note.num }
        }
        if indexedNotesByMessage != grouped {
            indexedNotesByMessage = grouped
        }
        if totalNotesCount != notes.count {
            totalNotesCount = notes.count
        }
        maxNoteNum = maxNum
        if let editing = editingNote, editing.isExisting, !notes.contains(where: { $0.id == editing.note.id }) {
            editingNote = nil
        }
    }

    func annotations(for messageID: String) -> [AgentMessageAnnotation] {
        let saved = indexedNotesByMessage[messageID] ?? []
        let activeEditingID = editingNote?.note.id
        var result: [AgentMessageAnnotation] = saved.map { entry in
            AgentMessageAnnotation(
                note: entry.note,
                num: entry.num,
                isDraft: false,
                isActive: activeEditingID == entry.note.id,
                anchor: AgentNoteAnchorCache.shared.anchor(for: entry.note.id)
            )
        }
        if let editing = editingNote,
           editing.note.message == messageID,
           !editing.isExisting,
           !saved.contains(where: { $0.note.id == editing.note.id }) {
            let draftAnchor: AgentNoteAnchorRecord? = if let blockID = editing.blockID,
                                                         let start = editing.note.start,
                                                         let end = editing.note.end,
                                                         let ctx = editing.context {
                AgentNoteAnchorRecord(blockID: blockID, start: start, end: end, context: ctx)
            } else {
                nil
            }
            result.append(AgentMessageAnnotation(
                note: editing.note,
                num: totalNotesCount + 1,
                isDraft: true,
                isActive: true,
                anchor: draftAnchor
            ))
        }
        return result
    }

    func registerOwner(_ id: UUID, clearSelection: @escaping () -> Void) {
        clearSelectionHandlers[id] = clearSelection
    }

    func unregisterOwner(_ id: UUID) {
        clearSelectionHandlers.removeValue(forKey: id)
        if activeSelection?.ownerID == id {
            activeSelection = nil
        }
    }

    func clearOtherSelections(except ownerID: UUID?) {
        for (id, clear) in clearSelectionHandlers where id != ownerID {
            clear()
        }
    }

    func beginSelectionDrag(ownerID: UUID) {
        clearOtherSelections(except: ownerID)
        if activeSelection != nil {
            activeSelection = nil
        }
        if editingNote != nil {
            editingNote = nil
        }
        copyError = ""
        sideError = ""
    }

    func reportSelection(_ selection: ActiveSelection) {
        clearOtherSelections(except: selection.ownerID)
        editingNote = nil
        copyError = ""
        sideError = ""
        activeSelection = selection
    }

    func clearSelection(from ownerID: UUID) {
        if activeSelection?.ownerID == ownerID {
            activeSelection = nil
            copyError = ""
            sideError = ""
        }
    }

    func startWritingNote(currentNotes: [CliNote]) {
        guard let sel = activeSelection else { return }
        let existing = sel.existingNoteID.flatMap { id in currentNotes.first { $0.id == id } }
        let note = existing ?? CliNote(
            id: UUID().uuidString,
            message: sel.messageID,
            num: maxNoteNum + 1,
            start: sel.start,
            end: sel.end,
            quote: sel.quote,
            body: ""
        )
        let owner = sel.ownerID
        activeSelection = nil
        copyError = ""
        sideError = ""
        editingNote = EditingNote(
            note: note,
            blockID: sel.blockID,
            context: sel.context,
            isExisting: existing != nil,
            anchorRect: sel.anchorRect,
            draftBody: existing?.body ?? ""
        )
        clearSelectionHandlers[owner]?()
    }

    func openExistingNote(_ note: CliNote, anchorRect: CGRect) {
        if let current = editingNote, current.isExisting, current.note.id == note.id {
            editingNote = nil
            return
        }
        clearOtherSelections(except: nil)
        activeSelection = nil
        copyError = ""
        sideError = ""
        editingNote = EditingNote(
            note: note,
            blockID: AgentNoteAnchorCache.shared.anchor(for: note.id)?.blockID,
            context: AgentNoteAnchorCache.shared.anchor(for: note.id)?.context,
            isExisting: true,
            anchorRect: anchorRect,
            draftBody: note.body
        )
    }

    func dismissAll(clearNativeSelection: Bool = true) {
        activeSelection = nil
        editingNote = nil
        copyError = ""
        sideError = ""
        sidePending = false
        if clearNativeSelection {
            clearOtherSelections(except: nil)
        }
    }

    func dismissMenuOnly(clearNativeSelection: Bool = false) {
        guard activeSelection != nil else { return }
        let owner = activeSelection?.ownerID
        activeSelection = nil
        copyError = ""
        sideError = ""
        if clearNativeSelection, let owner {
            clearSelectionHandlers[owner]?()
        }
    }
}

private struct AgentSelectionCoordinatorKey: EnvironmentKey {
    static var defaultValue: AgentSelectionCoordinator? { nil }
}

private struct AgentAnnotationMessageIDKey: EnvironmentKey {
    static var defaultValue: String? { nil }
}

extension EnvironmentValues {
    var agentSelectionCoordinator: AgentSelectionCoordinator? {
        get { self[AgentSelectionCoordinatorKey.self] }
        set { self[AgentSelectionCoordinatorKey.self] = newValue }
    }

    var agentAnnotationMessageID: String? {
        get { self[AgentAnnotationMessageIDKey.self] }
        set { self[AgentAnnotationMessageIDKey.self] = newValue }
    }
}

// MARK: - Conversation Coordinate Host Bridge

#if os(macOS)
private final class AgentFlippedHostNSView: NSView {
    override var isFlipped: Bool { true }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

struct AgentCoordinateHostBridge: NSViewRepresentable {
    let coordinator: AgentSelectionCoordinator

    func makeNSView(context: Context) -> NSView {
        let view = AgentFlippedHostNSView(frame: .zero)
        view.wantsLayer = false
        coordinator.hostView = view
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        if coordinator.hostView !== nsView {
            coordinator.hostView = nsView
        }
    }

    static func dismantleNSView(_ nsView: NSView, coordinator: ()) {
        // weak reference clears automatically
    }
}
#else
private final class AgentPassthroughHostUIView: UIView {
    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? { nil }
}

struct AgentCoordinateHostBridge: UIViewRepresentable {
    let coordinator: AgentSelectionCoordinator

    func makeUIView(context: Context) -> UIView {
        let view = AgentPassthroughHostUIView(frame: .zero)
        view.backgroundColor = .clear
        view.isUserInteractionEnabled = false
        coordinator.hostView = view
        return view
    }

    func updateUIView(_ uiView: UIView, context: Context) {
        if coordinator.hostView !== uiView {
            coordinator.hostView = uiView
        }
    }
}
#endif

// MARK: - NSAttributedString Builders for Selectable Markdown & User Messages

@MainActor enum AgentAttributedBuilder {
    static func annotationHighlightColor(isDark: Bool, isActive: Bool) -> AgentPlatformColor {
        #if os(macOS)
        if isDark {
            return NSColor(hex: 0x3898FF, alpha: isActive ? 0.44 : 0.36)
        }
        return NSColor(hex: 0x0B84FF, alpha: isActive ? 0.32 : 0.24)
        #else
        if isDark {
            return UIColor(hex: 0x3898FF, alpha: isActive ? 0.44 : 0.36)
        }
        return UIColor(hex: 0x0B84FF, alpha: isActive ? 0.32 : 0.24)
        #endif
    }

    static func platformColor(_ color: Color) -> AgentPlatformColor {
        #if os(macOS)
        NSColor(color)
        #else
        UIColor(color)
        #endif
    }

    static func platformFont(_ size: CGFloat, weight: Font.Weight = .regular, italic: Bool = false) -> AgentPlatformFont {
        let base = AppFonts.platformFont(size, weight: weight)
        guard italic else { return base }
        #if os(macOS)
        return NSFont(descriptor: base.fontDescriptor.withSymbolicTraits(.italic), size: size) ?? base
        #else
        return base.fontDescriptor.withSymbolicTraits(.traitItalic).map { UIFont(descriptor: $0, size: size) } ?? base
        #endif
    }

    static func monospacedFont(_ size: CGFloat, bold: Bool, boldWeight: Font.Weight) -> AgentPlatformFont {
        let monoSize = max(11, size * 0.87)
        #if os(macOS)
        let nsWeight: NSFont.Weight = if !bold {
            .regular
        } else {
            switch boldWeight {
            case .bold, .heavy, .black: .bold
            case .semibold: .semibold
            case .medium: .medium
            default: .regular
            }
        }
        return .monospacedSystemFont(ofSize: monoSize, weight: nsWeight)
        #else
        let uiWeight: UIFont.Weight = if !bold {
            .regular
        } else {
            switch boldWeight {
            case .bold, .heavy, .black: .bold
            case .semibold: .semibold
            case .medium: .medium
            default: .regular
            }
        }
        return .monospacedSystemFont(ofSize: monoSize, weight: uiWeight)
        #endif
    }

    static func paragraphStyle(
        lineSpacing: CGFloat,
        spacingBefore: CGFloat = 0,
        spacingAfter: CGFloat = 0,
        firstLineHeadIndent: CGFloat = 0,
        headIndent: CGFloat = 0,
        alignment: TextAlignment = .leading
    ) -> NSParagraphStyle {
        let style = NSMutableParagraphStyle()
        style.lineSpacing = lineSpacing
        style.paragraphSpacingBefore = spacingBefore
        style.paragraphSpacing = spacingAfter
        style.firstLineHeadIndent = firstLineHeadIndent
        style.headIndent = headIndent
        style.lineBreakMode = .byWordWrapping
        style.alignment = switch alignment {
        case .leading: .natural
        case .center: .center
        case .trailing: .right
        }
        return style
    }

    static func inlineAttributed(
        _ nodes: [ChatInline],
        fontSize: CGFloat,
        bold: Bool = false,
        boldWeight: Font.Weight = .semibold,
        italic: Bool = false,
        ink: Color,
        onAccent: Bool,
        linkFiles: Bool,
        lineSpacingFactor: CGFloat = 0.46,
        alignment: TextAlignment = .leading,
        tracking: CGFloat = 0
    ) -> NSAttributedString {
        let result = NSMutableAttributedString()
        let baseInk = platformColor(ink)
        let linkColor = platformColor(onAccent ? Theme.onUserBubble : Theme.brandInk)
        let codeBg = platformColor(onAccent ? Theme.onUserBubble.opacity(0.16) : Theme.wash)
        let fileCodeBg = platformColor(onAccent ? Theme.onUserBubble.opacity(0.18) : Theme.brandSoft)
        appendInlines(
            nodes,
            to: result,
            size: fontSize,
            bold: bold,
            boldWeight: boldWeight,
            italic: italic,
            baseInk: baseInk,
            linkColor: linkColor,
            codeBg: codeBg,
            fileCodeBg: fileCodeBg,
            linkFiles: linkFiles,
            tracking: tracking
        )
        let style = paragraphStyle(lineSpacing: fontSize * lineSpacingFactor, alignment: alignment)
        if result.length > 0 {
            result.addAttribute(.paragraphStyle, value: style, range: NSRange(location: 0, length: result.length))
        }
        return result
    }

    static func literalAttributed(
        _ text: String,
        fontSize: CGFloat,
        ink: Color,
        lineSpacingFactor: CGFloat = 0.46
    ) -> NSAttributedString {
        let style = paragraphStyle(lineSpacing: fontSize * lineSpacingFactor)
        return NSAttributedString(
            string: text,
            attributes: [
                .font: platformFont(fontSize),
                .foregroundColor: platformColor(ink),
                .paragraphStyle: style,
            ]
        )
    }

    static func sentFileAttributed(
        _ text: String,
        fontSize: CGFloat,
        lineSpacing: CGFloat,
        ink: Color,
        linkSentFiles: Bool
    ) -> NSAttributedString {
        let style = paragraphStyle(lineSpacing: lineSpacing)
        let font = platformFont(fontSize)
        let baseInk = platformColor(ink)
        let baseAttrs: [NSAttributedString.Key: Any] = [
            .font: font,
            .foregroundColor: baseInk,
            .paragraphStyle: style,
        ]
        guard linkSentFiles else {
            return NSAttributedString(string: text, attributes: baseAttrs)
        }
        let matches = CliFileRefs.sentFiles(in: text)
        guard !matches.isEmpty else {
            return NSAttributedString(string: text, attributes: baseAttrs)
        }
        let result = NSMutableAttributedString()
        let accent = platformColor(Theme.nexAgentAccent)
        var cursor = text.startIndex
        for (range, label, ref) in matches {
            guard let url = ChatLinks.url(for: ref) else { continue }
            if cursor < range.lowerBound {
                result.append(NSAttributedString(string: String(text[cursor..<range.lowerBound]), attributes: baseAttrs))
            }
            var linkAttrs = baseAttrs
            linkAttrs[.link] = url
            linkAttrs[.foregroundColor] = accent
            linkAttrs[.underlineStyle] = NSUnderlineStyle.single.rawValue
            result.append(NSAttributedString(string: label, attributes: linkAttrs))
            cursor = range.upperBound
        }
        if cursor < text.endIndex {
            result.append(NSAttributedString(string: String(text[cursor...]), attributes: baseAttrs))
        }
        return result
    }

    /// True if a `ChatBlock` can participate in a single merged prose `NSAttributedString`
    /// (allowing smooth cross-paragraph, cross-heading, and cross-list-item selection).
    static func isMergeableProseBlock(_ block: ChatBlock, onAccent: Bool) -> Bool {
        switch block {
        case .paragraph, .literal:
            return true
        case .heading(let level, _):
            return level != 1 || onAccent
        case .list(_, let items):
            return items.allSatisfy { item in
                item.checked == nil && item.blocks.allSatisfy { child in
                    switch child {
                    case .paragraph, .literal: true
                    case .heading(let l, _): l != 1 || onAccent
                    case .list(_, _): isMergeableProseBlock(child, onAccent: onAccent)
                    default: false
                    }
                }
            }
        default:
            return false
        }
    }

    /// Builds a single `NSAttributedString` for a contiguous run of mergeable prose blocks
    /// (paragraphs, headings, bullet/numbered lists, and literals).
    static func proseRunAttributed(
        _ blocks: [ChatBlock],
        fontSize: CGFloat,
        ink: Color,
        onAccent: Bool,
        linkFiles: Bool,
        inList: Bool = false,
        listDepth: Int = 0,
        unorderedDepth: Int = 0
    ) -> NSAttributedString {
        let result = NSMutableAttributedString()
        let baseInk = platformColor(ink)
        let markerColor = platformColor(onAccent ? ink.opacity(0.78) : Theme.muted)
        let linkColor = platformColor(onAccent ? Theme.onUserBubble : Theme.brandInk)
        let codeBg = platformColor(onAccent ? Theme.onUserBubble.opacity(0.16) : Theme.wash)
        let fileCodeBg = platformColor(onAccent ? Theme.onUserBubble.opacity(0.18) : Theme.brandSoft)
        let blockGap: CGFloat = inList ? fontSize * 0.42 : fontSize * 0.72

        func appendParagraphBreak() {
            guard result.length > 0 else { return }
            let tail = result.attributes(at: result.length - 1, effectiveRange: nil)
            var attrs: [NSAttributedString.Key: Any] = [:]
            if let font = tail[.font] { attrs[.font] = font }
            if let style = tail[.paragraphStyle] { attrs[.paragraphStyle] = style }
            result.append(NSAttributedString(string: "\n", attributes: attrs))
        }

        func appendProseBlock(
            _ block: ChatBlock,
            isFirstInRun: Bool,
            depth: Int,
            uDepth: Int,
            extraIndent: CGFloat
        ) {
            switch block {
            case .paragraph(let content):
                appendParagraphBreak()
                let start = result.length
                appendInlines(
                    content, to: result, size: fontSize, bold: false, boldWeight: .semibold, italic: false,
                    baseInk: baseInk, linkColor: linkColor, codeBg: codeBg, fileCodeBg: fileCodeBg, linkFiles: linkFiles, tracking: 0
                )
                let style = paragraphStyle(
                    lineSpacing: fontSize * 0.46,
                    spacingBefore: isFirstInRun ? 0 : blockGap,
                    firstLineHeadIndent: extraIndent,
                    headIndent: extraIndent
                )
                applyParagraphStyle(style, to: result, from: start)

            case .literal(let text):
                appendParagraphBreak()
                let start = result.length
                result.append(NSAttributedString(
                    string: text,
                    attributes: [.font: platformFont(fontSize), .foregroundColor: baseInk]
                ))
                let style = paragraphStyle(
                    lineSpacing: fontSize * 0.46,
                    spacingBefore: isFirstInRun ? 0 : blockGap,
                    firstLineHeadIndent: extraIndent,
                    headIndent: extraIndent
                )
                applyParagraphStyle(style, to: result, from: start)

            case .heading(let level, let content):
                let clamped = max(1, min(6, level))
                let scale: CGFloat = switch clamped {
                case 1: 1.28
                case 2: 1.15
                case 3: 1.05
                default: 1.0
                }
                let headingSize = fontSize * scale
                let topPad: CGFloat = if isFirstInRun {
                    0
                } else {
                    switch clamped {
                    case 1: fontSize * 1.15
                    case 2: fontSize * 1.05
                    default: fontSize * 0.85
                    }
                }
                appendParagraphBreak()
                let start = result.length
                appendInlines(
                    content, to: result, size: headingSize, bold: true, boldWeight: .semibold, italic: false,
                    baseInk: baseInk, linkColor: linkColor, codeBg: codeBg, fileCodeBg: fileCodeBg,
                    linkFiles: linkFiles, tracking: clamped <= 2 ? -0.2 : -0.1
                )
                let style = paragraphStyle(
                    lineSpacing: headingSize * 0.22,
                    spacingBefore: topPad,
                    spacingAfter: clamped <= 2 ? 2 : 0,
                    firstLineHeadIndent: extraIndent,
                    headIndent: extraIndent
                )
                applyParagraphStyle(style, to: result, from: start)

            case .list(let startNumber, let items):
                let isOrdered = startNumber != nil
                let nextUDepth = isOrdered ? uDepth : uDepth + 1
                let itemGap: CGFloat = depth == 0 ? (isOrdered ? 9 : 7) : 5
                let bulletGlyph: String = switch uDepth {
                case 0: "•"
                case 1: "◦"
                default: "▪"
                }
                let bulletSize: CGFloat = uDepth >= 2 ? fontSize * 0.72 : fontSize * 0.95
                let leadIndent = extraIndent + (depth == 0 ? 4 : 2)
                let markerWidth: CGFloat = isOrdered ? max(fontSize * 1.65, 24) : 18
                let bodyIndent = leadIndent + markerWidth

                for (itemIdx, item) in items.enumerated() {
                    let markerText = startNumber.map { "\($0 + itemIdx)." } ?? bulletGlyph
                    let markerFont: AgentPlatformFont = isOrdered
                        ? platformFont(fontSize * 0.94, weight: .medium)
                        : platformFont(bulletSize, weight: .medium)

                    for (childIdx, child) in item.blocks.enumerated() {
                        let firstOfList = isFirstInRun && itemIdx == 0 && childIdx == 0
                        let beforeGap: CGFloat = if firstOfList {
                            0
                        } else if itemIdx == 0 && childIdx == 0 {
                            depth == 0 ? blockGap : 4
                        } else if childIdx == 0 {
                            itemGap
                        } else {
                            fontSize * 0.36
                        }

                        if case .list = child {
                            appendProseBlock(child, isFirstInRun: false, depth: depth + 1, uDepth: nextUDepth, extraIndent: bodyIndent)
                            continue
                        }

                        appendParagraphBreak()
                        let start = result.length
                        if childIdx == 0 {
                            result.append(NSAttributedString(
                                string: "\(markerText)\t",
                                attributes: [.font: markerFont, .foregroundColor: markerColor]
                            ))
                        }

                        switch child {
                        case .paragraph(let inlines):
                            appendInlines(
                                inlines, to: result, size: fontSize, bold: false, boldWeight: .semibold, italic: false,
                                baseInk: baseInk, linkColor: linkColor, codeBg: codeBg, fileCodeBg: fileCodeBg, linkFiles: linkFiles, tracking: 0
                            )
                        case .literal(let text):
                            result.append(NSAttributedString(string: text, attributes: [.font: platformFont(fontSize), .foregroundColor: baseInk]))
                        case .heading(let lvl, let inlines):
                            let scale: CGFloat = lvl == 2 ? 1.15 : lvl == 3 ? 1.05 : 1.0
                            appendInlines(
                                inlines, to: result, size: fontSize * scale, bold: true, boldWeight: .semibold, italic: false,
                                baseInk: baseInk, linkColor: linkColor, codeBg: codeBg, fileCodeBg: fileCodeBg, linkFiles: linkFiles, tracking: -0.1
                            )
                        default:
                            break
                        }

                        let style = NSMutableParagraphStyle()
                        style.lineSpacing = fontSize * 0.46
                        style.paragraphSpacingBefore = beforeGap
                        style.firstLineHeadIndent = childIdx == 0 ? leadIndent : bodyIndent
                        style.headIndent = bodyIndent
                        style.tabStops = [NSTextTab(textAlignment: .left, location: bodyIndent)]
                        style.lineBreakMode = .byWordWrapping
                        applyParagraphStyle(style, to: result, from: start)
                    }
                }
            default:
                break
            }
        }

        for (idx, block) in blocks.enumerated() {
            appendProseBlock(block, isFirstInRun: idx == 0, depth: listDepth, uDepth: unorderedDepth, extraIndent: 0)
        }
        return result
    }

    private static func applyParagraphStyle(_ style: NSParagraphStyle, to target: NSMutableAttributedString, from start: Int) {
        guard target.length > start else { return }
        target.addAttribute(.paragraphStyle, value: style, range: NSRange(location: start, length: target.length - start))
    }

    private static func plainText(_ nodes: [ChatInline]) -> String {
        nodes.map { node in
            switch node {
            case .text(let s), .code(let s): return s
            case .emphasis(let c), .strong(let c), .strikethrough(let c), .link(_, let c): return plainText(c)
            case .image(_, let alt): return alt
            }
        }.joined()
    }

    private static func fileLink(_ destination: String, label: String, allowPaths: Bool = true) -> URL? {
        if let id = AttachmentLink.inlineID(from: destination) {
            return ChatLinks.url(forAttachment: id, name: label)
        }
        guard allowPaths, let ref = CliFileRefs.parse(destination, loose: true) else { return nil }
        return ChatLinks.url(for: ref)
    }

    private static func appendInlines(
        _ nodes: [ChatInline],
        to target: NSMutableAttributedString,
        size: CGFloat,
        bold: Bool,
        boldWeight: Font.Weight,
        italic: Bool,
        baseInk: AgentPlatformColor,
        linkColor: AgentPlatformColor,
        codeBg: AgentPlatformColor,
        fileCodeBg: AgentPlatformColor,
        linkFiles: Bool,
        tracking: CGFloat
    ) {
        let regularFont = platformFont(size, weight: bold ? boldWeight : .regular, italic: italic)
        for node in nodes {
            switch node {
            case .text(let text):
                var attrs: [NSAttributedString.Key: Any] = [.font: regularFont, .foregroundColor: baseInk]
                if tracking != 0 { attrs[.kern] = tracking }
                if linkFiles {
                    let matches = CliFileRefs.find(in: text)
                    if matches.isEmpty {
                        target.append(NSAttributedString(string: text, attributes: attrs))
                    } else {
                        var cursor = text.startIndex
                        for (range, label, ref) in matches {
                            guard let url = ChatLinks.url(for: ref) else { continue }
                            if cursor < range.lowerBound {
                                target.append(NSAttributedString(string: String(text[cursor..<range.lowerBound]), attributes: attrs))
                            }
                            var linkAttrs = attrs
                            linkAttrs[.link] = url
                            linkAttrs[.foregroundColor] = linkColor
                            linkAttrs[.underlineStyle] = NSUnderlineStyle.single.rawValue
                            target.append(NSAttributedString(string: label, attributes: linkAttrs))
                            cursor = range.upperBound
                        }
                        if cursor < text.endIndex {
                            target.append(NSAttributedString(string: String(text[cursor...]), attributes: attrs))
                        }
                    }
                } else {
                    target.append(NSAttributedString(string: text, attributes: attrs))
                }

            case .image(let destination, let alt):
                let label = alt.isEmpty ? "图片" : alt
                var attrs: [NSAttributedString.Key: Any] = [.font: regularFont, .foregroundColor: baseInk]
                if tracking != 0 { attrs[.kern] = tracking }
                if linkFiles, let destination, let url = fileLink(destination, label: alt) {
                    attrs[.link] = url
                    attrs[.foregroundColor] = linkColor
                    attrs[.underlineStyle] = NSUnderlineStyle.single.rawValue
                }
                target.append(NSAttributedString(string: label, attributes: attrs))

            case .code(let text):
                let fileURL: URL? = linkFiles
                    ? CliFileRefs.parse(text).flatMap { ChatLinks.url(for: $0) }
                    : (FilePathMatcher.isFilePath(text) ? ChatLinks.url(forPath: text) : nil)
                var attrs: [NSAttributedString.Key: Any] = [
                    .font: monospacedFont(size, bold: bold, boldWeight: boldWeight),
                    .foregroundColor: fileURL != nil ? linkColor : baseInk,
                    .backgroundColor: fileURL != nil ? fileCodeBg : codeBg,
                ]
                if let url = fileURL {
                    attrs[.link] = url
                }
                target.append(NSAttributedString(string: text, attributes: attrs))

            case .emphasis(let children):
                appendInlines(
                    children, to: target, size: size, bold: bold, boldWeight: boldWeight, italic: true,
                    baseInk: baseInk, linkColor: linkColor, codeBg: codeBg, fileCodeBg: fileCodeBg,
                    linkFiles: linkFiles, tracking: tracking
                )

            case .strong(let children):
                appendInlines(
                    children, to: target, size: size, bold: true, boldWeight: boldWeight, italic: italic,
                    baseInk: baseInk, linkColor: linkColor, codeBg: codeBg, fileCodeBg: fileCodeBg,
                    linkFiles: linkFiles, tracking: tracking
                )

            case .strikethrough(let children):
                let start = target.length
                appendInlines(
                    children, to: target, size: size, bold: bold, boldWeight: boldWeight, italic: italic,
                    baseInk: baseInk, linkColor: linkColor, codeBg: codeBg, fileCodeBg: fileCodeBg,
                    linkFiles: linkFiles, tracking: tracking
                )
                if target.length > start {
                    target.addAttribute(.strikethroughStyle, value: NSUnderlineStyle.single.rawValue, range: NSRange(location: start, length: target.length - start))
                }

            case .link(let destination, let children):
                var resolvedURL: URL?
                if let destination {
                    if let url = URL(string: destination), Markdown.isOpenable(url) {
                        resolvedURL = url
                    } else {
                        resolvedURL = fileLink(destination, label: plainText(children), allowPaths: linkFiles)
                    }
                }
                let start = target.length
                appendInlines(
                    children, to: target, size: size, bold: bold, boldWeight: boldWeight, italic: italic,
                    baseInk: baseInk, linkColor: linkColor, codeBg: codeBg, fileCodeBg: fileCodeBg,
                    linkFiles: false, tracking: tracking
                )
                if target.length > start {
                    let fullRange = NSRange(location: start, length: target.length - start)
                    if let resolvedURL {
                        target.addAttribute(.link, value: resolvedURL, range: fullRange)
                        target.addAttribute(.foregroundColor, value: linkColor, range: fullRange)
                        target.addAttribute(.underlineStyle, value: NSUnderlineStyle.single.rawValue, range: fullRange)
                    } else {
                        target.removeAttribute(.link, range: fullRange)
                    }
                }
            }
        }
    }
}

// MARK: - Selectable Text with Inline Highlights & Numbered Pin Badges

struct AgentInlineHighlight: Equatable {
    let id: String
    let note: CliNote
    let num: Int
    let range: NSRange
    let isDraft: Bool
    let isActive: Bool
}

private struct AgentPinLayout: Identifiable, Equatable {
    let id: String
    let note: CliNote
    let num: Int
    let point: CGPoint
    let isDraft: Bool
    let isActive: Bool

    static func sameGeometry(_ lhs: [Self], _ rhs: [Self]) -> Bool {
        guard lhs.count == rhs.count else { return false }
        for (a, b) in zip(lhs, rhs) {
            if a.id != b.id || a.num != b.num || a.isDraft != b.isDraft || a.isActive != b.isActive
                || a.note.body != b.note.body
                || Int(a.point.x.rounded()) != Int(b.point.x.rounded())
                || Int(a.point.y.rounded()) != Int(b.point.y.rounded()) {
                return false
            }
        }
        return true
    }
}

/// Scratch TextKit 1 measurer for `sizeThatFits` so SwiftUI layout queries never mutate live text view state.
@MainActor enum AgentTextMeasurer {
    private static let storage = NSTextStorage()
    private static let layoutManager: NSLayoutManager = {
        let lm = NSLayoutManager()
        storage.addLayoutManager(lm)
        return lm
    }()
    private static let container: NSTextContainer = {
        let tc = NSTextContainer(size: .zero)
        tc.lineFragmentPadding = 0
        layoutManager.addTextContainer(tc)
        return tc
    }()

    private static func measuredHeight(used: CGRect) -> CGFloat {
        var maxY = max(used.height, used.maxY)
        let extra = layoutManager.extraLineFragmentRect
        if extra.height > 0 {
            maxY = max(maxY, extra.maxY)
        }
        return max(1, ceil(maxY))
    }

    static func measure(_ attributed: NSAttributedString, proposedWidth: CGFloat?, hug: Bool) -> CGSize {
        guard attributed.length > 0 else {
            if !hug, let width = proposedWidth, width.isFinite, width > 1 {
                return CGSize(width: width, height: 1)
            }
            return CGSize(width: 0, height: 1)
        }
        storage.setAttributedString(attributed)
        if hug {
            container.size = CGSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
            layoutManager.ensureLayout(for: container)
            let natural = layoutManager.usedRect(for: container)
            let natW = ceil(natural.width)
            if let maxW = proposedWidth, maxW.isFinite, maxW > 1, natW > maxW {
                container.size = CGSize(width: maxW, height: CGFloat.greatestFiniteMagnitude)
                layoutManager.ensureLayout(for: container)
                let wrapped = layoutManager.usedRect(for: container)
                return CGSize(width: maxW, height: measuredHeight(used: wrapped))
            }
            return CGSize(width: max(1, natW), height: measuredHeight(used: natural))
        }
        if let width = proposedWidth, width.isFinite, width > 1 {
            container.size = CGSize(width: width, height: CGFloat.greatestFiniteMagnitude)
            layoutManager.ensureLayout(for: container)
            let used = layoutManager.usedRect(for: container)
            return CGSize(width: width, height: measuredHeight(used: used))
        }
        container.size = CGSize(width: CGFloat.greatestFiniteMagnitude, height: CGFloat.greatestFiniteMagnitude)
        layoutManager.ensureLayout(for: container)
        let used = layoutManager.usedRect(for: container)
        return CGSize(width: max(1, ceil(used.width)), height: measuredHeight(used: used))
    }
}

@MainActor private final class AgentBadgeOpenerBox {
    var open: ((AgentPinLayout) -> Void)?
}

struct AgentSelectableText: View {
    let messageID: String
    let blockID: String
    let attributed: NSAttributedString
    let styleSignature: Int
    var hug: Bool = false
    let coordinator: AgentSelectionCoordinator

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.openURL) private var openURL
    @State private var pins: [AgentPinLayout] = []
    @State private var badgeOpener = AgentBadgeOpenerBox()

    private func resolveHighlights(from annotations: [AgentMessageAnnotation]) -> [AgentInlineHighlight] {
        guard !annotations.isEmpty, attributed.length > 0 else { return [] }
        let nsText = attributed.string as NSString
        var resolved: [AgentInlineHighlight] = []
        for entry in annotations {
            let note = entry.note
            let quoteLen = (note.quote as NSString).length
            guard quoteLen > 0, quoteLen <= nsText.length else { continue }
            if let anchor = entry.anchor, anchor.blockID != blockID {
                continue
            }
            let startHint = entry.anchor?.start ?? note.start
            let endHint = entry.anchor?.end ?? note.end
            guard let offset = AgentNoteAnchor.offset(
                in: nsText,
                quote: note.quote,
                start: startHint,
                end: endHint,
                context: entry.anchor?.context
            ) else { continue }
            let range = NSRange(location: offset, length: quoteLen)
            guard NSMaxRange(range) <= nsText.length else { continue }
            resolved.append(AgentInlineHighlight(
                id: note.id,
                note: note,
                num: entry.num,
                range: range,
                isDraft: entry.isDraft,
                isActive: entry.isActive
            ))
        }
        return resolved
    }

    var body: some View {
        let annotations = coordinator.annotations(for: messageID)
        let highlights = resolveHighlights(from: annotations)
        let isDark = colorScheme == .dark

        AgentSelectableTextRepresentable(
            messageID: messageID,
            blockID: blockID,
            attributed: attributed,
            styleSignature: styleSignature,
            highlights: highlights,
            hug: hug,
            isDark: isDark,
            coordinator: coordinator,
            onOpenURL: { url in openURL(url) },
            onPinsChanged: { nextPins in
                if !AgentPinLayout.sameGeometry(pins, nextPins) {
                    pins = nextPins
                }
            },
            onRegisterBadgeOpener: { opener in
                badgeOpener.open = opener
            }
        )
        .overlay(alignment: .topLeading) {
            if !pins.isEmpty {
                ZStack(alignment: .topLeading) {
                    ForEach(pins) { pin in
                        AgentAnnotationPinBadge(pin: pin) {
                            guard !pin.isDraft else { return }
                            badgeOpener.open?(pin)
                        }
                        .position(x: pin.point.x + 2, y: pin.point.y - 6)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            }
        }
    }
}

private struct AgentAnnotationPinBadge: View {
    let pin: AgentPinLayout
    let onTap: () -> Void
    @State private var hovered = false

    private var fillColor: Color {
        if pin.isActive {
            return Color(hex: 0x0062D1)
        }
        if hovered && !pin.isDraft {
            return Color(hex: 0x006EE6)
        }
        return Theme.dynamic(light: 0x0B84FF, dark: 0x2F95FF)
    }

    var body: some View {
        let shape = UnevenRoundedRectangle(
            topLeadingRadius: 11,
            bottomLeadingRadius: 3,
            bottomTrailingRadius: 11,
            topTrailingRadius: 11,
            style: .continuous
        )
        Button(action: onTap) {
            Text("\(pin.num)")
                .font(.system(size: 11.5, weight: .semibold).monospacedDigit())
                .foregroundStyle(.white)
                .padding(.horizontal, 6)
                .frame(minWidth: 22, minHeight: 22)
                .background(fillColor, in: shape)
                .overlay(shape.strokeBorder(Theme.nexAgentSurface, lineWidth: pin.isActive ? 2 : 1.5))
                .shadow(color: Color(hex: 0x0B84FF).opacity(pin.isActive ? 0.45 : 0.34), radius: pin.isActive ? 5 : 3, y: 2)
                .scaleEffect(hovered && !pin.isDraft ? 1.06 : 1.0)
        }
        .buttonStyle(.plain)
        .disabled(pin.isDraft)
        .accessibilityLabel("注释 \(pin.num)")
        #if os(macOS)
        .help(pin.note.body.isEmpty ? pin.note.quote : "\(pin.note.quote) — \(pin.note.body)")
        .onHover { hovered = $0 }
        #endif
        .animation(.easeOut(duration: 0.14), value: hovered)
    }
}

// MARK: - Platform Selectable TextView Representables

#if os(macOS)
private final class SelectableMessageNSTextView: NSTextView {
    var isDraggingSelection = false
    var onDragBegin: (() -> Void)?
    var onSelectionSettled: (() -> Void)?
    var onDidLayout: (() -> Void)?
    var onContextMenuRequested: ((NSEvent) -> NSMenu?)?

    override var acceptsFirstResponder: Bool { true }

    override func mouseDown(with event: NSEvent) {
        isDraggingSelection = true
        onDragBegin?()
        super.mouseDown(with: event)
        isDraggingSelection = false
        onSelectionSettled?()
    }

    override func dragSelection(with event: NSEvent, offset mouseOffset: NSSize, slideBack: Bool) -> Bool {
        false
    }

    override func layout() {
        super.layout()
        onDidLayout?()
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        if let custom = onContextMenuRequested?(event) {
            return custom
        }
        return super.menu(for: event)
    }
}

private struct AgentSelectableTextRepresentable: NSViewRepresentable {
    let messageID: String
    let blockID: String
    let attributed: NSAttributedString
    let styleSignature: Int
    let highlights: [AgentInlineHighlight]
    let hug: Bool
    let isDark: Bool
    let coordinator: AgentSelectionCoordinator
    let onOpenURL: (URL) -> Void
    let onPinsChanged: ([AgentPinLayout]) -> Void
    let onRegisterBadgeOpener: (@escaping (AgentPinLayout) -> Void) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(parent: self)
    }

    func makeNSView(context: Context) -> SelectableMessageNSTextView {
        let storage = NSTextStorage()
        let layoutManager = NSLayoutManager()
        let container = NSTextContainer(size: NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude))
        container.lineFragmentPadding = 0
        container.widthTracksTextView = true
        container.heightTracksTextView = false
        layoutManager.addTextContainer(container)
        storage.addLayoutManager(layoutManager)

        let view = SelectableMessageNSTextView(frame: .zero, textContainer: container)
        view.isEditable = false
        view.isSelectable = true
        view.drawsBackground = false
        view.textContainerInset = .zero
        view.isVerticallyResizable = false
        view.isHorizontallyResizable = false
        view.isAutomaticLinkDetectionEnabled = false
        view.isAutomaticDataDetectionEnabled = false
        view.isAutomaticTextReplacementEnabled = false
        view.isAutomaticQuoteSubstitutionEnabled = false
        view.isAutomaticDashSubstitutionEnabled = false
        view.isAutomaticSpellingCorrectionEnabled = false
        view.linkTextAttributes = [.cursor: NSCursor.pointingHand]
        view.delegate = context.coordinator

        let coord = context.coordinator
        coord.textView = view
        view.onDragBegin = { [weak coord] in
            coord?.handleDragBegin()
        }
        view.onSelectionSettled = { [weak coord] in
            coord?.handleSelectionSettled()
        }
        view.onDidLayout = { [weak coord] in
            coord?.recomputePins()
        }
        view.onContextMenuRequested = { [weak coord] event in
            coord?.contextMenu(for: event)
        }
        coord.register()
        coord.applyContentIfNeeded(to: view)
        return view
    }

    func updateNSView(_ view: SelectableMessageNSTextView, context: Context) {
        let coord = context.coordinator
        coord.parent = self
        coord.textView = view
        coord.register()
        coord.applyContentIfNeeded(to: view)
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: SelectableMessageNSTextView, context: Context) -> CGSize? {
        context.coordinator.fittingSize(proposal: proposal, for: self)
    }

    static func dismantleNSView(_ nsView: SelectableMessageNSTextView, coordinator: Coordinator) {
        coordinator.dismantle()
    }

    @MainActor
    final class Coordinator: NSObject, NSTextViewDelegate {
        var parent: AgentSelectableTextRepresentable
        weak var textView: SelectableMessageNSTextView?
        let ownerID = UUID()

        private var lastTextKey: UTF8StringKey?
        private var lastStyleSignature: Int?
        private var lastHighlights: [AgentInlineHighlight] = []
        private var lastIsDark: Bool?
        private var cachedDisplay = NSAttributedString()
        // SwiftUI alternates between ideal and constrained proposals during a layout pass.
        private var sizes: [(width: CGFloat?, hug: Bool, size: CGSize)] = []
        private var lastPublishedPins: [AgentPinLayout] = []
        private var scrollObserver: NSObjectProtocol?
        private var registered = false

        init(parent: AgentSelectableTextRepresentable) {
            self.parent = parent
        }

        func register() {
            if !registered {
                registered = true
                parent.coordinator.registerOwner(ownerID) { [weak self] in
                    self?.clearNativeSelection()
                }
            }
            parent.onRegisterBadgeOpener { [weak self] pin in
                self?.openBadge(pin)
            }
        }

        func dismantle() {
            stopScrollObserver()
            parent.coordinator.unregisterOwner(ownerID)
            registered = false
        }

        private func clearNativeSelection() {
            stopScrollObserver()
            guard let tv = textView, tv.selectedRange().length > 0 else { return }
            tv.setSelectedRange(NSRange(location: 0, length: 0))
        }

        private func buildDisplayAttributed() -> NSAttributedString {
            guard !parent.highlights.isEmpty else { return parent.attributed }
            let mutable = NSMutableAttributedString(attributedString: parent.attributed)
            let len = mutable.length
            for h in parent.highlights {
                guard h.range.location >= 0, NSMaxRange(h.range) <= len, h.range.length > 0 else { continue }
                let bg = AgentAttributedBuilder.annotationHighlightColor(isDark: parent.isDark, isActive: h.isActive)
                mutable.addAttribute(.backgroundColor, value: bg, range: h.range)
            }
            return mutable
        }

        func applyContentIfNeeded(to view: SelectableMessageNSTextView) {
            let textKey = UTF8StringKey(parent.attributed.string)
            let changed = lastTextKey != textKey
                || lastStyleSignature != parent.styleSignature
                || lastHighlights != parent.highlights
                || lastIsDark != parent.isDark
            guard changed else { return }
            lastTextKey = textKey
            lastStyleSignature = parent.styleSignature
            lastHighlights = parent.highlights
            lastIsDark = parent.isDark

            let preservedSelection = view.selectedRange()
            let display = buildDisplayAttributed()
            cachedDisplay = display
            sizes.removeAll(keepingCapacity: true)

            view.textStorage?.setAttributedString(display)
            if preservedSelection.length > 0, NSMaxRange(preservedSelection) <= display.length {
                view.setSelectedRange(preservedSelection)
            }
            recomputePins()
        }

        func fittingSize(proposal: ProposedViewSize, for current: AgentSelectableTextRepresentable) -> CGSize {
            let width = proposal.width.flatMap { $0.isFinite && $0 > 1 ? $0 : nil }
            let textKey = UTF8StringKey(current.attributed.string)
            let isStale = lastTextKey != textKey
                || lastStyleSignature != current.styleSignature
                || lastHighlights != current.highlights
                || lastIsDark != current.isDark
            if !isStale, let cache = sizes.last(where: { $0.width == width && $0.hug == current.hug }) {
                return cache.size
            }
            let source: NSAttributedString = (!isStale && cachedDisplay.length > 0) ? cachedDisplay : current.attributed
            let measured = AgentTextMeasurer.measure(source, proposedWidth: width, hug: current.hug)
            if !isStale {
                if sizes.count == 4 { sizes.removeFirst() }
                sizes.append((width, current.hug, measured))
            }
            return measured
        }

        private func publishPinsIfChanged(_ nextPins: [AgentPinLayout]) {
            guard !AgentPinLayout.sameGeometry(lastPublishedPins, nextPins) else { return }
            lastPublishedPins = nextPins
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.parent.onPinsChanged(self.lastPublishedPins)
            }
        }

        func recomputePins() {
            guard !parent.highlights.isEmpty else {
                publishPinsIfChanged([])
                return
            }
            guard let tv = textView,
                  let layoutManager = tv.layoutManager,
                  let container = tv.textContainer,
                  tv.bounds.width > 2 else {
                return
            }
            container.containerSize = NSSize(width: tv.bounds.width, height: CGFloat.greatestFiniteMagnitude)
            layoutManager.ensureLayout(for: container)
            let textLen = tv.textStorage?.length ?? 0
            let origin = tv.textContainerOrigin
            var result: [AgentPinLayout] = []
            for h in parent.highlights {
                guard h.range.location >= 0, NSMaxRange(h.range) <= textLen, h.range.length > 0 else { continue }
                let glyphRange = layoutManager.glyphRange(forCharacterRange: h.range, actualCharacterRange: nil)
                guard glyphRange.length > 0 else { continue }
                var lineGlyphRange = NSRange(location: 0, length: 0)
                _ = layoutManager.lineFragmentUsedRect(forGlyphAt: glyphRange.location, effectiveRange: &lineGlyphRange)
                let firstLineGlyphs = NSIntersectionRange(glyphRange, lineGlyphRange)
                let targetGlyphs = firstLineGlyphs.length > 0 ? firstLineGlyphs : glyphRange
                var rect = layoutManager.boundingRect(forGlyphRange: targetGlyphs, in: container)
                rect.origin.x += origin.x
                rect.origin.y += origin.y
                guard rect.width > 0 || rect.height > 0 else { continue }
                let clampedX = tv.bounds.width > 24 ? min(max(12, rect.maxX), tv.bounds.width - 10) : rect.maxX
                result.append(AgentPinLayout(
                    id: h.id,
                    note: h.note,
                    num: h.num,
                    point: CGPoint(x: clampedX, y: rect.minY),
                    isDraft: h.isDraft,
                    isActive: h.isActive
                ))
            }
            publishPinsIfChanged(result)
        }

        private func openBadge(_ pin: AgentPinLayout) {
            guard let tv = textView, let host = parent.coordinator.hostView else { return }
            let localBadgeRect = CGRect(x: pin.point.x - 11, y: pin.point.y - 11, width: 22, height: 22)
            let rectInHost = tv.convert(localBadgeRect, to: host)
            parent.coordinator.openExistingNote(pin.note, anchorRect: rectInHost)
        }

        func handleDragBegin() {
            stopScrollObserver()
            parent.coordinator.beginSelectionDrag(ownerID: ownerID)
        }

        func handleSelectionSettled() {
            reportCurrentSelection()
        }

        func textViewDidChangeSelection(_ notification: Notification) {
            guard let tv = textView else { return }
            if tv.isDraggingSelection { return }
            if tv.selectedRange().length == 0 {
                stopScrollObserver()
                parent.coordinator.clearSelection(from: ownerID)
            } else {
                reportCurrentSelection()
            }
        }

        func textView(_ textView: NSTextView, clickedOnLink link: Any, at charIndex: Int) -> Bool {
            // Never open a file/link if the gesture ended with an active text selection.
            guard textView.selectedRange().length == 0 else { return true }
            let url: URL? = (link as? URL) ?? (link as? String).flatMap(URL.init(string:))
            guard let url else { return false }
            parent.onOpenURL(url)
            return true
        }

        func contextMenu(for event: NSEvent) -> NSMenu? {
            guard let tv = textView else { return nil }
            let selRange = tv.selectedRange()
            if selRange.length > 0 {
                reportCurrentSelection()
            }
            let localPoint = tv.convert(event.locationInWindow, from: nil)
            let charIdx = tv.characterIndexForInsertion(at: localPoint)
            if let storage = tv.textStorage, charIdx < storage.length,
               let rawLink = storage.attribute(.link, at: charIdx, effectiveRange: nil) {
                let url: URL? = (rawLink as? URL) ?? (rawLink as? String).flatMap(URL.init(string:))
                if let url {
                    let targetText: String = if let ref = ChatLinks.fileRef(from: url) {
                        ref.line.map { "\(ref.path):\($0)" } ?? ref.path
                    } else if let att = ChatLinks.attachment(from: url) {
                        att.name
                    } else {
                        url.absoluteString
                    }
                    let menu = NSMenu()
                    if selRange.length > 0 {
                        let selectedText = (storage.string as NSString).substring(with: selRange)
                        let copySel = NSMenuItem(title: "复制选中内容", action: #selector(copyMenuItemAction(_:)), keyEquivalent: "")
                        copySel.target = self
                        copySel.representedObject = selectedText
                        menu.addItem(copySel)
                    }
                    let copyLink = NSMenuItem(title: "复制链接", action: #selector(copyMenuItemAction(_:)), keyEquivalent: "")
                    copyLink.target = self
                    copyLink.representedObject = targetText
                    menu.addItem(copyLink)
                    let copyAll = NSMenuItem(title: "复制文本", action: #selector(copyMenuItemAction(_:)), keyEquivalent: "")
                    copyAll.target = self
                    copyAll.representedObject = storage.string
                    menu.addItem(copyAll)
                    return menu
                }
            }
            return nil
        }

        @objc private func copyMenuItemAction(_ sender: NSMenuItem) {
            guard let text = sender.representedObject as? String else { return }
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(text, forType: .string)
        }

        private func reportCurrentSelection() {
            guard let tv = textView,
                  let storage = tv.textStorage,
                  let layoutManager = tv.layoutManager,
                  let container = tv.textContainer,
                  let host = parent.coordinator.hostView else { return }

            let range = tv.selectedRange()
            guard range.length > 0, NSMaxRange(range) <= storage.length else {
                stopScrollObserver()
                parent.coordinator.clearSelection(from: ownerID)
                return
            }

            let nsText = storage.string as NSString
            let quote = nsText.substring(with: range)
            guard !quote.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                stopScrollObserver()
                parent.coordinator.clearSelection(from: ownerID)
                return
            }

            layoutManager.ensureLayout(for: container)
            let glyphRange = layoutManager.glyphRange(forCharacterRange: range, actualCharacterRange: nil)
            guard glyphRange.length > 0 else { return }
            var localRect = layoutManager.boundingRect(forGlyphRange: glyphRange, in: container)
            let origin = tv.textContainerOrigin
            localRect.origin.x += origin.x
            localRect.origin.y += origin.y
            let rectInHost = tv.convert(localRect, to: host)

            let existing = parent.highlights.first { $0.note.quote == quote && $0.range.location == range.location && !$0.isDraft }
            let context = AgentNoteAnchor.context(in: nsText, start: range.location, end: NSMaxRange(range))

            parent.coordinator.reportSelection(AgentSelectionCoordinator.ActiveSelection(
                ownerID: ownerID,
                messageID: parent.messageID,
                blockID: parent.blockID,
                quote: quote,
                start: range.location,
                end: NSMaxRange(range),
                context: context,
                anchorRect: rectInHost,
                existingNoteID: existing?.note.id
            ))
            startScrollObserver(for: tv)
        }

        private func startScrollObserver(for textView: NSTextView) {
            stopScrollObserver()
            guard let scrollView = textView.enclosingScrollView else { return }
            scrollObserver = NotificationCenter.default.addObserver(
                forName: NSScrollView.willStartLiveScrollNotification,
                object: scrollView,
                queue: .main
            ) { [weak self] _ in
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    self.parent.coordinator.dismissMenuOnly(clearNativeSelection: false)
                    self.stopScrollObserver()
                }
            }
        }

        private func stopScrollObserver() {
            if let token = scrollObserver {
                NotificationCenter.default.removeObserver(token)
                scrollObserver = nil
            }
        }
    }
}
#else
private final class SelectableMessageUITextView: UITextView {
    var onDidLayout: (() -> Void)?

    override func layoutSubviews() {
        if bounds.width > 1, abs(textContainer.size.width - bounds.width) > 0.25 {
            textContainer.size = CGSize(width: bounds.width, height: CGFloat.greatestFiniteMagnitude)
        }
        super.layoutSubviews()
        onDidLayout?()
    }
}

private struct AgentSelectableTextRepresentable: UIViewRepresentable {
    let messageID: String
    let blockID: String
    let attributed: NSAttributedString
    let styleSignature: Int
    let highlights: [AgentInlineHighlight]
    let hug: Bool
    let isDark: Bool
    let coordinator: AgentSelectionCoordinator
    let onOpenURL: (URL) -> Void
    let onPinsChanged: ([AgentPinLayout]) -> Void
    let onRegisterBadgeOpener: (@escaping (AgentPinLayout) -> Void) -> Void

    func makeCoordinator() -> Coordinator {
        Coordinator(parent: self)
    }

    func makeUIView(context: Context) -> SelectableMessageUITextView {
        let storage = NSTextStorage()
        let layoutManager = NSLayoutManager()
        let container = NSTextContainer(size: CGSize(width: 0, height: CGFloat.greatestFiniteMagnitude))
        container.lineFragmentPadding = 0
        container.widthTracksTextView = true
        container.heightTracksTextView = false
        layoutManager.addTextContainer(container)
        storage.addLayoutManager(layoutManager)

        let view = SelectableMessageUITextView(frame: .zero, textContainer: container)
        view.isEditable = false
        view.isSelectable = true
        view.isScrollEnabled = false
        view.backgroundColor = .clear
        view.textContainerInset = .zero
        view.contentInsetAdjustmentBehavior = .never
        view.dataDetectorTypes = []
        view.linkTextAttributes = [:]
        view.adjustsFontForContentSizeCategory = false
        view.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        view.delegate = context.coordinator

        let coord = context.coordinator
        coord.textView = view
        view.onDidLayout = { [weak coord] in
            coord?.recomputePins()
        }
        coord.register()
        coord.applyContentIfNeeded(to: view)
        return view
    }

    func updateUIView(_ view: SelectableMessageUITextView, context: Context) {
        let coord = context.coordinator
        coord.parent = self
        coord.textView = view
        coord.register()
        coord.applyContentIfNeeded(to: view)
    }

    func sizeThatFits(_ proposal: ProposedViewSize, uiView: SelectableMessageUITextView, context: Context) -> CGSize? {
        context.coordinator.fittingSize(proposal: proposal, for: self)
    }

    static func dismantleUIView(_ uiView: SelectableMessageUITextView, coordinator: Coordinator) {
        coordinator.dismantle()
    }

    @MainActor
    final class Coordinator: NSObject, UITextViewDelegate {
        var parent: AgentSelectableTextRepresentable
        weak var textView: SelectableMessageUITextView?
        let ownerID = UUID()

        private var lastTextKey: UTF8StringKey?
        private var lastStyleSignature: Int?
        private var lastHighlights: [AgentInlineHighlight] = []
        private var lastIsDark: Bool?
        private var cachedDisplay = NSAttributedString()
        private var sizes: [(width: CGFloat?, hug: Bool, size: CGSize)] = []
        private var lastPublishedPins: [AgentPinLayout] = []
        private var selectionDebounceTask: Task<Void, Never>?
        private var scrollObservation: NSKeyValueObservation?
        private var scrollStartY: CGFloat = 0
        private var registered = false

        init(parent: AgentSelectableTextRepresentable) {
            self.parent = parent
        }

        func register() {
            if !registered {
                registered = true
                parent.coordinator.registerOwner(ownerID) { [weak self] in
                    self?.clearNativeSelection()
                }
            }
            parent.onRegisterBadgeOpener { [weak self] pin in
                self?.openBadge(pin)
            }
        }

        func dismantle() {
            selectionDebounceTask?.cancel()
            selectionDebounceTask = nil
            stopScrollObserver()
            parent.coordinator.unregisterOwner(ownerID)
            registered = false
        }

        private func clearNativeSelection() {
            selectionDebounceTask?.cancel()
            selectionDebounceTask = nil
            stopScrollObserver()
            guard let tv = textView, tv.selectedRange.length > 0 else { return }
            tv.selectedRange = NSRange(location: 0, length: 0)
        }

        private func buildDisplayAttributed() -> NSAttributedString {
            guard !parent.highlights.isEmpty else { return parent.attributed }
            let mutable = NSMutableAttributedString(attributedString: parent.attributed)
            let len = mutable.length
            for h in parent.highlights {
                guard h.range.location >= 0, NSMaxRange(h.range) <= len, h.range.length > 0 else { continue }
                let bg = AgentAttributedBuilder.annotationHighlightColor(isDark: parent.isDark, isActive: h.isActive)
                mutable.addAttribute(.backgroundColor, value: bg, range: h.range)
            }
            return mutable
        }

        func applyContentIfNeeded(to view: SelectableMessageUITextView) {
            let textKey = UTF8StringKey(parent.attributed.string)
            let changed = lastTextKey != textKey
                || lastStyleSignature != parent.styleSignature
                || lastHighlights != parent.highlights
                || lastIsDark != parent.isDark
            guard changed else { return }
            lastTextKey = textKey
            lastStyleSignature = parent.styleSignature
            lastHighlights = parent.highlights
            lastIsDark = parent.isDark

            let preservedSelection = view.selectedRange
            let display = buildDisplayAttributed()
            cachedDisplay = display
            sizes.removeAll(keepingCapacity: true)

            view.textStorage.setAttributedString(display)
            if view.bounds.width > 1 {
                view.textContainer.size = CGSize(width: view.bounds.width, height: CGFloat.greatestFiniteMagnitude)
            }
            view.invalidateIntrinsicContentSize()
            if preservedSelection.length > 0, NSMaxRange(preservedSelection) <= display.length {
                view.selectedRange = preservedSelection
            }
            recomputePins()
        }

        func fittingSize(proposal: ProposedViewSize, for current: AgentSelectableTextRepresentable) -> CGSize {
            let width = proposal.width.flatMap { $0.isFinite && $0 > 1 ? $0 : nil }
            let textKey = UTF8StringKey(current.attributed.string)
            let isStale = lastTextKey != textKey
                || lastStyleSignature != current.styleSignature
                || lastHighlights != current.highlights
                || lastIsDark != current.isDark
            if !isStale, let cache = sizes.last(where: { $0.width == width && $0.hug == current.hug }) {
                return cache.size
            }
            let source: NSAttributedString = (!isStale && cachedDisplay.length > 0) ? cachedDisplay : current.attributed
            let measured = AgentTextMeasurer.measure(source, proposedWidth: width, hug: current.hug)
            if !isStale {
                if sizes.count == 4 { sizes.removeFirst() }
                sizes.append((width, current.hug, measured))
            }
            return measured
        }

        private func publishPinsIfChanged(_ nextPins: [AgentPinLayout]) {
            guard !AgentPinLayout.sameGeometry(lastPublishedPins, nextPins) else { return }
            lastPublishedPins = nextPins
            Task { @MainActor [weak self] in
                guard let self else { return }
                self.parent.onPinsChanged(self.lastPublishedPins)
            }
        }

        func recomputePins() {
            guard !parent.highlights.isEmpty else {
                publishPinsIfChanged([])
                return
            }
            guard let tv = textView, tv.bounds.width > 2 else { return }
            let layoutManager = tv.layoutManager
            let container = tv.textContainer
            container.size = CGSize(width: tv.bounds.width, height: CGFloat.greatestFiniteMagnitude)
            layoutManager.ensureLayout(for: container)
            let textLen = tv.textStorage.length
            var result: [AgentPinLayout] = []
            for h in parent.highlights {
                guard h.range.location >= 0, NSMaxRange(h.range) <= textLen, h.range.length > 0 else { continue }
                let glyphRange = layoutManager.glyphRange(forCharacterRange: h.range, actualCharacterRange: nil)
                guard glyphRange.length > 0 else { continue }
                var lineGlyphRange = NSRange(location: 0, length: 0)
                _ = layoutManager.lineFragmentUsedRect(forGlyphAt: glyphRange.location, effectiveRange: &lineGlyphRange)
                let firstLineGlyphs = NSIntersectionRange(glyphRange, lineGlyphRange)
                let targetGlyphs = firstLineGlyphs.length > 0 ? firstLineGlyphs : glyphRange
                let rect = layoutManager.boundingRect(forGlyphRange: targetGlyphs, in: container)
                guard rect.width > 0 || rect.height > 0 else { continue }
                let clampedX = tv.bounds.width > 24 ? min(max(12, rect.maxX), tv.bounds.width - 10) : rect.maxX
                result.append(AgentPinLayout(
                    id: h.id,
                    note: h.note,
                    num: h.num,
                    point: CGPoint(x: clampedX, y: rect.minY),
                    isDraft: h.isDraft,
                    isActive: h.isActive
                ))
            }
            publishPinsIfChanged(result)
        }

        private func openBadge(_ pin: AgentPinLayout) {
            guard let tv = textView, let host = parent.coordinator.hostView else { return }
            let localBadgeRect = CGRect(x: pin.point.x - 11, y: pin.point.y - 11, width: 22, height: 22)
            let rectInHost = tv.convert(localBadgeRect, to: host)
            parent.coordinator.openExistingNote(pin.note, anchorRect: rectInHost)
        }

        func textView(_ textView: UITextView, primaryActionFor textItem: UITextItem, defaultAction: UIAction) -> UIAction? {
            if case .link(let url) = textItem.content {
                return UIAction { [weak self, weak textView] _ in
                    guard let textView, textView.selectedRange.length == 0 else { return }
                    self?.parent.onOpenURL(url)
                }
            }
            return defaultAction
        }

        func textView(_ textView: UITextView, menuConfigurationFor textItem: UITextItem, defaultMenu: UIMenu) -> UITextItem.MenuConfiguration? {
            // Suppress link preview context menu on local file/attachment refs so long-pressing a filename selects text smoothly.
            if case .link(let url) = textItem.content,
               url.scheme == ChatLinks.scheme || url.scheme == ChatLinks.attachmentScheme {
                return nil
            }
            return UITextItem.MenuConfiguration(menu: defaultMenu)
        }

        func textView(_ textView: UITextView, editMenuForTextIn range: NSRange, suggestedActions: [UIMenuElement]) -> UIMenu? {
            // Suppress the overlapping system black callout while preserving blue drag handles and Cmd+C.
            UIMenu(children: [])
        }

        func textViewDidChangeSelection(_ textView: UITextView) {
            selectionDebounceTask?.cancel()
            selectionDebounceTask = nil
            let range = textView.selectedRange
            guard range.length > 0 else {
                stopScrollObserver()
                parent.coordinator.clearSelection(from: ownerID)
                return
            }
            parent.coordinator.clearOtherSelections(except: ownerID)
            selectionDebounceTask = Task { @MainActor [weak self] in
                do { try await Task.sleep(for: .milliseconds(110)) } catch { return }
                guard !Task.isCancelled else { return }
                self?.reportCurrentSelection()
            }
        }

        private func reportCurrentSelection() {
            guard let tv = textView,
                  let host = parent.coordinator.hostView else { return }
            let range = tv.selectedRange
            let nsText = tv.textStorage.string as NSString
            guard range.length > 0, NSMaxRange(range) <= nsText.length else {
                stopScrollObserver()
                parent.coordinator.clearSelection(from: ownerID)
                return
            }
            let quote = nsText.substring(with: range)
            guard !quote.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
                stopScrollObserver()
                parent.coordinator.clearSelection(from: ownerID)
                return
            }
            let localRect: CGRect
            if let textRange = tv.selectedTextRange, !textRange.isEmpty {
                let rects = tv.selectionRects(for: textRange).map(\.rect).filter { $0.width > 0 || $0.height > 0 }
                if let first = rects.first {
                    localRect = rects.dropFirst().reduce(first) { $0.union($1) }
                } else {
                    localRect = tv.firstRect(for: textRange)
                }
            } else {
                let glyphRange = tv.layoutManager.glyphRange(forCharacterRange: range, actualCharacterRange: nil)
                localRect = tv.layoutManager.boundingRect(forGlyphRange: glyphRange, in: tv.textContainer)
            }
            guard localRect.width > 0 || localRect.height > 0 else { return }
            let rectInHost = tv.convert(localRect, to: host)
            let existing = parent.highlights.first { $0.note.quote == quote && $0.range.location == range.location && !$0.isDraft }
            let context = AgentNoteAnchor.context(in: nsText, start: range.location, end: NSMaxRange(range))

            parent.coordinator.reportSelection(AgentSelectionCoordinator.ActiveSelection(
                ownerID: ownerID,
                messageID: parent.messageID,
                blockID: parent.blockID,
                quote: quote,
                start: range.location,
                end: NSMaxRange(range),
                context: context,
                anchorRect: rectInHost,
                existingNoteID: existing?.note.id
            ))
            startScrollObserver(for: tv)
        }

        private func startScrollObserver(for textView: UITextView) {
            stopScrollObserver()
            var candidate = textView.superview
            while let current = candidate {
                if let scrollView = current as? UIScrollView {
                    scrollStartY = scrollView.contentOffset.y
                    scrollObservation = scrollView.observe(\.contentOffset, options: [.new]) { [weak self] _, change in
                        guard let newY = change.newValue?.y else { return }
                        Task { @MainActor [weak self] in
                            guard let self else { return }
                            if abs(newY - self.scrollStartY) > 12 {
                                self.parent.coordinator.dismissMenuOnly(clearNativeSelection: false)
                                self.stopScrollObserver()
                            }
                        }
                    }
                    return
                }
                candidate = current.superview
            }
        }

        private func stopScrollObserver() {
            scrollObservation?.invalidate()
            scrollObservation = nil
        }
    }
}
#endif

// MARK: - Windows-Parity Floating Selection Pill & Inline Annotation Editor

struct AgentSelectionFloatingOverlay: View {
    @Bindable var coordinator: AgentSelectionCoordinator
    var notes: [CliNote] = []
    var canSide = false
    let onCopy: (String) -> Void
    var onSaveNote: ((CliNote, String?, AgentNoteContext?) -> Void)?
    var onDeleteNote: ((String) -> Void)?
    var onOpenSide: ((String) -> Void)?
    var onQuote: ((_ messageID: String, _ text: String) -> Void)?
    var bottomSafeInset: CGFloat = 0

    @FocusState private var noteFieldFocused: Bool
    @State private var menuSize: CGSize = .zero
    #if os(macOS)
    @State private var eventMonitor: Any?
    #endif

    var body: some View {
        GeometryReader { geo in
            let containerW = geo.size.width
            let containerH = max(0, geo.size.height - bottomSafeInset)

            ZStack(alignment: .topLeading) {
                if let editing = coordinator.editingNote {
                    Color.black.opacity(0.001)
                        .contentShape(Rectangle())
                        .onTapGesture {
                            coordinator.dismissAll()
                        }
                        .accessibilityHidden(true)

                    writePill(editing: editing, containerW: containerW, containerH: containerH)
                        .transition(.opacity.combined(with: .scale(scale: 0.98, anchor: .bottom)))
                } else if let selection = coordinator.activeSelection {
                    menuPill(selection: selection, containerW: containerW, containerH: containerH)
                        .transition(.opacity.combined(with: .offset(y: -4)))
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
        .background {
            if coordinator.editingNote != nil {
                Button("") {
                    coordinator.dismissAll()
                }
                .keyboardShortcut(.escape, modifiers: [])
                .opacity(0)
                .frame(width: 0, height: 0)
                .allowsHitTesting(false)
                .accessibilityHidden(true)
            }
        }
        .animation(.easeOut(duration: 0.16), value: coordinator.activeSelection != nil)
        .animation(.easeOut(duration: 0.16), value: coordinator.editingNote != nil)
        .onChange(of: coordinator.editingNote?.note.id) { _, nextID in
            if nextID != nil {
                Task { @MainActor in
                    await Task.yield()
                    noteFieldFocused = true
                }
            } else {
                noteFieldFocused = false
            }
        }
        #if os(macOS)
        .onChange(of: coordinator.activeSelection != nil && coordinator.editingNote == nil) { _, active in
            if active {
                installMacDismissMonitor()
            } else {
                removeMacDismissMonitor()
            }
        }
        .onDisappear {
            removeMacDismissMonitor()
        }
        #endif
    }

    private func menuPill(
        selection: AgentSelectionCoordinator.ActiveSelection,
        containerW: CGFloat,
        containerH: CGFloat
    ) -> some View {
        #if os(iOS)
        let gap: CGFloat = 14
        #else
        let gap: CGFloat = 8
        #endif
        let fallbackW: CGFloat = canSide ? 304 : 194
        let pillW = menuSize.width > 10 ? menuSize.width : fallbackW
        let pillH = menuSize.height > 10 ? menuSize.height : 40
        let left = max(10, min(selection.anchorRect.minX, containerW - pillW - 10))
        let rawTop: CGFloat = if selection.anchorRect.maxY + gap + pillH + 8 < containerH {
            selection.anchorRect.maxY + gap
        } else {
            selection.anchorRect.minY - pillH - gap
        }
        let top = min(max(8, rawTop), max(8, containerH - pillH - 8))

        return HStack(spacing: 2) {
            AgentSelectionPillButton(title: "复制", systemImage: "doc.on.doc", disabled: coordinator.sidePending) {
                onCopy(selection.quote)
                coordinator.dismissAll(clearNativeSelection: true)
            }

            if let onQuote {
                AgentSelectionPillButton(title: "引用", systemImage: "arrow.turn.up.left", disabled: false) {
                    coordinator.dismissAll()
                    onQuote(selection.messageID, selection.quote)
                }
            } else if onSaveNote != nil {
                AgentSelectionPillButton(title: "添加注释", systemImage: "text.bubble", disabled: coordinator.sidePending) {
                    coordinator.startWritingNote(currentNotes: notes)
                }
            }

            if canSide, let onOpenSide {
                AgentSelectionPillButton(
                    title: coordinator.sidePending ? "正在打开…" : "发起侧边会话",
                    systemImage: "plus.bubble",
                    disabled: coordinator.sidePending
                ) {
                    let quote = selection.quote
                    coordinator.dismissAll(clearNativeSelection: true)
                    onOpenSide(quote)
                }
            }

            if !coordinator.copyError.isEmpty {
                Text(coordinator.copyError)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.danger)
                    .padding(.horizontal, 8)
            } else if !coordinator.sideError.isEmpty {
                Text(coordinator.sideError)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.danger)
                    .padding(.horizontal, 8)
            }
        }
        .padding(4)
        .background(Theme.nexAgentSurface, in: Capsule())
        .overlay(Capsule().strokeBorder(Theme.nexAgentBorderStrong, lineWidth: 1))
        .shadow(color: Color.black.opacity(0.12), radius: 14, y: 6)
        .shadow(color: Color.black.opacity(0.06), radius: 2, y: 1)
        .fixedSize()
        .onAppear {
            #if os(macOS)
            coordinator.activeMenuFrame = CGRect(x: left, y: top, width: pillW, height: pillH)
            #endif
        }
        .onGeometryChange(for: CGSize.self) { $0.size } action: { size in
            if size.width > 10 { menuSize = size }
            #if os(macOS)
            coordinator.activeMenuFrame = CGRect(x: left, y: top, width: size.width, height: size.height)
            #endif
        }
        #if os(macOS)
        .onChange(of: CGPoint(x: left, y: top)) { _, pt in
            coordinator.activeMenuFrame = CGRect(x: pt.x, y: pt.y, width: pillW, height: pillH)
        }
        #endif
        .offset(x: left, y: top)
    }

    private func writePill(
        editing: AgentSelectionCoordinator.EditingNote,
        containerW: CGFloat,
        containerH: CGFloat
    ) -> some View {
        let width = min(340, max(220, containerW - 24))
        let left = max(12, min(editing.anchorRect.minX, containerW - width - 12))
        let rawTop: CGFloat = if editing.anchorRect.minY >= 64 {
            editing.anchorRect.minY - 54
        } else {
            editing.anchorRect.maxY + 10
        }
        let top = min(max(8, rawTop), max(8, containerH - 56))
        let draftBinding = Binding<String>(
            get: { coordinator.editingNote?.draftBody ?? "" },
            set: { coordinator.editingNote?.draftBody = $0 }
        )
        let trimmed = editing.draftBody.trimmingCharacters(in: .whitespacesAndNewlines)
        let canSave = !trimmed.isEmpty

        let commitSave = {
            guard let current = coordinator.editingNote else { return }
            let body = current.draftBody.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !body.isEmpty else { return }
            var saved = current.note
            saved.body = body
            onSaveNote?(saved, current.blockID, current.context)
            coordinator.dismissAll(clearNativeSelection: true)
        }

        return HStack(spacing: 6) {
            TextField("注释", text: draftBinding)
                .focused($noteFieldFocused)
                .textFieldStyle(.plain)
                .font(Theme.font(14))
                .foregroundStyle(Theme.nexAgentInk)
                .frame(height: 32)
                .onSubmit(commitSave)
                .accessibilityLabel("注释内容")

            if editing.isExisting {
                AgentSelectionDeleteButton {
                    let id = editing.note.id
                    onDeleteNote?(id)
                    coordinator.dismissAll(clearNativeSelection: true)
                }
            }

            Button(action: commitSave) {
                Image(systemName: "arrow.up")
                    .font(.system(size: 13.5, weight: .bold))
                    .foregroundStyle(canSave ? Theme.primaryForeground : Theme.nexAgentMuted)
                    .frame(width: 30, height: 30)
                    .background(canSave ? Theme.nexAgentSolid : Theme.nexAgentInset, in: Circle())
            }
            .buttonStyle(.plain)
            .disabled(!canSave)
            .accessibilityLabel("保存注释")
            #if os(macOS)
            .help("保存注释")
            #endif
        }
        .padding(.leading, 16)
        .padding(.trailing, 5)
        .padding(.vertical, 5)
        .frame(width: width)
        .background(Theme.nexAgentSurface, in: Capsule())
        .overlay(Capsule().strokeBorder(Theme.nexAgentBorderStrong, lineWidth: 1))
        .shadow(color: Color.black.opacity(0.12), radius: 16, y: 8)
        .shadow(color: Color.black.opacity(0.05), radius: 3, y: 1)
        .offset(x: left, y: top)
    }

    #if os(macOS)
    private func installMacDismissMonitor() {
        removeMacDismissMonitor()
        let coord = coordinator
        eventMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .keyDown]) { [weak coord] event in
            if event.type == .keyDown {
                guard event.keyCode == 53 else { return event }
                let handled = MainActor.assumeIsolated {
                    guard let coord, coord.activeSelection != nil, coord.editingNote == nil else { return false }
                    coord.dismissAll(clearNativeSelection: true)
                    return true
                }
                return handled ? nil : event
            }
            MainActor.assumeIsolated {
                guard let coord, coord.activeSelection != nil, coord.editingNote == nil else { return }
                guard let host = coord.hostView, let eventWindow = event.window, eventWindow === host.window else {
                    coord.dismissMenuOnly(clearNativeSelection: false)
                    return
                }
                let pointInHost = host.convert(event.locationInWindow, from: nil)
                if !coord.activeMenuFrame.insetBy(dx: -4, dy: -4).contains(pointInHost) {
                    coord.dismissMenuOnly(clearNativeSelection: false)
                }
            }
            return event
        }
    }

    private func removeMacDismissMonitor() {
        if let monitor = eventMonitor {
            NSEvent.removeMonitor(monitor)
            eventMonitor = nil
        }
    }
    #endif
}

private struct AgentSelectionPillButton: View {
    let title: String
    let systemImage: String
    let disabled: Bool
    let action: () -> Void
    @State private var hovered = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: systemImage)
                    .font(.system(size: 12.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentMuted)
                Text(title)
                    .font(Theme.font(12.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
            }
            .padding(.horizontal, 10)
            .frame(height: 30)
            .background(hovered ? Theme.wash : .clear, in: Capsule())
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .disabled(disabled)
        .opacity(disabled ? 0.55 : 1)
        #if os(macOS)
        .onHover { hovered = $0 }
        #endif
    }
}

private struct AgentSelectionDeleteButton: View {
    let action: () -> Void
    @State private var hovered = false

    var body: some View {
        Button(action: action) {
            Image(systemName: "trash")
                .font(.system(size: 13))
                .foregroundStyle(hovered ? Theme.danger : Theme.nexAgentMuted)
                .frame(width: 30, height: 30)
                .background(hovered ? Theme.danger.opacity(0.10) : .clear, in: Circle())
                .contentShape(Circle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("删除注释")
        #if os(macOS)
        .help("删除注释")
        .onHover { hovered = $0 }
        #endif
    }
}
