import SwiftUI
import NexClientKit
import NexMarkdown

/// Full GFM block Markdown renderer shared across Mac and iOS: tables, task checkboxes, nested lists/quotes,
/// fenced code blocks, interactive HTML previews, charts, and inline attachment links.
struct MarkdownText: View, Equatable {
    let source: String
    var baseSize: CGFloat = 14
    var pending = false
    var hug = false
    var streaming = false
    /// Follows Dynamic Type on iOS and the text size setting on macOS.
    @ScaledMetric(relativeTo: .body) private var scale: CGFloat = 1
    private var fontSize: CGFloat { baseSize * scale }

    init(source: String, fontSize: CGFloat = 14, pending: Bool = false, hug: Bool = false, streaming: Bool = false) {
        self.source = source
        self.baseSize = fontSize
        self.pending = pending
        self.hug = hug
        self.streaming = streaming
    }

    nonisolated static func == (lhs: Self, rhs: Self) -> Bool {
        UTF8StringKey.equals(lhs.source, rhs.source) && lhs.baseSize == rhs.baseSize
            && lhs.pending == rhs.pending && lhs.hug == rhs.hug && lhs.streaming == rhs.streaming
    }

    var body: some View {
        let live = pending || streaming
        let parts = live ? HTMLPreview.parts(source) : HTMLPreview.cachedParts(source)
        VStack(alignment: .leading, spacing: fontSize * 0.6) {
            ForEach(Array(parts.enumerated()), id: \.offset) { partOffset, part in
                switch part {
                case .markdown(let text):
                    MarkdownDocumentPart(source: text, live: live, fontSize: fontSize, hug: hug) { ordinary($0, partOffset: partOffset) }
                case .preview(let html, let complete): HTMLPreviewMessage(source: html, complete: complete, pending: pending)
                }
            }
        }
    }

    @ViewBuilder private func ordinary(_ document: ChatDocument, partOffset: Int) -> some View {
        if let html = document.staticHTML {
            StaticHTMLMessage(fragment: html, fontSize: fontSize, pending: pending)
        } else {
            ChatMarkdownBlocks(blocks: document.blocks, fontSize: fontSize, hug: hug, selectionScope: partOffset == 0 ? "" : "m\(partOffset).")
                .textSelection(.enabled)
                .frame(maxWidth: hug ? nil : .infinity, alignment: .leading)
        }
    }
}

private struct MarkdownIsLiveKey: EnvironmentKey { static let defaultValue = false }
extension EnvironmentValues {
    var markdownIsLive: Bool {
        get { self[MarkdownIsLiveKey.self] }
        set { self[MarkdownIsLiveKey.self] = newValue }
    }
}

#if os(macOS)
struct MarkdownBlockKey: Hashable, Sendable {
    let path: [Int]
    let subIndex: Int
}

/// Non-observable per-part expanded state for code/diff/table blocks during streaming handoff.
@MainActor final class MarkdownBlockExpansions {
    private struct State {
        var limit: Int?
        var opened: Set<Int> = []
    }

    private var states: [MarkdownBlockKey: State] = [:]
    var isEmpty: Bool { states.isEmpty }

    func limit(for key: MarkdownBlockKey) -> Int? { states[key]?.limit }
    func opened(for key: MarkdownBlockKey) -> Set<Int> { states[key]?.opened ?? [] }

    func set(limit: Int?, opened: Set<Int>, for key: MarkdownBlockKey) {
        if limit == nil && opened.isEmpty {
            states.removeValue(forKey: key)
        } else {
            states[key] = State(limit: limit, opened: opened)
        }
    }

    func setLimit(_ limit: Int?, for key: MarkdownBlockKey) {
        let opened = states[key]?.opened ?? []
        set(limit: limit, opened: opened, for: key)
    }

    func clear(for key: MarkdownBlockKey) {
        states.removeValue(forKey: key)
    }
}

/// Per-conversation bounded handoff bridging streaming and settled rows across separate `ForEach`
/// containers (e.g. regular Bot chat). Entries are replaced in place per task and claimed once on
/// exact UTF-8 match; partial snapshots never enter the global `ChatDocument` cache.
@MainActor final class MarkdownStreamHandoff {
    private struct Part {
        var source: String
        var document: ChatDocument
        var expansions: MarkdownBlockExpansions
    }

    private struct FoldedEntry {
        var source: String
        var open: Bool
    }

    private struct Entry {
        var parts: [Int: Part] = [:]
        var folded: FoldedEntry?
        var ended = false
        var order: UInt64
    }

    private let maxTasks = 4
    private var entries: [String: Entry] = [:]
    private var clock: UInt64 = 0
    private var pruneTask: Task<Void, Never>?

    func recordLive(taskID: String, partIndex: Int, source: String, document: ChatDocument) -> MarkdownBlockExpansions {
        clock &+= 1
        var entry = entries[taskID] ?? Entry(order: clock)
        entry.ended = false
        entry.order = clock
        let expansions = entry.parts[partIndex]?.expansions ?? MarkdownBlockExpansions()
        entry.parts[partIndex] = Part(source: source, document: document, expansions: expansions)
        entries[taskID] = entry
        evictIfNeeded()
        return expansions
    }

    func claim(taskID: String, partIndex: Int, source: String) -> (document: ChatDocument, expansions: MarkdownBlockExpansions?)? {
        guard var entry = entries[taskID],
              let part = entry.parts[partIndex],
              UTF8StringKey.equals(part.source, source) else { return nil }
        entry.parts.removeValue(forKey: partIndex)
        if entry.parts.isEmpty && entry.folded == nil {
            entries.removeValue(forKey: taskID)
        } else {
            entries[taskID] = entry
        }
        return (part.document, part.expansions.isEmpty ? nil : part.expansions)
    }

    func recordFolded(taskID: String, source: String, open: Bool) {
        if !open, var existing = entries[taskID] {
            existing.folded = nil
            if existing.parts.isEmpty { entries.removeValue(forKey: taskID) }
            else { entries[taskID] = existing }
            return
        }
        guard open else { return }
        clock &+= 1
        var entry = entries[taskID] ?? Entry(order: clock)
        entry.ended = false
        entry.order = clock
        entry.folded = FoldedEntry(source: source, open: true)
        entries[taskID] = entry
        evictIfNeeded()
    }

    func peekFoldedOpen(taskID: String, source: String) -> Bool {
        guard let folded = entries[taskID]?.folded, folded.open else { return false }
        return UTF8StringKey.equals(folded.source, source)
    }

    func claimFoldedOpen(taskID: String, source: String) -> Bool {
        guard var entry = entries[taskID], let folded = entry.folded,
              UTF8StringKey.equals(folded.source, source) else { return false }
        entry.folded = nil
        if entry.parts.isEmpty { entries.removeValue(forKey: taskID) }
        else { entries[taskID] = entry }
        return folded.open
    }

    func syncActiveTasks(_ active: Set<String>) {
        var hasEnded = false
        for taskID in Array(entries.keys) {
            guard var entry = entries[taskID] else { continue }
            if active.contains(taskID) {
                entry.ended = false
            } else {
                entry.ended = true
                hasEnded = true
            }
            entries[taskID] = entry
        }
        if hasEnded {
            pruneTask?.cancel()
            pruneTask = Task { @MainActor [weak self] in
                do { try await Task.sleep(for: .seconds(2), clock: .continuous) } catch { return }
                guard let self, !Task.isCancelled else { return }
                self.pruneTask = nil
                self.entries = self.entries.filter { !$0.value.ended }
            }
        } else {
            pruneTask?.cancel()
            pruneTask = nil
        }
    }

    func clear() {
        pruneTask?.cancel()
        pruneTask = nil
        entries.removeAll()
    }

    private func evictIfNeeded() {
        while entries.count > maxTasks {
            let victim = entries
                .filter { $0.value.ended }
                .min(by: { $0.value.order < $1.value.order })?.key
                ?? entries.min(by: { $0.value.order < $1.value.order })?.key
            guard let victim else { break }
            entries.removeValue(forKey: victim)
        }
    }
}

private struct MarkdownStreamHandoffKey: EnvironmentKey {
    static var defaultValue: MarkdownStreamHandoff? { nil }
}

private struct MarkdownBlockExpansionsKey: EnvironmentKey {
    static var defaultValue: MarkdownBlockExpansions? { nil }
}

extension EnvironmentValues {
    var markdownStreamHandoff: MarkdownStreamHandoff? {
        get { self[MarkdownStreamHandoffKey.self] }
        set { self[MarkdownStreamHandoffKey.self] = newValue }
    }

    var markdownBlockExpansions: MarkdownBlockExpansions? {
        get { self[MarkdownBlockExpansionsKey.self] }
        set { self[MarkdownBlockExpansionsKey.self] = newValue }
    }
}

/// Serializes off-main-thread parsing of very large settled Markdown blocks and drops
/// work cancelled while scrolling past off-screen rows.
private actor MarkdownParseWorker {
    static let shared = MarkdownParseWorker()

    func parse(_ source: String) -> ChatDocument? {
        guard !Task.isCancelled else { return nil }
        return ChatDocument.cached(source)
    }
}
#endif

/// One non-observable memo per preview segment. Keeping streaming and settled states
/// in a single view slot avoids destroying code/HTML child state when a reply finishes,
/// hands off the already-parsed final document to the shared cache, and clears the
/// streaming buffer once settled.
struct MarkdownDocumentPart<Content: View>: View {
    let source: String
    let live: Bool
    let fontSize: CGFloat
    var hug: Bool = false
    #if os(macOS)
    var handoffTaskID: String? = nil
    var partIndex: Int = 0
    #endif
    let render: (ChatDocument) -> Content
    @State private var memo = Memo()
    #if os(macOS)
    @Environment(\.chatInk) private var ink
    @Environment(\.markdownStreamHandoff) private var streamHandoff
    @State private var asyncSource: String?
    @State private var asyncDocument: ChatDocument?
    #endif

    @MainActor private final class Memo {
        private var stream: ChatDocumentStream?
        private var lastSource: String?
        private var lastDocument: ChatDocument?
        #if os(macOS)
        private var expansionsSource: String?
        private(set) var expansions: MarkdownBlockExpansions?
        #endif

        func updateStream(_ source: String) -> ChatDocument {
            var active = stream ?? ChatDocumentStream()
            let document = active.update(source)
            stream = active
            lastSource = source
            lastDocument = document
            return document
        }

        func takeSettled(for source: String) -> ChatDocument? {
            stream = nil
            guard let lastSource, let lastDocument,
                  UTF8StringKey.equals(lastSource, source) else {
                self.lastSource = nil
                self.lastDocument = nil
                return nil
            }
            return lastDocument
        }

        func retainSettled(_ document: ChatDocument, for source: String) {
            stream = nil
            lastSource = source
            lastDocument = document
        }

        func clearDocument() {
            stream = nil
            lastSource = nil
            lastDocument = nil
        }

        #if os(macOS)
        func setExpansions(_ value: MarkdownBlockExpansions?, for source: String) {
            expansions = value
            expansionsSource = value == nil ? nil : source
        }

        func clearExpansionsIfSourceChanged(_ source: String) {
            guard let expansionsSource, !UTF8StringKey.equals(expansionsSource, source) else { return }
            self.expansionsSource = nil
            self.expansions = nil
        }
        #endif
    }

    private func resolveDocument() -> ChatDocument? {
        if live {
            let document = memo.updateStream(source)
            #if os(macOS)
            if let taskID = handoffTaskID, let streamHandoff {
                let expansions = streamHandoff.recordLive(taskID: taskID, partIndex: partIndex, source: source, document: document)
                memo.setExpansions(expansions, for: source)
            } else {
                memo.setExpansions(nil, for: source)
            }
            #endif
            return document
        }
        #if os(macOS)
        if let taskID = handoffTaskID,
           let handed = streamHandoff?.claim(taskID: taskID, partIndex: partIndex, source: source) {
            ChatDocument.store(handed.document, for: source)
            if ChatDocument.cachedIfPresent(source) != nil {
                memo.clearDocument()
            } else {
                memo.retainSettled(handed.document, for: source)
            }
            memo.setExpansions(handed.expansions, for: source)
            return handed.document
        }
        memo.clearExpansionsIfSourceChanged(source)
        #endif
        if let hit = ChatDocument.cachedIfPresent(source) {
            memo.clearDocument()
            return hit
        }
        if let handedOff = memo.takeSettled(for: source) {
            ChatDocument.store(handedOff, for: source)
            if ChatDocument.cachedIfPresent(source) != nil {
                memo.clearDocument()
            }
            return handedOff
        }
        #if os(macOS)
        if let asyncDocument, let asyncSource, UTF8StringKey.equals(asyncSource, source) {
            return asyncDocument
        }
        if Self.shouldParseAsync(source) {
            return nil
        }
        #endif
        return ChatDocument.cached(source)
    }

    #if os(macOS)
    private static func shouldParseAsync(_ source: String) -> Bool {
        let bytes = source.utf8.count
        guard bytes > 8_000 else { return false }
        if source.utf8.contains(60) || source.contains("```chart") {
            return true
        }
        return bytes > 16_000
    }

    private static func placeholder(for source: String) -> String {
        let maxScalars = 4_000
        let maxLines = 48
        let scalars = source.unicodeScalars
        var index = scalars.startIndex
        var lines = 1
        var count = 0
        while index < scalars.endIndex {
            if scalars[index] == "\n" {
                lines += 1
                if lines > maxLines { break }
            }
            count += 1
            if count > maxScalars { break }
            index = scalars.index(after: index)
        }
        return index < scalars.endIndex ? String(source[..<index]) + "…" : source
    }
    #endif

    var body: some View {
        let resolved = resolveDocument()
        #if os(macOS)
        let asyncTaskKey: UTF8StringKey? = resolved == nil ? UTF8StringKey(source) : nil
        let expansions = memo.expansions
        Group {
            if let resolved {
                render(resolved)
                    .environment(\.markdownIsLive, live)
                    .environment(\.markdownBlockExpansions, expansions)
            } else {
                Text(verbatim: Self.placeholder(for: source))
                    .font(Theme.font(fontSize))
                    .foregroundStyle(ink)
                    .lineSpacing(fontSize * 0.46)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: hug ? nil : .infinity, alignment: .leading)
            }
        }
        .task(id: asyncTaskKey) {
            guard let target = asyncTaskKey?.raw else { return }
            guard let parsed = await MarkdownParseWorker.shared.parse(target),
                  !Task.isCancelled,
                  UTF8StringKey.equals(source, target) else { return }
            asyncSource = target
            asyncDocument = parsed
        }
        .onChange(of: live) { _, isLive in
            if isLive {
                asyncSource = nil
                asyncDocument = nil
            }
        }
        #else
        if let resolved {
            render(resolved)
                .environment(\.markdownIsLive, live)
        }
        #endif
    }
}
