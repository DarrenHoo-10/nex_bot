import SwiftUI
import NexClientKit

/// Both settings pages change the same versioned record. The inactive page does not poll or save.
struct MemorySettingsSection: View {
    let workspace: WorkspaceStore
    var active = true
    var onConfigure: (() -> Void)?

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
        "\(active)|\(workspace.state?.sync.coreId ?? "")|\(provider?.id ?? "")|\(config?.providerID ?? "")|\(config?.endpoint ?? "")"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            if let onConfigure {
                Toggle(isOn: Binding(get: { summary?.enabled ?? false }, set: { save(enabled: $0) })) {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("开启长期记忆").font(.subheadline.weight(.semibold))
                        Text("开启后会增加 Token 消耗。").font(.caption).foregroundStyle(Theme.muted)
                    }
                }
                .toggleStyle(.switch).tint(Theme.brand).disabled(summary == nil || saving)
                .accessibilityIdentifier("memory-switch")
                Divider()
                ViewThatFits(in: .horizontal) {
                    HStack { usage.fixedSize(); Spacer(minLength: 12); configureButton(onConfigure).fixedSize() }
                    VStack(alignment: .leading, spacing: 8) { usage; configureButton(onConfigure) }
                }
            } else {
                HStack {
                    Label("记忆与压缩", systemImage: "brain").font(.subheadline.weight(.semibold))
                    Spacer()
                    Text(saving ? "保存中…" : summary == nil && error.isEmpty ? "读取中…" : "")
                        .font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
                }
                Toggle(isOn: Binding(get: { summary?.enabled ?? false }, set: { save(enabled: $0) })) {
                    Text("开启长期记忆").font(.subheadline)
                }
                .toggleStyle(.switch).tint(Theme.brand).disabled(summary == nil || saving)
                .accessibilityIdentifier("memory-switch")
                if summary?.enabled == true {
                    #if os(macOS)
                    HStack(alignment: .top, spacing: 16) { fields }
                    #else
                    fields
                    #endif
                }
            }
            if !error.isEmpty { Text(error).font(.caption).foregroundStyle(Theme.danger).textSelection(.enabled) }
        }
        .task(id: scope) {
            generation += 1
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

    private var usage: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("总 Token").font(.caption).foregroundStyle(Theme.muted)
            Text(summary?.totalLabel ?? "—").font(.title2.weight(.semibold)).monospacedDigit()
                .accessibilityIdentifier("memory-total")
        }
    }

    private func configureButton(_ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 4) { Text("配置记忆模型"); Image(systemName: "chevron.right").font(.caption) }
                .font(.subheadline).foregroundStyle(Theme.brand).frame(minHeight: 40)
        }
        .buttonStyle(.plain)
    }

    @ViewBuilder private var fields: some View {
        if let summary, !summary.organizers.isEmpty {
            ToneSelectField(label: "整理 Bot",
                            selection: Binding(get: { summary.organizerBotId ?? "" }, set: { save(organizerBotId: $0) }),
                            options: [ToneSelectOption(value: "", title: "不使用")] + summary.organizers.map { ToneSelectOption(value: $0.id, title: $0.name) },
                            disabled: saving, identifier: "memory-organizer")
        }
        modelField(backup: false)
        modelField(backup: true)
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
