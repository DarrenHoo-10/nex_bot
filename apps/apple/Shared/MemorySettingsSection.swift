import SwiftUI
import NexClientKit

/// Collection and advanced model choices share one versioned record.
struct MemorySettingsSection: View {
    let workspace: WorkspaceStore
    var active = true
    @State private var confirmingDisable = false
    @State private var advanced = false
    #if os(macOS)
    @Environment(UIState.self) private var ui
    #endif

    @State private var summary: MemorySummary?
    @State private var saving = false
    @State private var error = ""
    @State private var pickerOpen = false
    @State private var fallbackPickerOpen = false
    @State private var generation = 0

    private var config: ModelConfig? { workspace.state?.config }
    private var provider: ModelConnection? { workspace.state?.connections.first(where: \.isDefault) }
    private var defaultModel: String {
        let id = provider?.defaultModel ?? config?.defaultModel ?? ""
        return id.isEmpty ? "未配置" : provider?.displayName(id) ?? id
    }
    private var scope: String {
        "\(active)|\(workspace.workspaceGeneration)|\(workspace.currentSessionID ?? "")|\(workspace.state?.sync.coreId ?? "")|\(provider?.id ?? "")|\(config?.providerID ?? "")|\(config?.endpoint ?? "")"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            collection.librarySettingsCard()
            KnowledgeReminderSettings(workspace: workspace, active: active)
                #if os(macOS)
                .id(ui.settingsTick)
                #endif
            DisclosureGroup("高级", isExpanded: $advanced) {
                advancedSettings.padding(.top, 14)
            }
            .font(.subheadline.weight(.medium)).tint(Theme.brand)
            .librarySettingsCard()
        }
        .privacySensitive()
        .alert("关闭自动收集？", isPresented: $confirmingDisable) {
            Button("取消", role: .cancel) {}
            Button("关闭", role: .destructive) { save(enabled: false) }
        } message: {
            Text("已记下的内容会保留，但助手不再使用。")
        }
        .task(id: scope) {
            generation += 1
            confirmingDisable = false
            summary = nil
            error = ""
            pickerOpen = false
            fallbackPickerOpen = false
            guard active else { return }
            let mine = generation
            while !Task.isCancelled, generation == mine {
                await poll(mine)
                try? await Task.sleep(for: .seconds(5))
            }
        }
        #if DEBUG && os(macOS)
        .task { MBDebug.start() }
        .onReceive(NotificationCenter.default.publisher(for: .mbDebug)) { note in
            guard let cmd = note.mbCommand, cmd.prefix == "mm" else { return }
            debugAction(cmd.verb, cmd.arg)
        }
        #elseif DEBUG && os(iOS)
        .onDebugUI { cmd, arg in
            if cmd.hasPrefix("mm-") { debugAction(String(cmd.dropFirst(3)), arg) }
        }
        #endif
    }

    private var collection: some View {
        VStack(alignment: .leading, spacing: 16) {
            Toggle(isOn: Binding(
                get: { summary?.enabled ?? false },
                set: { enabled in
                    if enabled { save(enabled: true) }
                    else { confirmingDisable = true }
                }
            )) {
                HStack(spacing: 12) {
                    FeltLibraryMark(size: 44).accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 4) {
                        Text("自动收集").font(.subheadline.weight(.semibold))
                        Text("从 Bot 对话和编程会话里记下重要内容")
                            .font(.caption).foregroundStyle(Theme.muted).fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            .toggleStyle(.switch).tint(Theme.brand).disabled(summary == nil || saving)
            .accessibilityIdentifier("memory-switch")
            if let summary, summary.enabled {
                if active, let scope = LibraryScope(workspace) {
                    RecentMemories(workspace: workspace, scope: scope)
                        .id(scope)
                }
                modelField(backup: false)
                HStack {
                    Text("已用 Token")
                    Spacer()
                    Text(summary.totalLabel).monospacedDigit().accessibilityIdentifier("memory-total")
                }
                .font(.subheadline)
            }
            if !error.isEmpty { Text(error).font(.caption).foregroundStyle(Theme.danger).textSelection(.enabled) }
        }
    }

    private var advancedSettings: some View {
        VStack(alignment: .leading, spacing: 18) {
            if summary?.enabled == true {
                organizer
                modelField(backup: true)
                LibraryCompositionSetting(workspace: workspace, active: active && advanced)
            }
            RetrievalSection(workspace: workspace, active: active && advanced)
            CoreMemorySection(workspace: workspace, active: active && advanced)
        }
    }

    @ViewBuilder private var organizer: some View {
        if let summary, !summary.organizers.isEmpty {
            ToneSelectField(label: "整理 Bot",
                            selection: Binding(get: { summary.organizerBotId ?? "" }, set: { save(organizerBotId: $0) }),
                            options: [ToneSelectOption(value: "", title: "不使用")] + summary.organizers.map { ToneSelectOption(value: $0.id, title: $0.name) },
                            disabled: saving, identifier: "memory-organizer")
        }
    }

    private func modelField(backup: Bool) -> some View {
        let title = backup ? "备用模型" : "记忆模型"
        let value = (backup ? summary?.fallbackModel : summary?.model) ?? ""
        let selectedID = (backup ? summary?.fallbackConnectionId : summary?.modelConnectionId) ?? provider?.id
        let providers = (workspace.state?.connections ?? []).filter(\.usable)
        let selected = providers.first { $0.id == selectedID }
        let unavailable = !value.isEmpty && (selected == nil || selected?.models?.contains(value) == false)
        let disabled = summary == nil || saving
        let empty = backup ? "不使用" : "默认模型 · \(defaultModel)"
        return VStack(alignment: .leading, spacing: 6) {
            if providers.isEmpty { Text(title).font(.caption.weight(.semibold)) }
            SettingsModelField(workspace: workspace, label: "选择" + title, title: title, providers: providers,
                               selectedID: selectedID, value: unavailable ? "" : value, emptyLabel: empty, disabled: disabled,
                               identifier: backup ? "memory-fallback-model" : "memory-model",
                               isOpen: backup ? $fallbackPickerOpen : $pickerOpen) { connection, model in
                let id = model.isEmpty ? nil : connection.id
                if backup { save(fallbackModel: model, fallbackConnectionId: id) }
                else { save(model: model, modelConnectionId: id) }
            }
            if unavailable {
                Text("所选模型不可用 · " + value).font(.caption).foregroundStyle(Theme.danger)
                Button(backup ? "不使用备用模型" : "恢复默认记忆模型") {
                    if backup { save(fallbackModel: "") } else { save(model: "") }
                }.disabled(disabled)
            }
        }
    }

    private func message(_ error: Error) -> String {
        #if os(macOS)
        mbFallbackMessage(error)
        #else
        coreMessage(error)
        #endif
    }

    private func poll(_ mine: Int) async {
        guard !saving else { return }
        do {
            let value = try await workspace.memorySummary()
            guard !Task.isCancelled, generation == mine, !saving else { return }
            if summary == nil || value.version >= (summary?.version ?? 0) { summary = value }
            error = ""
        } catch {
            if !Task.isCancelled, generation == mine, !saving { self.error = message(error) }
        }
    }

    private func save(enabled: Bool? = nil, model: String? = nil, modelConnectionId: String? = nil,
                      fallbackModel: String? = nil, fallbackConnectionId: String? = nil, organizerBotId: String? = nil) {
        guard active, let current = summary, !saving else { return }
        let mine = generation
        saving = true
        error = ""
        Task {
            defer { saving = false }
            do {
                let value = try await workspace.saveMemorySettings(enabled: enabled ?? current.enabled, model: model,
                                                                  modelConnectionId: modelConnectionId, fallbackModel: fallbackModel,
                                                                  fallbackConnectionId: fallbackConnectionId, organizerBotId: organizerBotId,
                                                                  version: current.version)
                if generation == mine { summary = value }
            } catch {
                guard generation == mine else { return }
                self.error = message(error)
                if let value = try? await workspace.memorySummary(), generation == mine { summary = value }
            }
        }
    }

    #if DEBUG
    private func debugAction(_ command: String, _ arg: String) {
        guard active else { return }
        switch command {
        case "on": save(enabled: true)
        case "off": save(enabled: false)
        case "toggle": save(enabled: !(summary?.enabled ?? false))
        case "open": pickerOpen = true
        case "close": pickerOpen = false
        case "pick": save(model: arg == "-" ? "" : arg)
        case "fallback": save(fallbackModel: arg == "-" ? "" : arg)
        case "state":
            let info = "memory enabled=\(summary?.enabled.description ?? "nil") model=\(summary?.model ?? "nil") fallback=\(summary?.fallbackModel ?? "nil") version=\(summary?.version ?? -1) total=\(summary?.totalLabel ?? "nil") error=\(error)"
            #if os(macOS)
            mbLog(info)
            #else
            mbLogUI(info)
            #endif
        default: break
        }
    }
    #endif
}

extension View {
    @ViewBuilder func librarySettingsCard() -> some View {
        #if os(macOS)
        self.padding(18).frame(maxWidth: .infinity, alignment: .leading)
            .modifier(CardSurface(shape: RoundedRectangle(cornerRadius: ToneRadius.lg, style: .continuous), stroke: .clear))
        #else
        self.padding(14).frame(maxWidth: .infinity, alignment: .leading).cardStyle(stroke: .clear)
        #endif
    }
}

private struct RecentMemories: View {
    let workspace: WorkspaceStore
    let scope: LibraryScope
    @Environment(\.scenePhase) private var scenePhase
    @State private var collected: CollectedMemories?
    @State private var destination: Destination?
    @State private var reload = 0
    @State private var error = ""

    private struct Destination: Identifiable {
        let id = UUID()
        let itemID: String?
        let model: LibraryModel
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if !error.isEmpty {
                HStack {
                    Text(error).font(.caption).foregroundStyle(Theme.danger)
                    Button("重试") { reload += 1 }
                }
            }
            if scenePhase != .background, let total = collected?.total, let items = collected?.items {
                if total == 0 {
                    Text("还没有内容，聊过之后会出现在这里").font(.caption).foregroundStyle(Theme.muted)
                } else {
                    recent(items, total: total)
                }
            }
        }
        .task(id: "\(reload)|\(workspace.sync?.privacyEpoch ?? 0)|\(scenePhase == .background)") {
            collected = nil
            error = ""
            guard scenePhase != .background else { return }
            do {
                let response = try await workspace.collectedMemories()
                guard !Task.isCancelled, scope == LibraryScope(workspace) else { return }
                collected = response
            } catch {
                guard !Task.isCancelled, scope == LibraryScope(workspace) else { return }
                let failure = CoreError.wrap(error)
                if failure.status != 404 { self.error = failure.message }
            }
        }
        .sheet(item: $destination, onDismiss: { reload += 1 }) { target in
            RecentMemoriesSheet(workspace: workspace, itemID: target.itemID, initialModel: target.model) {
                destination = nil
            }
        }
    }

    private func recent(_ items: [CollectedMemories.Item], total: Int) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("最近记下").font(.subheadline.weight(.medium))
                Spacer(minLength: 8)
                Button("全部 \(total) 条") { open(nil) }
                    .font(.subheadline).foregroundStyle(Theme.brand).frame(minHeight: 44)
            }
            ForEach(Array(items.prefix(3).enumerated()), id: \.offset) { _, item in
                if let id = item.id, let title = item.title {
                    Button { open(id) } label: {
                        HStack {
                            VStack(alignment: .leading, spacing: 3) {
                                Text(verbatim: title).font(.subheadline).lineLimit(1)
                                if let source = item.source {
                                    Text(verbatim: source).font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
                                }
                            }
                            Spacer(minLength: 6)
                            if let date = item.updatedAt {
                                Text(verbatim: Date(timeIntervalSince1970: date / 1000).formatted(date: .numeric, time: .omitted))
                                    .font(.caption).foregroundStyle(Theme.muted).fixedSize()
                            }
                        }
                        .frame(minHeight: 44).contentShape(Rectangle())
                    }
                }
            }
        }
        .buttonStyle(.plain)
    }

    private func open(_ itemID: String?) {
        guard scope == LibraryScope(workspace) else { return }
        let model = LibraryModel(workspace: workspace, scope: scope, editor: LibraryEditing())
        destination = Destination(itemID: itemID, model: model)
    }
}

private struct RecentMemoriesSheet: View {
    let workspace: WorkspaceStore
    let itemID: String?
    let dismiss: () -> Void
    @Environment(\.scenePhase) private var scenePhase
    @State private var model: LibraryModel

    init(workspace: WorkspaceStore, itemID: String?, initialModel: LibraryModel, dismiss: @escaping () -> Void) {
        self.workspace = workspace
        self.itemID = itemID
        self.dismiss = dismiss
        _model = State(initialValue: initialModel)
    }

    private var liveScope: LibraryScope? { LibraryScope(workspace) }

    var body: some View {
        VStack(spacing: 0) {
            HStack {
                Text("全部记忆").font(.headline)
                Spacer()
                Button("完成", action: dismiss).keyboardShortcut(.cancelAction)
            }
            .padding(16)
            Group {
                if scenePhase == .background {
                    Theme.card
                } else if let error = model.failure {
                    LibraryFailure(message: error) { syncModel(force: true) }
                } else if model.current {
                    LibraryBrowser(model: model, pendingOnly: false, initialItemID: itemID)
                        .id(model.scope)
                } else {
                    ProgressView(workspace.connection == .connected ? "正在同步…" : (workspace.notice ?? "正在连接…"))
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .privacySensitive()
        .task(id: liveScope) { syncModel(force: false) }
        .onDisappear { model.stop() }
        #if os(macOS)
        .frame(width: 640, height: 580)
        #endif
    }

    private func syncModel(force: Bool) {
        guard let liveScope else { return }
        if !force, model.scope == liveScope, model.current { return }
        model.stop()
        model = LibraryModel(workspace: workspace, scope: liveScope, editor: LibraryEditing())
    }
}
