import SwiftUI
import NexClientKit

struct LibraryFontSetting: View {
    @AppStorage("nexbot.library.font") private var font = 16

    private var fontSelection: Binding<Int> {
        Binding(
            get: { [15, 16, 18].contains(font) ? font : 16 },
            set: { font = $0 }
        )
    }

    var body: some View {
        HStack(spacing: 12) {
            Text("知识库字号").font(.subheadline).fixedSize()
            Spacer(minLength: 12)
            Picker("知识库字号", selection: fontSelection) {
                Text("小").tag(15)
                Text("标准").tag(16)
                Text("大").tag(18)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .frame(maxWidth: 180)
        }
    }
}

struct LibraryCompositionSetting: View {
    let workspace: WorkspaceStore
    let active: Bool

    @State private var shelfState: ShelfState = .loading
    @State private var saving = false
    @State private var error = ""
    @State private var generation = 0

    private enum ShelfState: Equatable {
        case loading
        case unavailable
        case loaded(Bool)
    }

    private var scope: String {
        "\(active)|\(ObjectIdentifier(workspace))|\(workspace.connection == .connected)|\(workspace.workspaceGeneration)|\(workspace.currentSessionID ?? "")|\(workspace.state?.sync.coreId ?? "")|\(workspace.state?.sync.bootId ?? "")|\(workspace.state?.sync.privacyEpoch ?? 0)"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if shelfState != .unavailable {
                Toggle("后台整理章节", isOn: Binding(
                    get: {
                        if case .loaded(let enabled) = shelfState { return enabled }
                        return false
                    },
                    set: saveComposition
                ))
                .font(.subheadline).toggleStyle(.switch).tint(Theme.brand)
                .disabled(shelfState == .loading || saving)
            }
            if !error.isEmpty { Text(error).font(.caption).foregroundStyle(Theme.danger) }
        }
        .task(id: scope) {
            generation += 1
            shelfState = .loading
            saving = false
            error = ""
            guard active, workspace.connection == .connected else { return }
            let mine = generation
            do {
                let shelf = try await workspace.memoryShelf()
                guard !Task.isCancelled, generation == mine else { return }
                shelfState = .loaded(shelf.composeEnabled)
            } catch {
                guard !Task.isCancelled, generation == mine else { return }
                shelfState = .unavailable
            }
        }
        .onDisappear {
            generation += 1
            shelfState = .loading
            saving = false
            error = ""
        }
    }

    private func saveComposition(_ composeEnabled: Bool) {
        guard active, workspace.connection == .connected, !saving, case .loaded = shelfState else { return }
        let mine = generation
        saving = true
        error = ""
        Task {
            defer { if generation == mine { saving = false } }
            do {
                try await workspace.setLibraryComposition(enabled: composeEnabled)
                guard !Task.isCancelled, generation == mine else { return }
                shelfState = .loaded(composeEnabled)
            } catch {
                guard !Task.isCancelled, generation == mine else { return }
                let msg = CoreError.wrap(error).message
                self.error = msg.isEmpty ? "设置保存失败" : msg
            }
        }
    }
}

/// Keep the two native API key forms out of the layout until explicitly opened.
struct RetrievalSection: View {
    let workspace: WorkspaceStore
    let active: Bool
    @State private var view: RetrievalView?
    @State private var error = ""
    @State private var generation = 0

    private var scope: String {
        "\(active)|\(ObjectIdentifier(workspace))|\(workspace.connection == .connected)|\(workspace.workspaceGeneration)|\(workspace.currentSessionID ?? "")|\(workspace.state?.sync.coreId ?? "")|\(workspace.state?.sync.bootId ?? "")|\(workspace.state?.sync.privacyEpoch ?? 0)"
    }

    var body: some View {
        let mine = generation
        VStack(alignment: .leading, spacing: 16) {
            if !error.isEmpty { Text(error).font(.caption).foregroundStyle(Theme.danger).textSelection(.enabled) }
            if let view {
                ForEach(RetrievalKind.allCases, id: \.self) { kind in
                    RetrievalSettingsRow(workspace: workspace, kind: kind, item: view.item(kind)) { updated in
                        if active && generation == mine { self.view = updated }
                    }
                    .id("\(mine)|\(kind.rawValue)")
                }
            }
        }
        .task(id: scope) {
            generation += 1
            view = nil
            error = ""
            guard active, workspace.connection == .connected else { return }
            let current = generation
            do {
                let result = try await workspace.retrievalSettings()
                guard !Task.isCancelled, generation == current else { return }
                view = result
                error = ""
            } catch {
                guard !Task.isCancelled, generation == current else { return }
                self.error = CoreError.wrap(error).message
            }
        }
        .onDisappear {
            generation += 1
            view = nil
            error = ""
        }
    }
}

private struct RetrievalSettingsRow: View {
    let workspace: WorkspaceStore
    let kind: RetrievalKind
    let item: RetrievalItem
    let onSaved: (RetrievalView) -> Void
    @State private var editing = false
    @State private var saved = false
    @State private var pending = false

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                VStack(alignment: .leading, spacing: 4) {
                    Text(kind.title).font(.subheadline)
                    Text(item.statusText).font(.caption).foregroundStyle(Theme.muted)
                        .accessibilityIdentifier("\(kind.rawValue)-status")
                }
                Spacer()
                if saved { Text("已保存").font(.caption).foregroundStyle(Theme.done) }
                Button(editing ? "取消" : item.custom == nil ? "自定义" : "修改") {
                    saved = false
                    editing.toggle()
                }
                .buttonStyle(.plain).foregroundStyle(Theme.brand).fixedSize().disabled(pending)
            }
            if editing {
                RetrievalModelForm(workspace: workspace, kind: kind, item: item, pending: $pending) { updated in
                    onSaved(updated)
                    editing = false
                    saved = true
                }
            } else if let custom = item.custom {
                summary(custom)
            }
        }
    }

    private func summary(_ custom: RetrievalCustom) -> some View {
        VStack(spacing: 6) {
            value("地址", custom.baseURL)
            value("模型", custom.model)
            if kind == .embedding {
                value("维度", custom.dimensions.map(String.init) ?? "自动")
            } else {
                value("格式", (custom.format ?? .cohere).title)
            }
            value("API Key", custom.hasKey ? "••••••••" : "未设置")
        }
        .font(.caption).foregroundStyle(Theme.muted)
    }

    private func value(_ title: String, _ text: String) -> some View {
        HStack {
            Text(title).fixedSize()
            Spacer(minLength: 12)
            Text(verbatim: text.isEmpty ? "—" : text).lineLimit(1).truncationMode(.middle)
        }
    }
}
