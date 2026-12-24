import SwiftUI
import Observation
import NexClientKit

#if os(macOS)
import AppKit
#endif

/// WorkspaceStore can keep its last state during a disconnect. A retained snapshot is
/// not an authorization to display owner-only text. Ordinary cursor changes are safe.
struct LibraryScope: Hashable {
    let workspace: ObjectIdentifier
    let session: String?
    let origin, core: String
    let generation: Int
    let assistants: [String: Int]

    @MainActor init?(_ workspace: WorkspaceStore, requireConnection: Bool = true) {
        guard !requireConnection || workspace.connection == .connected, workspace.state != nil, let sync = workspace.sync else { return nil }
        self.workspace = ObjectIdentifier(workspace)
        session = workspace.agentWorkspaceScope
        origin = workspace.client.origin.string
        core = sync.coreId
        generation = workspace.workspaceGeneration
        assistants = Dictionary(workspace.bots.map { ($0.id, $0.row.int("memory_epoch") ?? 0) }, uniquingKeysWith: max)
    }
}

private struct LibraryViewIdentity: Hashable {
    let scope: LibraryScope
    let itemID: String?
}

struct MemoryLibraryView: View {
    let workspace: WorkspaceStore
    /// Optional `document:<id>` or `memory:<id>` opened from a reply's reference card.
    var initialItemID: String? = nil
    let exit: () -> Void

    var body: some View {
        Group {
            if let scope = LibraryScope(workspace, requireConnection: false) {
                LibraryWindow(workspace: workspace, scope: scope, initialItemID: initialItemID, exit: exit)
                    .id(LibraryViewIdentity(scope: scope, itemID: initialItemID))
            } else {
                LibraryShell(backLabel: initialItemID != nil ? "返回对话" : "NexBot", exit: exit) {
                    ProgressView(workspace.notice ?? "正在连接…")
                }
            }
        }
        .foregroundStyle(Theme.foreground).background(Theme.card)
        .privacySensitive()
    }
}

/// Preserve unsaved input across foreground checks, but never reuse a book,
/// excerpts, open sheets or results from a suspended session.
private struct LibraryWindow: View {
    let workspace: WorkspaceStore
    let scope: LibraryScope
    let initialItemID: String?
    let exit: () -> Void
    @Environment(\.scenePhase) private var scenePhase
    @State private var path: [LibraryRoute] = []
    @State private var editor = LibraryEditing()
    @State private var confirmingExit = false
    @State private var generation = 0
    @State private var suspended = false

    // The loading and retry shells also have Back / Escape actions. They can
    // be visible for several seconds while a suspended draft is revalidated.
    private func requestExit() {
        guard let draft = editor.draft else { exit(); return }
        guard !draft.saving else { return }
        if draft.dirty && draft.receipt == nil { confirmingExit = true }
        else { editor.draft = nil; exit() }
    }

    var body: some View {
        ZStack {
            if suspended || scenePhase == .background {
                Theme.card
            } else if workspace.connection != .connected {
                LibraryShell(exit: requestExit) { ProgressView(workspace.notice ?? "正在连接…") }
            } else {
                LibraryWorkspace(workspace: workspace, scope: scope, editor: editor, initialItemID: initialItemID,
                                 path: $path, exit: requestExit, revalidate: generation > 0)
                    .id(generation)
            }
        }
        .libraryDiscardConfirmation($confirmingExit) { editor.draft = nil; exit() }
        .onChange(of: workspace.sync?.privacyEpoch) { _, _ in
            confirmingExit = false
            editor.draft = nil
        }
        .onChange(of: scenePhase) { _, next in
            if next == .background { suspended = true }
            if next == .active {
                generation += 1
                suspended = false
            }
        }
        #if os(macOS)
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.willSleepNotification)) { _ in suspended = true }
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.didWakeNotification)) { _ in
            generation += 1; suspended = false
        }
        #endif
    }
}

private struct LibraryWorkspace: View {
    @State private var model: LibraryModel
    let initialItemID: String?
    @Binding var path: [LibraryRoute]
    let exit: () -> Void
    let revalidate: Bool
    @State private var retry = 0
    @State private var showingDirectItem: Bool

    init(workspace: WorkspaceStore, scope: LibraryScope, editor: LibraryEditing, initialItemID: String?, path: Binding<[LibraryRoute]>, exit: @escaping () -> Void, revalidate: Bool) {
        _model = State(initialValue: LibraryModel(workspace: workspace, scope: scope, editor: editor))
        self.initialItemID = initialItemID
        _path = path
        self.exit = exit
        self.revalidate = revalidate
        _showingDirectItem = State(initialValue: initialItemID != nil)
    }

    private func finish(_ draft: LibraryDraft) async {
        guard let receipt = draft.receipt else { return }
        await model.refresh()
        guard !Task.isCancelled, draft.matches(model) else { return }
        let book = model.shelf?.books.first { $0.id == receipt.bookID }
        let chapter = receipt.chapterID ?? receipt.documentID.flatMap { id in
            book?.chapters.first(where: { $0.documentId == id })?.id
        }
        let next = LibraryRoute(bookID: receipt.bookID, chapterID: chapter)
        if !path.isEmpty && draft.bookID != nil { path[path.count - 1] = next }
        else { path.append(next) }
        showingDirectItem = false
        if let warning = receipt.warning { model.notice = warning }
        model.editor.draft = nil
    }

    private func back() {
        if path.isEmpty { exit() } else { path.removeLast() }
    }

    var body: some View {
        ZStack {
            if let error = model.failure {
                LibraryShell(exit: exit) {
                    LibraryFailure(message: error) { path.removeAll(); retry += 1 }
                }
            } else if showingDirectItem, model.editor.draft == nil, let itemID = initialItemID {
                LibraryDirectItemView(model: model, itemID: itemID, exit: exit, openShelf: { showingDirectItem = false })
            } else if model.legacy {
                LibraryShell(exit: exit) { LibraryBrowser(model: model, pendingOnly: false) }
            } else if let shelf = model.shelf {
                ZStack {
                    // Preserve scroll position, filters and search while reading, not across a privacy boundary.
                    let visible = path.isEmpty && model.editor.draft == nil
                    MemoryBookshelf(model: model, shelf: shelf, visible: visible, exit: exit, open: { path.append($0) })
                        .opacity(visible ? 1 : 0).disabled(!visible).accessibilityHidden(!visible)
                    if let draft = model.editor.draft, draft.matches(model) {
                        LibraryEditorView(model: model, draft: draft)
                            .id(ObjectIdentifier(draft))
                            .task(id: draft.receipt?.bookID) { await finish(draft) }
                    } else if let route = path.last {
                        LibraryBookView(model: model, route: route, back: back, open: { path.append($0) })
                            .id(route.id)
                    }
                }
            } else {
                LibraryShell(exit: exit) { ProgressView("正在读取知识库…") }
            }
        }
        .task(id: retry) { await model.start(revalidate: revalidate) }
        .onChange(of: model.workspace.sync?.privacyEpoch) { Task { await model.refresh() } }
        .onDisappear { model.stop() }
    }
}

private struct LibraryShell<Content: View>: View {
    var backLabel: String = "NexBot"
    let exit: () -> Void
    @ViewBuilder var content: () -> Content

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Button(action: exit) { Label(backLabel, systemImage: "chevron.left").frame(minHeight: 44) }
                    .buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                Spacer()
                Text("知识库").font(.headline)
            }
            .padding(.horizontal, 18)
            Divider()
            content().frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .libraryBack(exit)
    }
}

struct LibraryFailure: View {
    let message: String
    let retry: () -> Void
    var body: some View {
        VStack(spacing: 12) {
            Text(verbatim: message).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
            Button("重试", action: retry).buttonStyle(.bordered)
        }
        .padding().frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

extension View {
    func libraryDiscardConfirmation(_ showing: Binding<Bool>, discard: @escaping () -> Void) -> some View {
        alert("放弃修改？", isPresented: showing) {
            Button("继续编辑", role: .cancel) {}
            Button("放弃", role: .destructive, action: discard)
        } message: { Text("刚才写的内容不会保存。") }
    }

    func libraryMenuStyle() -> some View {
        #if os(macOS)
        self.menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
        #else
        self.buttonStyle(.plain)
        #endif
    }

    /// Custom chrome replaces the iOS navigation bar. Keep back gestures confined
    /// to the leading edge, not the horizontal scroll areas inside tables and code.
    func libraryBack(_ action: @escaping () -> Void) -> some View {
        self.background {
            Button("返回", action: action).keyboardShortcut(.cancelAction)
                .frame(width: 0, height: 0).opacity(0).accessibilityHidden(true)
        }
        #if os(iOS)
        .accessibilityAction(.escape) { action() }
        .simultaneousGesture(DragGesture(minimumDistance: 18, coordinateSpace: .local).onEnded { drag in
            guard drag.startLocation.x <= 24, drag.translation.width > 64,
                  drag.translation.width > abs(drag.translation.height) * 1.5 else { return }
            action()
        })
        #endif
    }

    func libraryFind(enabled: Bool, perform: @escaping () -> Void) -> some View {
        self.background {
            if enabled {
                Group {
                    Button("查找", action: perform).keyboardShortcut("/", modifiers: [])
                    Button("查找", action: perform).keyboardShortcut("f", modifiers: .control)
                    #if os(iOS)
                    Button("查找", action: perform).keyboardShortcut("f", modifiers: .command)
                    #endif
                }
                .frame(width: 0, height: 0).opacity(0).accessibilityHidden(true)
            }
        }
        #if os(macOS)
        .onReceive(NotificationCenter.default.publisher(for: .nexSessionFind)) { _ in if enabled { perform() } }
        #endif
    }
}

/// One live surface per visible workspace. Private responses stay in view state;
/// actual HTTP reads use CoreClient's uncached ephemeral session.
@MainActor @Observable
final class LibraryModel {
    let workspace: WorkspaceStore
    let scope: LibraryScope
    let editor: LibraryEditing
    private(set) var shelf: MemoryShelf?
    private(set) var failure: String?
    private(set) var legacy = false
    var notice: String?
    private var stopped = false
    @ObservationIgnored private var version = 0
    @ObservationIgnored private var initialized = false
    @ObservationIgnored private var positionWrite: Task<Void, Never>?

    init(workspace: WorkspaceStore, scope: LibraryScope, editor: LibraryEditing) {
        self.workspace = workspace; self.scope = scope; self.editor = editor
    }

    var current: Bool { !stopped && failure == nil && LibraryScope(workspace) == scope }

    func stop() {
        stopped = true
        version += 1
        shelf = nil
    }

    /// A rejected request must also evict the other surfaces behind it. A revision
    /// conflict is not permission to guess a source number from a newer edition.
    @discardableResult func handle(_ error: Error, stale: Bool = false) -> Bool {
        guard current, !Task.isCancelled else { return true }
        let e = CoreError.wrap(error)
        let denied = e.status == 401 || e.status == 403
        guard denied || (stale && (e.status == 404 || e.status == 409 || e.status == 410)) else { return false }
        if denied { editor.draft = nil }
        failure = denied ? "无权查看知识库" : "知识库已变化，请重新读取"
        shelf = nil
        version += 1
        return true
    }

    func start(revalidate: Bool) async {
        stopped = false; failure = nil; legacy = false
        if revalidate {
            let updated = await workspace.refresh()
            guard !Task.isCancelled, current else { return }
            guard updated else { failure = workspace.notice ?? "无法确认工作区状态"; return }
        }
        await refresh()
        // Check just the index while open. No observer on the busy workspace cursor,
        // no reconnect, and never replace the document under the reader's finger.
        while current, !legacy, !Task.isCancelled {
            do { try await Task.sleep(for: .seconds(35)) } catch { return }
            guard !Task.isCancelled, current else { return }
            await refresh()
        }
    }

    func refresh() async {
        guard current else { return }
        version += 1
        let request = version
        do {
            let next = try await workspace.memoryShelf()
            guard request == version, current, !Task.isCancelled else { return }
            shelf = next
            if !initialized, next.needsBaseline == true {
                initialized = true
                do { try await workspace.initializeLibraryReading(revision: next.revision) }
                catch {
                    initialized = false
                    handle(error)
                }
            }
        } catch {
            guard !handle(error), request == version else { return }
            let e = CoreError.wrap(error)
            if e.status == 404 && shelf == nil { legacy = true }
            else if shelf == nil { failure = e.message }
            else { notice = e.message }
        }
    }

    func record(_ change: LibraryReadingUpdate) async {
        guard current, !Task.isCancelled else { return }
        do {
            try await workspace.updateLibraryReading(change)
            guard current, !Task.isCancelled, let b = shelf?.books.firstIndex(where: { $0.id == change.bookId }),
                  let c = shelf?.books[b].chapters.firstIndex(where: { $0.id == change.chapterId && $0.revision == change.revision }) else { return }
            version += 1
            if let saved = change.saved { shelf?.books[b].chapters[c].saved = saved }
            if change.seen == true { shelf?.books[b].chapters[c].unread = false }
            if let position = change.position {
                shelf?.books[b].position = LibraryPosition(chapterId: change.chapterId, blockId: position.blockId, offset: position.offset)
            }
        } catch {
            // A late position write for an old edition must not evict the new draft.
            if !handle(error, stale: editor.draft == nil) { notice = CoreError.wrap(error).message }
        }
    }

    /// A final position may outlive a popped book. Keep only opaque coordinates in
    /// this queue. A slower, older request must not overwrite a newer one.
    func enqueuePosition(_ position: LibraryReadingUpdate) {
        let previous = positionWrite
        positionWrite = Task { [weak self, workspace, scope] in
            await previous?.value
            guard LibraryScope(workspace) == scope, self?.failure == nil else { return }
            if let self, self.current { await self.record(position) }
            else { try? await workspace.updateLibraryReading(position) }
        }
    }
}

private enum LibraryFilter: String, CaseIterable {
    case all = "全部", core = "核心", topic = "主题", fragment = "片段", document = "文档"

    func includes(_ kind: MemoryLibrary.Kind) -> Bool {
        switch self {
        case .all: true
        case .core: kind == .core
        case .topic: kind == .topic
        case .fragment: kind == .fact || kind == .experience
        case .document: kind == .document
        }
    }
}

/// Keep a slice into the matching text. Only visible rows need to format a snippet.
private struct LibraryResult: Identifiable {
    let item: MemoryLibrary.Item
    let passage: Substring
    let inEvidence: Bool
    var id: String { item.id }

    init?(_ item: MemoryLibrary.Item, query: String) {
        self.item = item
        if query.isEmpty || item.title.localizedStandardContains(query) || item.assistants.contains(where: { $0.localizedStandardContains(query) }) {
            passage = (item.preview ?? item.content)[...]
            inEvidence = false
            return
        }
        func match(_ text: String) -> Substring? {
            guard let range = text.localizedStandardRange(of: query) else { return nil }
            let start = text.index(range.lowerBound, offsetBy: -14, limitedBy: text.startIndex) ?? text.startIndex
            return text[start...]
        }
        if let body = match(item.content) {
            passage = body
            inEvidence = false
            return
        }
        for source in item.evidence {
            let hit = match(source.content)
            if hit != nil || source.assistant.localizedStandardContains(query) {
                passage = hit ?? source.content[...]
                inEvidence = true
                return
            }
        }
        return nil
    }

    var snippet: String {
        let text = passage.prefix(240).split(whereSeparator: \.isWhitespace).joined(separator: " ")
        let plain = LibraryInline(text).plain
        return passage.startIndex == passage.base.startIndex ? plain : "…" + plain
    }
}

struct LibraryBrowser: View {
    let model: LibraryModel
    let pendingOnly: Bool
    var initialItemID: String? = nil
    @State private var openedInitial = false
    @State private var initialMissing = false
    @State private var loadVersion = 0
    @State private var deleting = false
    @State private var deleteError = ""
    private enum Phase { case loading, ready(MemoryLibrary), failed(String) }
    @State private var phase = Phase.loading
    @State private var query = ""
    @State private var filter = LibraryFilter.all
    @State private var selection: LibraryResult?
    @FocusState private var searching: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            switch phase {
            case .loading:
                ProgressView("正在读取知识库…")
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .task { await load() }
            case .failed(let message):
                VStack(spacing: 12) {
                    Text(message).foregroundStyle(Theme.muted).multilineTextAlignment(.center)
                    Button("重试") { phase = .loading }.buttonStyle(.bordered)
                }
                .padding().frame(maxWidth: .infinity, maxHeight: .infinity)
            case .ready(let library):
                results(library)
            }
        }
        .frame(maxWidth: 840, maxHeight: .infinity, alignment: .topLeading)
        .padding(.top, 8)
        .libraryFind(enabled: selection == nil && !searching) { searching = true }
        .sheet(isPresented: Binding(
            get: { selection != nil },
            set: { if !$0 { selection = nil; deleteError = "" } }
        )) {
            if let result = selection, model.current, case .ready(let library) = phase {
                LibraryDetail(item: result.item, showEvidence: result.inEvidence,
                              canDelete: library.canDeleteMemory == true, deleting: deleting,
                              deleteError: deleteError, delete: { remove(result) })
                    .id(result.id)
                    .interactiveDismissDisabled(deleting)
            }
        }
        .onChange(of: model.workspace.sync?.privacyEpoch) {
            if !deleting { Task { await load() } }
        }
        .onChange(of: model.shelf?.revision) {
            if !deleting { Task { await load() } }
        }
    }

    private func remove(_ result: LibraryResult) {
        guard !deleting, model.current, case .ready(let library) = phase,
              library.canDeleteMemory == true, result.id == selection?.id else { return }
        let visible = matches(library)
        let index = visible.firstIndex { $0.id == result.id } ?? 0
        // A topic can take several facts with it. Pick only a surviving row from the fresh snapshot.
        let neighbors = visible.dropFirst(index + 1).map(\.id) + visible.prefix(index).reversed().map(\.id)
        deleting = true
        deleteError = ""
        Task {
            defer { deleting = false }
            do {
                try await model.workspace.deleteLibraryMemory(id: result.id)
                guard model.current else { return }
                await load(afterDeletion: neighbors)
                if model.shelf != nil { await model.refresh() }
            } catch {
                guard !model.handle(error), selection?.id == result.id else { return }
                deleteError = CoreError.wrap(error).message
            }
        }
    }

    private func load(afterDeletion neighbors: [String]? = nil) async {
        guard model.current, !Task.isCancelled else { return }
        loadVersion += 1
        let version = loadVersion
        do {
            let library = try await model.workspace.memoryLibrary()
            guard !Task.isCancelled, model.current, version == loadVersion else { return }
            phase = .ready(library)
            if let neighbors {
                let rows = matches(library)
                let ids = Set(rows.map(\.id))
                let next = neighbors.first { ids.contains($0) }
                selection = rows.first { $0.id == next }
            } else if let initialItemID, !openedInitial {
                openedInitial = true
                selection = matches(library).first { $0.id == initialItemID }
                initialMissing = selection == nil
            } else if let id = selection?.id {
                selection = matches(library).first { $0.id == id }
            }
        } catch {
            guard version == loadVersion, !model.handle(error) else { return }
            selection = nil
            phase = .failed(CoreError.wrap(error).message)
        }
    }

    private var controls: some View {
        VStack(spacing: 12) {
            HStack(spacing: 10) {
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass").foregroundStyle(Theme.muted)
                    TextField("搜索记忆", text: $query)
                        .textFieldStyle(.plain).autocorrectionDisabled().focused($searching)
                        #if os(iOS)
                        .textInputAutocapitalization(.never).submitLabel(.search)
                        #endif
                    if !query.isEmpty {
                        Button { query = "" } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted) }
                            .buttonStyle(.plain).accessibilityLabel("清空搜索")
                    }
                }
                .padding(.horizontal, 12).padding(.vertical, 10)
                .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12))
                Button { phase = .loading } label: {
                    Image(systemName: "arrow.clockwise").frame(width: 44, height: 44).contentShape(Rectangle())
                }
                .buttonStyle(.plain).accessibilityLabel("刷新知识库").help("刷新知识库")
            }
            Picker("分类", selection: $filter) {
                ForEach(LibraryFilter.allCases, id: \.self) { Text($0.rawValue).tag($0) }
            }
            .pickerStyle(.segmented).labelsHidden()
        }
    }

    private func matches(_ library: MemoryLibrary) -> [LibraryResult] {
        let term = query.trimmingCharacters(in: .whitespacesAndNewlines)
        return library.items.compactMap {
            (!pendingOnly || $0.pending == true) && filter.includes($0.kind) ? LibraryResult($0, query: term) : nil
        }
    }

    @ViewBuilder private func results(_ library: MemoryLibrary) -> some View {
        let rows = matches(library)
        controls.padding(.horizontal, 16)
        HStack {
            Text("\(rows.count) 条").monospacedDigit()
            if initialMissing { Text("记忆已失效") }
            if model.legacy { LibrarySettingsButton() }
            Spacer()
            if !library.enabled { Text("自动收集已关闭") }
        }
        .font(.subheadline).foregroundStyle(Theme.muted).padding(.horizontal, 16)
        if rows.isEmpty {
            Text(library.items.isEmpty ? "暂无记忆" : "没有匹配的记忆")
                .foregroundStyle(Theme.muted).frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            List(rows) { result in
                Button { initialMissing = false; deleteError = ""; selection = result } label: {
                    HStack(spacing: 12) {
                        VStack(alignment: .leading, spacing: 5) {
                            Text(verbatim: result.item.title).font(.headline).lineLimit(1)
                            Text(verbatim: result.snippet).font(.subheadline).foregroundStyle(Theme.muted).lineLimit(2)
                        }
                        .frame(maxWidth: .infinity, alignment: .leading).multilineTextAlignment(.leading)
                        Image(systemName: "chevron.right").font(.caption).foregroundStyle(Theme.muted)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .listRowBackground(Color.clear)
                .listRowInsets(EdgeInsets(top: 12, leading: 16, bottom: 12, trailing: 16))
            }
            .listStyle(.plain).scrollContentBackground(.hidden)
            #if os(iOS)
            .scrollDismissesKeyboard(.interactively)
            #endif
        }
    }
}

/// An unfiled search hit opens the actual memory by ID, never by matching a title or excerpt.
struct LibraryItemSheet: View {
    let model: LibraryModel
    let itemID: String
    @Environment(\.dismiss) private var dismiss
    @State private var item: MemoryLibrary.Item?
    @State private var error: String?
    @State private var retry = 0

    var body: some View {
        ZStack {
            if model.current, let item {
                LibraryDetail(item: item, showEvidence: true)
            } else {
                VStack {
                    HStack { Spacer(); Button("完成") { dismiss() }.keyboardShortcut(.cancelAction) }.padding()
                    if let error { LibraryFailure(message: error) { retry += 1 } }
                    else { ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity) }
                }
                #if os(macOS)
                .frame(minWidth: 460, minHeight: 360)
                #endif
            }
        }
        .task(id: retry) {
            error = nil
            do {
                let snapshot = try await model.workspace.memoryLibrary()
                guard model.current, !Task.isCancelled else { return }
                item = snapshot.items.first { $0.id == itemID }
                if item == nil { model.handle(CoreError.identityChanged("记忆已不可用"), stale: true) }
            } catch { if !model.handle(error) { self.error = CoreError.wrap(error).message } }
        }
        .onChange(of: model.workspace.sync?.privacyEpoch) { retry += 1 }
    }
}

extension MemoryLibrary.Origin {
    var label: String {
        switch self {
        case .core: "核心记忆"
        case .summary: "主题整理"
        case .user: "用户陈述"
        case .assistant: "助手整理"
        case .tool: "工具记录"
        case .conversation: "对话提取"
        case .nexagent: "NexAgent"
        case .manual: "手动添加"
        }
    }
}

/// Full-page direct item view opened from a reply's reference card (`document:<id>` / `memory:<id>`).
/// Going back returns directly to the conversation ("返回对话"); the user can also switch to the full shelf.
private struct LibraryDirectItemView: View {
    let model: LibraryModel
    let itemID: String
    let exit: () -> Void
    let openShelf: () -> Void
    @State private var item: MemoryLibrary.Item?
    @State private var loaded = false
    @State private var error: String?
    @State private var retry = 0
    @State private var showEvidence = true

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Button(action: exit) {
                    Label("返回对话", systemImage: "chevron.left")
                        .frame(minHeight: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(Theme.brandInk)
                Spacer()
                Button("全部知识库", action: openShelf)
                    .buttonStyle(.plain)
                    .font(.subheadline)
                    .foregroundStyle(Theme.muted)
            }
            .padding(.horizontal, 18)
            Divider()

            Group {
                if model.current, let item {
                    LibraryItemContent(item: item, showEvidence: $showEvidence)
                } else if let error {
                    LibraryFailure(message: error) { retry += 1 }
                } else if loaded {
                    VStack(spacing: 12) {
                        Text("记忆已失效").foregroundStyle(Theme.muted)
                        HStack(spacing: 10) {
                            Button("重试") { retry += 1 }.buttonStyle(.bordered)
                            Button("查看知识库", action: openShelf).buttonStyle(.bordered)
                        }
                    }
                    .padding()
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                } else {
                    ProgressView("正在读取记忆…")
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
        }
        .libraryBack(exit)
        .onChange(of: model.workspace.sync?.privacyEpoch) { retry += 1 }
        .task(id: retry) {
            error = nil
            loaded = false
            do {
                let snapshot = try await model.workspace.memoryLibrary()
                guard !Task.isCancelled else { return }
                // A library that changed hands meanwhile shows nothing from it: the item reads as gone, with 重试.
                item = model.current ? snapshot.items.first(where: { $0.id == itemID }) : nil
                loaded = true
            } catch {
                guard !Task.isCancelled else { return }
                // An access failure is shown by the library itself (above this view); anything else here.
                if !model.handle(error) {
                    self.error = CoreError.wrap(error).message
                }
                loaded = true
            }
        }
    }
}

private struct LibraryDetail: View {
    let item: MemoryLibrary.Item
    @State var showEvidence: Bool
    var canDelete = false
    var deleting = false
    var deleteError = ""
    var delete: (() -> Void)? = nil
    @State private var confirmingDelete = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text(item.origin.label).font(.subheadline).foregroundStyle(Theme.muted)
                Spacer()
                if canDelete, item.id.hasPrefix("memory:"), [.topic, .fact, .experience].contains(item.kind) {
                    Button("删除", role: .destructive) { confirmingDelete = true }
                        .foregroundStyle(Theme.danger)
                        .alert("删除这条记忆？", isPresented: $confirmingDelete) {
                            Button("取消", role: .cancel) {}
                            Button("删除", role: .destructive) { delete?() }
                        } message: { Text("助手不再使用这条内容。") }
                }
                Button("完成") { dismiss() }.keyboardShortcut(.cancelAction)
            }
            .disabled(deleting)
            .padding(.horizontal, 20).padding(.vertical, 16)
            if !deleteError.isEmpty {
                Text(deleteError).font(.caption).foregroundStyle(Theme.danger).padding(.horizontal, 20)
            }
            LibraryItemContent(item: item, showEvidence: $showEvidence)
        }
        #if os(macOS)
        .frame(minWidth: 460, idealWidth: 600, minHeight: 360, idealHeight: 540)
        #endif
    }
}

private struct LibraryItemContent: View {
    let item: MemoryLibrary.Item
    @Binding var showEvidence: Bool

    private var scopeLabel: String {
        if item.scope == .workspace { return "共享" }
        let label = item.scope == .restricted ? "受限" : "助手"
        return item.assistants.isEmpty ? label : label + "：" + item.assistants.joined(separator: "、")
    }

    private func date(_ milliseconds: Double) -> String {
        Date(timeIntervalSince1970: milliseconds / 1000).formatted(date: .numeric, time: .shortened)
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                VStack(alignment: .leading, spacing: 6) {
                    Text(item.origin.label).font(.caption).foregroundStyle(Theme.muted)
                    Text(verbatim: item.title).font(.title2.bold()).textSelection(.enabled)
                    Text("\(scopeLabel) · 更新于 \(date(item.updatedAt))").font(.subheadline).foregroundStyle(Theme.muted)
                }
                Text(verbatim: item.content).lineSpacing(5).textSelection(.enabled)
                if !item.evidence.isEmpty {
                    Divider()
                    DisclosureGroup("依据 \(item.evidence.count) 条", isExpanded: $showEvidence) {
                        ForEach(item.evidence.indices, id: \.self) { index in
                            let source = item.evidence[index]
                            VStack(alignment: .leading, spacing: 6) {
                                Text([source.assistant, source.origin.label, date(source.updatedAt)].filter { !$0.isEmpty }.joined(separator: " · "))
                                    .font(.caption).foregroundStyle(Theme.muted)
                                Text(verbatim: source.content).lineSpacing(4).textSelection(.enabled)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading).padding(.top, 12)
                        }
                    }
                }
            }
            .frame(maxWidth: 720, alignment: .leading)
            .padding(.horizontal, 20).padding(.top, 16).padding(.bottom, 24)
            .frame(maxWidth: .infinity, alignment: .center)
        }
    }
}
