import SwiftUI
import NexClientKit

struct MemoryMoveUndo: Identifiable {
    let id = UUID()
    let entryID, previous, destination: String
}

extension LibraryModel {
    /// Serialize writes from menus, sheets and detail. Never resolve a client
    /// again after suspension, including on the undo path.
    @discardableResult func write(_ operation: (CoreClient) async throws -> Void) async -> Bool {
        guard current, !writing else { return false }
        writing = true
        defer { writing = false }
        notice = nil
        do {
            try await operation(workspace.client)
            guard current else { return false }
            await refresh()
            guard current else { return false }
            mutation += 1
            return true
        } catch {
            if !handle(error) { notice = CoreError.wrap(error).message }
            return false
        }
    }

    func move(_ entry: MemoryEntry, to target: String? = nil, name: String? = nil) async -> Bool {
        var destination = ""
        let moved = await write { client in
            destination = try await client.moveLibraryMemory(id: entry.id, project: target, name: name)
        }
        guard moved else { return false }
        let title = project(destination)?.name ?? name ?? destination
        moveUndo = MemoryMoveUndo(entryID: entry.id, previous: entry.project, destination: title)
        return true
    }

    func remove(_ entry: MemoryEntry) {
        guard current, !writing, entry.can.contains("delete") else { return }
        if moveUndo?.entryID == entry.id { moveUndo = nil }
        deletions.stage(id: entry.id, client: workspace.client)
        if navigation.memoryID == entry.id { navigation.home() }
    }
}

struct MemoryUndoBar: View {
    let model: LibraryModel
    let home: Bool

    var body: some View {
        GeometryReader { geo in
            VStack {
                Spacer()
                if model.deletions.pending != nil {
                    toast("已删除，助手不再使用") { model.deletions.undo() }
                }
                if let undo = model.moveUndo {
                    toast("已移到「\(undo.destination)」") {
                        Task {
                            let ok = await model.write { client in
                                _ = try await client.moveLibraryMemory(id: undo.entryID, project: undo.previous)
                            }
                            if ok { model.moveUndo = nil }
                        }
                    }
                    .disabled(model.writing)
                    .task(id: undo.id) {
                        do { try await Task.sleep(for: .seconds(5)) } catch { return }
                        if model.moveUndo?.id == undo.id { model.moveUndo = nil }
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
    var share: (() -> Void)?

    var body: some View {
        if share != nil || entry.can.contains(where: { ["fix", "move", "delete"].contains($0) }) {
            Menu {
                if entry.can.contains("fix") {
                    Button("改正", systemImage: "pencil") { model.form = .fix(entry) }
                }
                if entry.can.contains("move") {
                    Menu("换项目", systemImage: "folder") {
                        ForEach(model.feed?.projects ?? []) { project in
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
                Image(systemName: "ellipsis").frame(width: 32, height: 32).contentShape(Rectangle())
            }
            .libraryMenuStyle().accessibilityLabel("更多").help("更多").disabled(model.writing)
        }
    }
}

struct MemoryProjectMenu: View {
    let model: LibraryModel
    let project: MemoryProject
    @State private var merging: MemoryProject?
    @State private var deleting = false

    private var targets: [MemoryProject] {
        (model.feed?.projects ?? []).filter { $0.key != project.key && $0.kind != "me" }
    }

    var body: some View {
        HStack(spacing: 4) {
            Text(verbatim: project.name).memoryHeading()
            Menu {
                Button("改名", systemImage: "pencil") { model.form = .rename(project) }
                Menu("并入其他项目", systemImage: "arrow.triangle.merge") {
                    ForEach(targets) { target in
                        Button(target.name) { merging = target }
                    }
                }.disabled(targets.isEmpty)
                Button("删除", systemImage: "trash", role: .destructive) { deleting = true }
            } label: {
                Image(systemName: "ellipsis").frame(width: 36, height: 36).contentShape(Rectangle())
            }
            .libraryMenuStyle().accessibilityLabel("项目操作").help("项目操作")
            .disabled(model.writing || !model.deletions.hidden.isEmpty)
        }
        .alert("删除「\(project.name)」？", isPresented: $deleting) {
            Button("取消", role: .cancel) {}
            Button("删除", role: .destructive) {
                Task {
                    if await model.write({ try await $0.deleteMemoryProject(key: project.key) }) {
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
                        model.navigation.project = target.key
                    }
                }
            }
        } message: { target in Text("将「\(project.name)」并入「\(target.name)」。") }
    }
}

enum MemoryForm: Identifiable {
    case add, fix(MemoryEntry), newProject(MemoryEntry), rename(MemoryProject)

    var id: String {
        switch self {
        case .add: "记一条"
        case .fix: "改正"
        case .newProject: "新项目"
        case .rename: "改名"
        }
    }

    var value: String {
        switch self {
        case .fix(let item): item.conclusion.isEmpty ? item.title : item.conclusion
        case .rename(let project): project.name
        default: ""
        }
    }
}

struct MemoryFormView: View {
    let model: LibraryModel
    let form: MemoryForm
    @State private var input: String
    @State private var selected: String
    @FocusState private var focused: Bool

    init(model: LibraryModel, form: MemoryForm) {
        self.model = model
        self.form = form
        _input = State(initialValue: form.value)
        let fallback = model.feed?.projects.first(where: { $0.kind == "me" })?.key ?? "me"
        let project = model.navigation.tab == .memories ? model.navigation.project : nil
        _selected = State(initialValue: project ?? fallback)
    }

    private var text: String { input.trimmingCharacters(in: .whitespacesAndNewlines) }

    private func save() async {
        let value = text
        let ok: Bool
        switch form {
        case .add:
            ok = await model.write { _ = try await $0.addLibraryMemory(text: value, project: selected) }
        case .fix(let item):
            var next = item.id
            ok = await model.write { next = try await $0.fixLibraryMemory(id: item.id, text: value) }
            if ok, model.navigation.memoryID == item.id { model.navigation.memoryID = next }
        case .newProject(let item):
            ok = await model.move(item, name: value)
        case .rename(let project):
            ok = await model.write { try await $0.updateMemoryProject(key: project.key, name: value) }
        }
        if ok { model.form = nil }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(form.id).memoryHeading()
            Group {
                switch form {
                case .add, .fix:
                    TextField("写一句话", text: $input, axis: .vertical).lineLimit(3...8)
                default:
                    TextField("项目名", text: $input)
                }
            }
            .textFieldStyle(.plain).memoryFont(16).focused($focused)
            .padding(14).background(Theme.wash, in: RoundedRectangle(cornerRadius: 12))
            if let notice = model.notice { Text(verbatim: notice).foregroundStyle(Theme.danger) }
            HStack(spacing: 10) {
                if case .add = form {
                    Picker("项目", selection: $selected) {
                        ForEach(model.feed?.projects ?? []) { project in
                            Text(verbatim: project.name).tag(project.key)
                        }
                    }.labelsHidden().pickerStyle(.menu).accessibilityLabel("项目")
                }
                Spacer(minLength: 0)
                Button("取消") { model.form = nil }.keyboardShortcut(.cancelAction)
                Button("保存") { Task { await save() } }
                    .keyboardShortcut(.defaultAction).buttonStyle(.borderedProminent)
                    .tint(Theme.ink).foregroundStyle(Theme.onInk)
                    .disabled(text.isEmpty || model.writing)
            }
        }
        .padding(22).disabled(model.writing).interactiveDismissDisabled(model.writing)
        .onAppear { model.notice = nil; focused = true }
        .privacySensitive()
        #if os(macOS)
        .frame(width: 460)
        #else
        .presentationDetents([.medium, .large])
        #endif
    }
}
