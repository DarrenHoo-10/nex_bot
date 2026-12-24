import SwiftUI
import NexClientKit

struct MemoryMoveUndo: Identifiable {
    let id = UUID()
    let entryID, previous: String
    let previousName: String?
    let destination: String
}

struct MemoryMergeUndo: Identifiable {
    let id = UUID()
    let mergedKey, mergedName, targetName: String
}

extension LibraryModel {
    static let dailyProject = MemoryProject(key: "日常", kind: "daily", name: "日常", cover: .notes, count: 0)

    /// Projects including "日常" even when it currently has 0 items, for add/move/merge pickers.
    var selectableProjects: [MemoryProject] {
        let projects = feed?.projects ?? []
        if projects.contains(where: { $0.kind == "daily" || $0.key == Self.dailyProject.key }) {
            return projects
        }
        return projects + [Self.dailyProject]
    }

    /// Serialize writes from menus, sheets and detail. Drain staged deletions first
    /// so a pending delete cannot race with a follow-up write, and never resolve a
    /// stale client after suspension.
    @discardableResult func write(
        onError: ((String) -> Void)? = nil,
        _ operation: (CoreClient) async throws -> Void
    ) async -> Bool {
        await performWrite(replacingID: nil, onError: onError) { client in
            try await operation(client)
            return nil
        }
    }

    @discardableResult func write(
        replacingID from: String,
        onError: ((String) -> Void)? = nil,
        _ operation: (CoreClient) async throws -> String
    ) async -> Bool {
        await performWrite(replacingID: from, onError: onError) { client in
            try await operation(client)
        }
    }

    private func performWrite(
        replacingID from: String?,
        onError: ((String) -> Void)?,
        _ operation: (CoreClient) async throws -> String?
    ) async -> Bool {
        guard current, !writing else { return false }
        writing = true
        defer { writing = false }
        if onError == nil { notice = nil }
        await deletions.drain()
        guard current else { return false }
        if let error = deletions.failure, handle(error) {
            deletions.failure = nil
            return false
        }
        do {
            let nextID = try await operation(workspace.client)
            guard current else { return false }
            if let from, let nextID, nextID != from {
                if feed?.items.contains(where: { $0.id == nextID }) == true {
                    if navigation.memoryID == from { navigation.memoryID = nextID }
                } else {
                    pendingReplacement = (from: from, to: nextID)
                }
            }
            _ = await refresh()
            guard current else { return false }
            mutation += 1
            return true
        } catch {
            if !handle(error) {
                let message = CoreError.wrap(error).message
                if let onError { onError(message) }
                else { notice = message }
            }
            return false
        }
    }

    func move(_ entry: MemoryEntry, to target: String? = nil, name: String? = nil, onError: ((String) -> Void)? = nil) async -> Bool {
        let previousName = project(entry.project)?.name
        var destination = ""
        let moved = await write(onError: onError) { client in
            destination = try await client.moveLibraryMemory(id: entry.id, project: target, name: name)
        }
        guard moved else { return false }
        let title = project(destination)?.name ?? name ?? destination
        mergeUndo = nil
        moveUndo = MemoryMoveUndo(entryID: entry.id, previous: entry.project, previousName: previousName, destination: title)
        return true
    }

    @discardableResult
    func unmerge(_ key: String) async -> Bool {
        var restoredKey: String?
        let ok = await write { client in
            restoredKey = try await client.unmergeMemoryProject(key: key)
        }
        guard ok else { return false }
        moveUndo = nil
        mergeUndo = nil
        if let restoredKey, project(restoredKey) != nil {
            navigation.project = restoredKey
        }
        return true
    }

    func remove(_ entry: MemoryEntry) {
        guard current, !writing, entry.can.contains("delete") else { return }
        if moveUndo?.entryID == entry.id { moveUndo = nil }
        deletions.stage(id: entry.id)
        if navigation.memoryID == entry.id { navigation.home() }
    }
}

struct MemoryUndoBar: View {
    let model: LibraryModel
    let home: Bool
    @State private var undoingMoveID: UUID?
    @State private var undoingMergeID: UUID?

    var body: some View {
        GeometryReader { geo in
            VStack {
                Spacer()
                if model.deletions.pending != nil {
                    toast("已删除，助手不再使用") { model.deletions.undo() }
                }
                if let undo = model.moveUndo {
                    let undoing = undoingMoveID == undo.id
                    toast("已移到「\(undo.destination)」") {
                        guard !model.writing, undoingMoveID == nil else { return }
                        undoingMoveID = undo.id
                        Task {
                            let ok = await model.write { client in
                                _ = try await client.moveLibraryMemory(
                                    id: undo.entryID,
                                    project: undo.previous,
                                    name: undo.previousName
                                )
                            }
                            if undoingMoveID == undo.id { undoingMoveID = nil }
                            if ok, model.moveUndo?.id == undo.id { model.moveUndo = nil }
                        }
                    }
                    .disabled(model.writing || undoing)
                    .task(id: "\(undo.id.uuidString)|\(undoing)") {
                        guard !undoing else { return }
                        do { try await Task.sleep(for: .seconds(5)) } catch { return }
                        if model.moveUndo?.id == undo.id { model.moveUndo = nil }
                    }
                }
                if let undo = model.mergeUndo {
                    let undoing = undoingMergeID == undo.id
                    toast("已并入「\(undo.targetName)」") {
                        guard !model.writing, undoingMergeID == nil else { return }
                        undoingMergeID = undo.id
                        Task {
                            _ = await model.unmerge(undo.mergedKey)
                            if undoingMergeID == undo.id { undoingMergeID = nil }
                        }
                    }
                    .disabled(model.writing || undoing)
                    .task(id: "\(undo.id.uuidString)|\(undoing)") {
                        guard !undoing else { return }
                        do { try await Task.sleep(for: .seconds(5)) } catch { return }
                        if model.mergeUndo?.id == undo.id { model.mergeUndo = nil }
                    }
                }
            }
            .frame(maxWidth: .infinity)
            .padding(.bottom, home && memoryUsesTabs(geo.size.width) ? 84 : 26)
        }
    }

    private func toast(_ message: String, undo: @escaping () -> Void) -> some View {
        HStack(spacing: 16) {
            Text(verbatim: message).memoryFont(14)
            Button("撤销", action: undo).memoryFont(14, .semibold).buttonStyle(.plain)
        }
        .foregroundStyle(Theme.onInk).padding(.horizontal, 18).frame(minHeight: 44)
        .background(Theme.ink, in: RoundedRectangle(cornerRadius: 13)).padding(.horizontal, 12)
    }
}

struct MemoryEntryMenu: View {
    let model: LibraryModel
    let entry: MemoryEntry
    var editableText: String? = nil
    var share: (() -> Void)?

    var body: some View {
        if share != nil || entry.can.contains(where: { ["fix", "move", "delete"].contains($0) }) {
            Menu {
                if entry.can.contains("fix") {
                    Button("改正", systemImage: "pencil") { model.form = .fix(entry, editableText: editableText) }
                }
                if entry.can.contains("move") {
                    Menu("换项目", systemImage: "folder") {
                        ForEach(model.selectableProjects) { project in
                            if project.key != entry.project && project.kind != "me" {
                                Button(project.name) { Task { _ = await model.move(entry, to: project.key) } }
                            }
                        }
                        Button("新项目", systemImage: "plus") { model.form = .newProject(entry) }
                    }
                }
                if let share { Button("可用范围", systemImage: "person.2", action: share) }
                if entry.can.contains("delete") {
                    Button("删除", systemImage: "trash", role: .destructive) { model.remove(entry) }
                }
            } label: {
                Image(systemName: "ellipsis").frame(width: 32, height: 32).contentShape(Rectangle()).hitSlop()
            }
            .libraryMenuStyle().accessibilityLabel("更多").help("更多").disabled(model.writing)
        }
    }
}

struct MemoryProjectMenu: View {
    let model: LibraryModel
    let project: MemoryProject
    @State private var merging: MemoryProject?
    @State private var unmerging: MemoryProject.MergedSource?
    @State private var deleting = false

    private var targets: [MemoryProject] {
        model.selectableProjects.filter { $0.key != project.key && $0.kind != "me" }
    }

    private var mergedSources: [MemoryProject.MergedSource] {
        project.merged ?? []
    }

    private var editableProject: Bool {
        project.kind == "project"
    }

    var body: some View {
        HStack(spacing: 4) {
            Text(verbatim: project.name).memoryHeading()
            if editableProject || !mergedSources.isEmpty {
                Menu {
                    if editableProject {
                        Button("改名", systemImage: "pencil") { model.form = .rename(project) }
                        Menu("并入其他项目", systemImage: "arrow.triangle.merge") {
                            ForEach(targets) { target in
                                Button(target.name) { merging = target }
                            }
                        }.disabled(targets.isEmpty)
                    }
                    if !mergedSources.isEmpty {
                        Menu("拆开已合并项目", systemImage: "arrow.triangle.branch") {
                            ForEach(mergedSources) { source in
                                Button(source.name) { unmerging = source }
                            }
                        }
                    }
                    if editableProject {
                        Button("删除", systemImage: "trash", role: .destructive) { deleting = true }
                    }
                } label: {
                    Image(systemName: "ellipsis").frame(width: 36, height: 36).contentShape(Rectangle())
                }
                .libraryMenuStyle().accessibilityLabel("项目操作").help("项目操作")
                .disabled(model.writing || !model.deletions.hidden.isEmpty)
            }
        }
        .alert("删除「\(project.name)」？", isPresented: $deleting) {
            Button("取消", role: .cancel) {}
            Button("删除", role: .destructive) {
                Task {
                    if await model.write({ try await $0.deleteMemoryProject(key: project.key) }) {
                        model.moveUndo = nil
                        model.mergeUndo = nil
                        model.navigation.project = nil
                    }
                }
            }
        } message: { Text("将同时删除 \(project.count) 条记忆，以后也不再收集。") }
        .alert("并入其他项目？", isPresented: Binding(get: { merging != nil }, set: { if !$0 { merging = nil } }),
               presenting: merging) { target in
            Button("取消", role: .cancel) {}
            Button("并入") {
                Task {
                    if await model.write({ try await $0.mergeMemoryProject(key: project.key, into: target.key) }) {
                        model.moveUndo = nil
                        model.mergeUndo = MemoryMergeUndo(
                            mergedKey: project.key,
                            mergedName: project.name,
                            targetName: target.name
                        )
                        model.navigation.project = model.project(target.key) != nil ? target.key : nil
                    }
                }
            }
        } message: { target in Text("将「\(project.name)」并入「\(target.name)」。") }
        .alert("拆开已合并项目？", isPresented: Binding(get: { unmerging != nil }, set: { if !$0 { unmerging = nil } }),
               presenting: unmerging) { source in
            Button("取消", role: .cancel) {}
            Button("拆开") {
                Task { _ = await model.unmerge(source.key) }
            }
        } message: { source in Text("将「\(source.name)」恢复为独立项目。") }
    }
}

enum MemoryForm: Identifiable {
    case add
    case fix(MemoryEntry, editableText: String? = nil)
    case newProject(MemoryEntry)
    case rename(MemoryProject)

    var id: String {
        switch self {
        case .add: "add"
        case .fix(let item, _): "fix:\(item.id)"
        case .newProject(let item): "newProject:\(item.id)"
        case .rename(let project): "rename:\(project.key)"
        }
    }

    var title: String {
        switch self {
        case .add: "记一条"
        case .fix: "改正"
        case .newProject: "新项目"
        case .rename: "改名"
        }
    }

    var value: String {
        switch self {
        case .fix(let item, let editableText):
            if let editableText, !editableText.isEmpty { return editableText }
            return item.conclusion.isEmpty ? item.title : item.conclusion
        case .rename(let project):
            return project.name
        default:
            return ""
        }
    }

    var needsFullText: Bool {
        guard case .fix(let item, let editableText) = self else { return false }
        guard editableText == nil else { return false }
        return item.id.hasPrefix("document:")
            || item.id.hasPrefix("note:")
            || item.id.hasPrefix("memory:")
            || item.id.hasPrefix("core:")
    }

    var hasProvidedEditableText: Bool {
        guard case .fix(_, let editableText) = self, let editableText else { return false }
        return !editableText.isEmpty
    }

    var isDocumentFix: Bool {
        guard case .fix(let item, _) = self else { return false }
        return item.id.hasPrefix("document:")
    }
}

struct MemoryFormView: View {
    let model: LibraryModel
    let form: MemoryForm
    @State private var input: String
    @State private var selected: String
    @State private var error = ""
    @State private var loadingEditableText: Bool
    @State private var usedEditableText: Bool
    @State private var multilineEditor: Bool
    @State private var detailFailed = false
    @State private var loadAttempt = 0
    @FocusState private var focused: Bool

    init(model: LibraryModel, form: MemoryForm) {
        self.model = model
        self.form = form
        let initial = form.needsFullText ? "" : form.value
        _input = State(initialValue: initial)
        _loadingEditableText = State(initialValue: form.needsFullText)
        _usedEditableText = State(initialValue: form.hasProvidedEditableText)
        _multilineEditor = State(initialValue: form.isDocumentFix || initial.contains("\n"))
        let fallback = model.selectableProjects.first(where: { $0.kind == "me" })?.key
            ?? model.selectableProjects.first?.key ?? "me"
        let project = model.navigation.tab == .memories ? model.navigation.project : nil
        _selected = State(initialValue: project ?? fallback)
    }

    private var text: String { input.trimmingCharacters(in: .whitespacesAndNewlines) }

    private func save() async {
        guard !loadingEditableText, !detailFailed, !text.isEmpty, !model.writing else { return }
        error = ""
        let value = text
        let ok: Bool
        switch form {
        case .add:
            ok = await model.write(onError: { error = $0 }) {
                _ = try await $0.addLibraryMemory(text: value, project: selected)
            }
        case .fix(let item, _):
            let replace: Bool? = item.id.hasPrefix("document:") && usedEditableText ? true : nil
            ok = await model.write(replacingID: item.id, onError: { error = $0 }) {
                try await $0.fixLibraryMemory(id: item.id, text: value, replace: replace)
            }
        case .newProject(let item):
            ok = await model.move(item, name: value, onError: { error = $0 })
        case .rename(let project):
            ok = await model.write(onError: { error = $0 }) {
                try await $0.updateMemoryProject(key: project.key, name: value)
            }
        }
        if ok { model.form = nil }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(form.title).memoryHeading()
            Group {
                if loadingEditableText {
                    ProgressView().frame(maxWidth: .infinity, minHeight: multilineEditor ? 160 : 72)
                } else if multilineEditor {
                    ZStack(alignment: .topLeading) {
                        if input.isEmpty {
                            Text("写一句话")
                                .foregroundStyle(Theme.muted)
                                .padding(.horizontal, 5)
                                .padding(.vertical, 8)
                                .allowsHitTesting(false)
                        }
                        TextEditor(text: $input)
                            .scrollContentBackground(.hidden)
                            .focused($focused)
                            .frame(minHeight: 160, idealHeight: 200, maxHeight: 320)
                    }
                } else {
                    switch form {
                    case .add, .fix:
                        TextField("写一句话", text: $input, axis: .vertical)
                            .lineLimit(3...8)
                            .focused($focused)
                    default:
                        TextField("项目名", text: $input)
                            .focused($focused)
                            .onSubmit { Task { await save() } }
                            #if os(iOS)
                            .submitLabel(.done)
                            #endif
                    }
                }
            }
            .textFieldStyle(.plain).memoryFont(16)
            .disabled(loadingEditableText || detailFailed)
            .padding(multilineEditor ? 10 : 14)
            .background(Theme.wash, in: RoundedRectangle(cornerRadius: 12))
            if !error.isEmpty {
                HStack(spacing: 10) {
                    Text(verbatim: error).foregroundStyle(Theme.danger)
                    if detailFailed {
                        Button("重试") { loadAttempt += 1 }.buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                    }
                }
            }
            HStack(spacing: 10) {
                if case .add = form {
                    Picker("项目", selection: $selected) {
                        ForEach(model.selectableProjects) { project in
                            Text(verbatim: project.name).tag(project.key)
                        }
                    }.labelsHidden().pickerStyle(.menu).accessibilityLabel("项目")
                }
                Spacer(minLength: 0)
                Button("取消") { model.form = nil }.keyboardShortcut(.cancelAction)
                Button("保存") { Task { await save() } }
                    .keyboardShortcut(multilineEditor ? KeyboardShortcut(.return, modifiers: .command) : .defaultAction)
                    .buttonStyle(.borderedProminent)
                    .tint(Theme.ink).foregroundStyle(Theme.onInk)
                    .disabled(loadingEditableText || detailFailed || text.isEmpty || model.writing)
            }
        }
        .padding(22).disabled(model.writing).interactiveDismissDisabled(model.writing)
        .onAppear { if !loadingEditableText { focused = true } }
        .task(id: "\(form.id)|\(loadAttempt)") {
            guard case .fix(let item, _) = form, form.needsFullText else { return }
            loadingEditableText = true
            detailFailed = false
            error = ""
            do {
                let detail = try await model.workspace.memoryDetail(id: item.id)
                guard !Task.isCancelled, model.current else { return }
                let full = detail.editableText.flatMap { $0.isEmpty ? nil : $0 }
                usedEditableText = full != nil
                input = full ?? form.value
                multilineEditor = form.isDocumentFix || input.contains("\n")
                loadingEditableText = false
                focused = true
            } catch {
                guard !Task.isCancelled else { return }
                if !model.handle(error) {
                    self.error = CoreError.wrap(error).message
                }
                loadingEditableText = false
                detailFailed = true
            }
        }
        .privacySensitive()
        #if os(macOS)
        .frame(width: 460)
        #else
        .presentationDetents([.medium, .large])
        #endif
    }
}
