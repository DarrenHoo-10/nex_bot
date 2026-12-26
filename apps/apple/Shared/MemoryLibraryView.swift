import SwiftUI
import Observation
import NexClientKit

#if os(macOS)
import AppKit
#else
import UIKit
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

#if os(iOS)
@MainActor
private final class BackgroundDeletionDrain {
    private var taskID: UIBackgroundTaskIdentifier = .invalid
    private var drainTask: Task<Void, Never>?

    func start(queue: LibraryDeletions) {
        taskID = UIApplication.shared.beginBackgroundTask(withName: "Memory deletion") { [weak self] in
            self?.expire()
        }
        guard taskID != .invalid else { return }
        drainTask = Task { @MainActor [self] in
            await queue.drain()
            self.finish()
        }
    }

    private func expire() {
        drainTask?.cancel()
        finish()
    }

    private func finish() {
        drainTask = nil
        guard taskID != .invalid else { return }
        let current = taskID
        taskID = .invalid
        UIApplication.shared.endBackgroundTask(current)
    }
}
#endif

/// Preserve unsaved input across foreground checks, but never reuse a book,
/// excerpts, open sheets or results from a suspended session.
private struct LibraryWindow: View {
    let workspace: WorkspaceStore
    let scope: LibraryScope
    let initialItemID: String?
    let exit: () -> Void
    @Environment(\.scenePhase) private var scenePhase
    @State private var navigation = LibraryNavigation()
    @State private var editor = LibraryEditing()
    @State private var confirmingExit = false
    @State private var generation = 0
    @State private var suspended = false

    private func suspend() {
        let queue = workspace.libraryDeletions
        queue.flush()
        #if os(iOS)
        guard queue.hasPendingWork else { return }
        BackgroundDeletionDrain().start(queue: queue)
        #endif
    }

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
                                 navigation: navigation, exit: requestExit, revalidate: generation > 0)
                    .id(generation)
            }
        }
        .onDisappear { workspace.libraryDeletions.flush() }
        .libraryDiscardConfirmation($confirmingExit) { editor.draft = nil; exit() }
        .onChange(of: scenePhase) { _, next in
            if next == .background {
                suspend()
                suspended = true
            }
            if next == .active {
                generation += 1
                suspended = false
            }
        }
        #if os(macOS)
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.willSleepNotification)) { _ in suspend(); suspended = true }
        .onReceive(NotificationCenter.default.publisher(for: NSWindow.willCloseNotification)) { notification in
            if let window = notification.object as? NSWindow, window.identifier?.rawValue.contains("main") == true {
                workspace.libraryDeletions.flush()
            }
        }
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.didWakeNotification)) { _ in
            generation += 1; suspended = false
        }
        #endif
    }
}

@MainActor @Observable
final class LibraryNavigation {
    var path: [LibraryRoute] = []
    var memoryID: String?
    var project: String?
    var tab = LibraryTab.memories
    var resolved = false
    var direct = false

    func home() {
        direct = false
        memoryID = nil
        path.removeAll()
    }
}

private struct LibraryWorkspace: View {
    @State private var model: LibraryModel
    let initialItemID: String?
    let navigation: LibraryNavigation
    let exit: () -> Void
    let revalidate: Bool
    @State private var retry = 0

    init(workspace: WorkspaceStore, scope: LibraryScope, editor: LibraryEditing, initialItemID: String?, navigation: LibraryNavigation, exit: @escaping () -> Void, revalidate: Bool) {
        _model = State(initialValue: LibraryModel(workspace: workspace, scope: scope, editor: editor, navigation: navigation))
        self.initialItemID = initialItemID
        self.navigation = navigation
        self.exit = exit
        self.revalidate = revalidate
    }

    private func finish(_ draft: LibraryDraft) async {
        guard let receipt = draft.receipt else { return }
        await model.refresh()
        guard !Task.isCancelled, draft.matches(model) else { return }
        if navigation.memoryID != nil {
            model.notice = receipt.warning ?? model.notice
            model.editor.draft = nil
            return
        }
        let book = model.shelf?.books.first { $0.id == receipt.bookID }
        let chapter = receipt.chapterID ?? receipt.documentID.flatMap { id in
            book?.chapters.first(where: { $0.documentId == id })?.id
        }
        let next = LibraryRoute(bookID: receipt.bookID, chapterID: chapter)
        if !navigation.path.isEmpty && draft.bookID != nil { navigation.path[navigation.path.count - 1] = next }
        else { navigation.path.append(next) }
        if let warning = receipt.warning { model.notice = warning }
        model.editor.draft = nil
    }

    private func back() {
        if navigation.direct && navigation.path.count <= 1 { exit() }
        else if !navigation.path.isEmpty { navigation.path.removeLast() }
        else { navigation.memoryID = nil }
    }

    private func resolveReference() {
        guard !navigation.resolved, let id = initialItemID, model.feed != nil else { return }
        navigation.resolved = true
        navigation.direct = true
        if model.entry(id) != nil {
            navigation.memoryID = id
            return
        }
        if id.hasPrefix("document:") {
            let document = String(id.dropFirst("document:".count))
            for book in model.shelf?.books ?? [] {
                if let chapter = book.chapters.first(where: { $0.documentId == document }) {
                    navigation.tab = .documents
                    navigation.path.append(LibraryRoute(bookID: book.id, chapterID: chapter.id))
                    return
                }
            }
        }
        navigation.memoryID = id
    }

    private var homeVisible: Bool {
        navigation.path.isEmpty && navigation.memoryID == nil && model.editor.draft == nil
    }

    @ViewBuilder private var destination: some View {
        if let draft = model.editor.draft, draft.matches(model) {
            LibraryEditorView(model: model, draft: draft)
                .id(ObjectIdentifier(draft))
                .task(id: draft.receipt?.bookID) { await finish(draft) }
        } else if let route = navigation.path.last {
            LibraryBookView(model: model, route: route, back: back, open: { navigation.path.append($0) })
                .id(route.id)
        } else if let id = navigation.memoryID {
            if let entry = model.entry(id) {
                MemoryDetailView(model: model, summary: entry, back: back).id(id)
            } else {
                LibraryShell(backLabel: navigation.direct ? "返回对话" : "记忆", exit: back) {
                    LibraryFailure(message: "记忆已失效") { Task { await model.refresh() } }
                }
            }
        }
    }

    var body: some View {
        ZStack {
            if let error = model.failure {
                LibraryShell(exit: exit) {
                    LibraryFailure(message: error) { retry += 1 }
                }
            } else if let shelf = model.shelf, let feed = model.feed, model.current {
                ZStack {
                    MemoryBookshelf(model: model, shelf: shelf, feed: feed, visible: homeVisible, exit: exit)
                        .opacity(homeVisible ? 1 : 0).disabled(!homeVisible).accessibilityHidden(!homeVisible)
                    destination
                }
                .overlay(alignment: .bottom) {
                    MemoryUndoBar(model: model, home: homeVisible)
                }
                .sheet(item: Bindable(model).form) { form in
                    if model.current { MemoryFormView(model: model, form: form).id(form.id) }
                }
                .onChange(of: feed.revision, initial: true) { resolveReference() }
            } else {
                LibraryShell(exit: exit) { ProgressView("正在读取知识库…") }
            }
        }
        .task(id: retry) { await model.start(revalidate: revalidate) }
        .onChange(of: model.deletions.revision) { Task { await model.refresh() } }
        // Every correction and deletion of the owner raises the epoch: read again in place, and keep the page and a draft as they are until then.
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
    private(set) var feed: MemoryFeed?
    private(set) var legacyFeed = false
    let navigation: LibraryNavigation
    var deletions: LibraryDeletions { workspace.libraryDeletions }
    var form: MemoryForm?
    var moveUndo: MemoryMoveUndo?
    var mergeUndo: MemoryMergeUndo?
    var writing = false
    var mutation = 0
    @ObservationIgnored var pendingReplacement: (from: String, to: String)?

    func entry(_ id: String) -> MemoryEntry? {
        guard !deletions.hidden.contains(id) else { return nil }
        return feed?.items.first { $0.id == id }
    }

    func project(_ key: String?) -> MemoryProject? {
        feed?.projects.first { $0.key == key }
    }

    var notice: String?
    private var stopped = false
    @ObservationIgnored private var version = 0
    @ObservationIgnored private var initialized = false
    @ObservationIgnored private var positionWrite: Task<Void, Never>?

    init(workspace: WorkspaceStore, scope: LibraryScope, editor: LibraryEditing, navigation: LibraryNavigation) {
        self.navigation = navigation
        self.workspace = workspace; self.scope = scope; self.editor = editor
    }

    var current: Bool {
        !stopped && failure == nil && LibraryScope(workspace) == scope
    }

    func stop() {
        deletions.flush()
        stopped = true
        form = nil
        moveUndo = nil
        mergeUndo = nil
        pendingReplacement = nil
        notice = nil
        version += 1
        feed = nil
        shelf = nil
        legacyFeed = false
    }

    /// A rejected request must also evict the other surfaces behind it. A revision
    /// conflict is not permission to guess a source number from a newer edition.
    @discardableResult func handle(_ error: Error, stale: Bool = false) -> Bool {
        guard current, !Task.isCancelled else { return true }
        let e = CoreError.wrap(error)
        let denied = e.status == 401 || e.status == 403
        guard denied || (stale && (e.status == 404 || e.status == 409 || e.status == 410)) else { return false }
        if denied { editor.draft = nil }
        notice = nil
        form = nil
        moveUndo = nil
        mergeUndo = nil
        pendingReplacement = nil
        failure = denied ? "无权查看知识库" : "知识库已变化，请重新读取"
        feed = nil
        shelf = nil
        legacyFeed = false
        version += 1
        return true
    }

    func start(revalidate: Bool) async {
        stopped = false; failure = nil
        if revalidate {
            let updated = await workspace.refresh()
            guard !Task.isCancelled, current else { return }
            guard updated else { failure = workspace.notice ?? "无法确认工作区状态"; return }
        }
        await refresh()
        // Poll the two indexes without observing the busy conversation cursor.
        while current, !Task.isCancelled {
            do { try await Task.sleep(for: .seconds(35)) } catch { return }
            guard !Task.isCancelled, current else { return }
            await refresh()
        }
    }

    private func fetchMemoryFeed() async -> Result<MemoryFeed, Error> {
        do { return .success(try await workspace.memoryFeed()) }
        catch { return .failure(error) }
    }

    @discardableResult
    func refresh() async -> Bool {
        guard current else { return false }
        version += 1
        let request = version
        do {
            if let error = deletions.failure {
                deletions.failure = nil
                guard !handle(error) else { return false }
                let detail = error.message.trimmingCharacters(in: .whitespacesAndNewlines)
                if error.status == 404 || error.status == 410 {
                    if !detail.isEmpty { notice = detail }
                } else {
                    notice = detail.isEmpty ? "删除失败，已恢复这条记忆" : "删除失败，已恢复这条记忆：\(detail)"
                }
            }
            let revision = deletions.revision
            async let shelfTask = workspace.memoryShelf()
            async let feedTask = fetchMemoryFeed()
            let next = try await shelfTask
            let feedResult = await feedTask
            let memories: MemoryFeed
            let isLegacy: Bool
            switch feedResult {
            case .success(let value):
                memories = value
                isLegacy = false
            case .failure(let error):
                let wrapped = CoreError.wrap(error)
                if wrapped.status == 404 {
                    memories = MemoryFeed(enabled: next.enabled, revision: next.revision, projects: [], items: [])
                    isLegacy = true
                } else {
                    throw error
                }
            }
            guard request == version, current, !Task.isCancelled else { return false }
            guard revision == deletions.revision else { return false }
            deletions.reconcile(memories, since: revision)
            legacyFeed = isLegacy
            feed = memories
            shelf = next
            if isLegacy, navigation.tab == .memories {
                navigation.tab = .documents
            }
            if let replacing = pendingReplacement {
                if memories.items.contains(where: { $0.id == replacing.to }) {
                    pendingReplacement = nil
                    if navigation.memoryID == replacing.from {
                        navigation.memoryID = replacing.to
                    }
                } else if !memories.items.contains(where: { $0.id == replacing.from }) {
                    pendingReplacement = nil
                }
            }
            if project(navigation.project) == nil { navigation.project = nil }
            if !initialized, next.needsBaseline == true {
                initialized = true
                do { try await workspace.initializeLibraryReading(revision: next.revision) }
                catch {
                    initialized = false
                    handle(error)
                }
            }
            return true
        } catch {
            guard !handle(error), request == version else { return false }
            let e = CoreError.wrap(error)
            if e.status == 404 || shelf == nil {
                failure = e.message
                feed = nil
                shelf = nil
            }
            else { notice = e.message }
            return false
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
