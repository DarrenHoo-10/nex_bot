import SwiftUI
import NexClientKit

private enum ModelSettingsRoute {
    case root
    case providers
    case approval
    case memory
    case images

    var title: String {
        switch self {
        case .root: "模型"
        case .providers: "供应商设置"
        case .approval: "自动审批"
        case .memory: "记忆与压缩"
        case .images: "生图模型"
        }
    }
}

struct ModelSettingsSections<Providers: View>: View {
    let workspace: WorkspaceStore
    var active = true
    @ViewBuilder let providers: (Bool) -> Providers
    @State private var route: ModelSettingsRoute = .root
    @State private var defaultOpen = false
    @State private var savingDefault = false
    @State private var defaultError = ""
    @State private var nextStepLoaded = false
    @State private var nextStepEnabled = false
    @State private var savingNextStep = false
    @State private var nextStepError = ""
    @State private var nextStepRequestSeq = 0

    private var connections: [ModelConnection] { workspace.state?.connections ?? [] }
    private var usable: [ModelConnection] { connections.filter(\.usable) }
    private var imageProviders: [ModelConnection] { usable.filter { $0.provider == "openai" } }
    private var imageTotal: Int { imageProviders.reduce(0) { $0 + ($1.imageModels?.models?.count ?? 0) } }
    private var providerScope: String {
        "\(workspace.state?.config?.providerID ?? "")|\(workspace.state?.config?.endpoint ?? "")"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            if route != .root {
                HStack(spacing: 6) {
                    Button { route = .root } label: {
                        HStack(spacing: 3) {
                            Image(systemName: "chevron.left").font(.caption.weight(.semibold))
                            Text("模型").font(.subheadline)
                        }
                        .foregroundStyle(Theme.muted)
                    }
                    .buttonStyle(.plain)
                    Image(systemName: "chevron.right").font(.system(size: 10)).foregroundStyle(Theme.muted.opacity(0.6))
                    Text(route.title).font(.headline).foregroundStyle(Theme.foreground)
                    Spacer(minLength: 0)
                }
            }
            VStack(alignment: .leading, spacing: 0) {
                if route == .root { root }
                // Keep provider drafts alive when navigating back and forth.
                providers(active && route == .providers).modelPaneVisible(route == .providers)
                if route == .approval { AutoApprovalPage(workspace: workspace, providers: usable) }
                if route == .memory { memoryPage }
                if route == .images { imagesPage }
            }
        }
        .onChange(of: active) { _, shown in
            if !shown { route = .root }
        }
        .onChange(of: workspace.cliNextStepState) { _, settings in
            if let settings {
                if !savingNextStep {
                    nextStepEnabled = settings.enabled
                    nextStepLoaded = true
                }
            } else {
                nextStepEnabled = false
                nextStepLoaded = false
            }
        }
        .task(id: active && route == .root) {
            guard active && route == .root else { return }
            await loadNextStepSettings()
        }
    }

    private var root: some View {
        VStack(alignment: .leading, spacing: 18) {
            groupSection("基础") {
                entryRow(
                    icon: "server.rack",
                    title: "供应商设置",
                    value: connections.isEmpty ? "去添加" : "\(usable.count) 个已启用",
                    accent: connections.isEmpty
                ) { route = .providers }
                Divider().padding(.leading, 52)
                defaultModelRow
                Divider().padding(.leading, 52)
                GlobalDispatchDefaultsSection(workspace: workspace, active: active && route == .root)
                    .padding(.horizontal, 14).padding(.vertical, 10)
                Divider().padding(.leading, 52)
                entryRow(icon: "checkmark.shield", title: "自动审批", value: "") { route = .approval }
            }
            if !defaultError.isEmpty { Text(defaultError).font(.caption).foregroundStyle(Theme.danger) }
            groupSection("记忆与扩展") {
                entryRow(
                    icon: "brain",
                    title: "记忆与压缩",
                    value: usable.isEmpty ? "未配置" : ""
                ) { route = .memory }
                Divider().padding(.leading, 52)
                entryRow(
                    icon: "photo",
                    title: "生图模型",
                    value: imageProviders.isEmpty
                        ? (connections.isEmpty ? "未启用" : "无可用供应商")
                        : (imageTotal > 0 ? "已选 \(imageTotal) 个" : "未启用"),
                    disabled: imageProviders.isEmpty
                ) { route = .images }
                Divider().padding(.leading, 52)
                nextStepRow
            }
            if !nextStepError.isEmpty { Text(nextStepError).font(.caption).foregroundStyle(Theme.danger) }
        }
    }

    private var nextStepRow: some View {
        HStack(spacing: 12) {
            Image(systemName: "sparkles")
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(Theme.muted)
                .frame(width: 28, height: 28)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            Text("下一步指令提示").font(.subheadline.weight(.medium)).foregroundStyle(Theme.foreground)
            Spacer(minLength: 8)
            Toggle("", isOn: Binding(
                get: { nextStepEnabled },
                set: { toggleNextStep($0) }
            ))
            .labelsHidden()
            .toggleStyle(.switch)
            .tint(Theme.brand)
            .disabled(!nextStepLoaded || savingNextStep)
            .accessibilityLabel("下一步指令提示")
        }
        .padding(.horizontal, 14).frame(minHeight: 50)
    }

    private func loadNextStepSettings() async {
        if let cached = workspace.cliNextStepState {
            nextStepEnabled = cached.enabled
            nextStepLoaded = true
        }
        guard !savingNextStep else { return }
        nextStepRequestSeq &+= 1
        let seq = nextStepRequestSeq
        nextStepError = ""
        do {
            let settings = try await workspace.cliNextStepSettings()
            guard !Task.isCancelled, nextStepRequestSeq == seq, !savingNextStep else { return }
            nextStepEnabled = settings.enabled
            nextStepLoaded = true
        } catch is CancellationError {
            return
        } catch {
            guard !Task.isCancelled, nextStepRequestSeq == seq, !savingNextStep else { return }
            nextStepError = (error as? CoreError)?.message ?? error.localizedDescription
        }
    }

    private func toggleNextStep(_ next: Bool) {
        guard !savingNextStep, nextStepLoaded else { return }
        let previous = nextStepEnabled
        nextStepRequestSeq &+= 1
        let seq = nextStepRequestSeq
        nextStepEnabled = next
        savingNextStep = true
        nextStepError = ""
        Task {
            defer { savingNextStep = false }
            do {
                let saved = try await workspace.saveCliNextStepSettings(enabled: next)
                guard nextStepRequestSeq == seq else { return }
                nextStepEnabled = saved.enabled
                nextStepLoaded = true
            } catch {
                guard nextStepRequestSeq == seq else { return }
                nextStepEnabled = previous
                nextStepError = (error as? CoreError)?.message ?? error.localizedDescription
            }
        }
    }

    private var memoryPage: some View {
        VStack(alignment: .leading, spacing: 16) {
            #if os(macOS)
            MBCard(padding: 18) { MemorySettingsSection(workspace: workspace, active: active && route == .memory) }
            MBCard { RetrievalSection(workspace: workspace, active: active && route == .memory) }
            MBCard { LibraryPreferencesSection(workspace: workspace, active: active && route == .memory) }
            #else
            MemorySettingsSection(workspace: workspace, active: active && route == .memory).padding(14).cardStyle()
            RetrievalSection(workspace: workspace, active: active && route == .memory)
            LibraryPreferencesSection(workspace: workspace, active: active && route == .memory).padding(14).cardStyle()
            #endif
        }
    }

    private var imagesPage: some View {
        VStack(alignment: .leading, spacing: 16) {
            #if os(macOS)
            MBCard(padding: 18) { ImageModelSection(workspace: workspace, active: active && route == .images).id(providerScope) }
            #else
            ImageModelSection(workspace: workspace).id(providerScope)
            #endif
        }
    }

    private func groupSection<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title).font(.caption.weight(.medium)).foregroundStyle(Theme.muted).padding(.horizontal, 4)
            VStack(spacing: 0) { content() }
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border))
        }
    }

    private func entryRow(icon: String, title: String, value: String, accent: Bool = false, disabled: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 12) {
                Image(systemName: icon)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 28, height: 28)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                Text(title).font(.subheadline.weight(.medium)).foregroundStyle(Theme.foreground)
                Spacer(minLength: 8)
                if !value.isEmpty {
                    Text(value).font(.caption).foregroundStyle(accent ? Theme.brand : Theme.muted).lineLimit(1)
                }
                Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold)).foregroundStyle(Theme.muted.opacity(0.6))
            }
            .padding(.horizontal, 14).frame(minHeight: 50).contentShape(Rectangle())
        }
        .buttonStyle(.plain).disabled(disabled).opacity(disabled ? 0.5 : 1)
    }

    private var defaultModelRow: some View {
        let selected = connections.first(where: \.isDefault)
        return VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 12) {
                Image(systemName: "cpu")
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .frame(width: 28, height: 28)
                    .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                Text("默认模型").font(.subheadline.weight(.medium)).foregroundStyle(Theme.foreground)
                Spacer(minLength: 0)
            }
            SettingsModelField(workspace: workspace, label: "选择默认供应商与模型", providers: usable,
                               selectedID: selected?.id, value: selected?.defaultModel ?? "", disabled: savingDefault || usable.isEmpty,
                               isOpen: $defaultOpen) { provider, model in
                guard !savingDefault, !model.isEmpty else { return }
                savingDefault = true
                defaultError = ""
                Task {
                    defer { savingDefault = false }
                    do {
                        try await workspace.setDefaultConnection(id: provider.id, model: model, version: provider.version)
                    } catch {
                        defaultError = (error as? CoreError)?.message ?? error.localizedDescription
                    }
                }
            }
            .padding(.leading, 40)
        }
        .padding(.horizontal, 14).padding(.vertical, 10)
    }
}

private struct AutoApprovalPage: View {
    let workspace: WorkspaceStore
    let providers: [ModelConnection]
    @State private var config: AutoApprovalSettings?
    @State private var draft = ""
    @State private var modelOpen = false
    @State private var saving = false
    @State private var reload = 0
    @State private var errorText = ""
    @State private var showHistory = false
    @State private var history: [AutoApprovalRecord]?
    @State private var historyError = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            if let config {
                Toggle("自动审批", isOn: Binding(get: { config.enabled }, set: { enabled in
                    save(config, enabled: enabled, selection: config.selection, rules: enabled ? draft : nil)
                }))
                .toggleStyle(.switch).tint(Theme.brand)
                .disabled(saving || (!config.enabled && (!config.available || draft.utf16.count > 16_000)))
                Divider()
                VStack(alignment: .leading, spacing: 6) {
                    Text("审批模型").font(.subheadline.weight(.medium))
                    SettingsModelField(workspace: workspace, label: "选择审批模型", providers: providers,
                                       selectedID: config.selection?.connectionId, value: config.selection?.model ?? "",
                                       emptyLabel: "跟随默认模型", allowCustom: false, disabled: saving, isOpen: $modelOpen) { provider, model in
                        let selection = model.isEmpty ? nil : CliTranslationSelection(connectionId: provider.id, model: model)
                        guard selection != config.selection else { return }
                        save(config, enabled: config.enabled, selection: selection)
                    }
                    if !config.available { Text("审批模型不可用").font(.caption).foregroundStyle(Theme.danger) }
                }
                Divider()
                rulesEditor(config)
                Divider()
                historySection
            } else if errorText.isEmpty { ProgressView() }
            if !errorText.isEmpty {
                Text(errorText).font(.caption).foregroundStyle(Theme.danger)
                Button("重新加载") { reload += 1 }
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .task(id: reload) {
            errorText = ""
            config = nil
            do {
                let loaded = try await workspace.client.autoApprovalSettings()
                guard !Task.isCancelled else { return }
                config = loaded
                draft = loaded.rules
            } catch {
                guard !Task.isCancelled else { return }
                errorText = (error as? CoreError)?.message ?? error.localizedDescription
            }
        }
    }

    private func rulesEditor(_ settings: AutoApprovalSettings) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("审批规则").font(.subheadline.weight(.medium))
                Spacer()
                Text("\(draft.utf16.count) / 16000").font(.caption).foregroundStyle(Theme.muted)
            }
            TextEditor(text: $draft)
                .font(.body).scrollContentBackground(.hidden).autocorrectionDisabled()
                .padding(8).frame(minHeight: 224)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .accessibilityLabel("审批规则")
            ViewThatFits(in: .horizontal) {
                HStack { ruleActions(settings) }
                VStack(alignment: .trailing) { ruleActions(settings) }
            }
        }.disabled(saving)
    }

    @ViewBuilder private func ruleActions(_ settings: AutoApprovalSettings) -> some View {
        Button("恢复默认") { draft = settings.defaultScript }.disabled(draft == settings.defaultScript)
        if draft != settings.rules { Button("撤销修改") { draft = settings.rules } }
        Button("保存规则") { save(settings, enabled: settings.enabled, selection: settings.selection, rules: draft) }
            .buttonStyle(.borderedProminent).disabled(draft == settings.rules || draft.utf16.count > 16_000)
    }

    private var historySection: some View {
        DisclosureGroup("审批记录", isExpanded: $showHistory) {
            if let history {
                if history.isEmpty { Text("暂无记录").foregroundStyle(Theme.muted) }
                ForEach(history) { row in
                    DisclosureGroup {
                        VStack(alignment: .leading, spacing: 6) {
                            Text(Date(timeIntervalSince1970: Double(row.createdAt) / 1000), format: .dateTime.month().day().hour().minute().second())
                            Text(row.summary).textSelection(.enabled)
                            Text(row.reason)
                            Text("\(row.model) · v\(row.version) · \(row.elapsedMs) ms").foregroundStyle(Theme.muted)
                        }.font(.caption).frame(maxWidth: .infinity, alignment: .leading)
                    } label: {
                        HStack {
                            Text("\(row.source) · \(row.tool)").lineLimit(1)
                            Spacer()
                            Text(row.decision == "allow" ? "自动允许" : row.decision == "deny" ? "自动拒绝" : "转人工")
                                .font(.caption).foregroundStyle(Theme.muted)
                        }
                    }.padding(.vertical, 6)
                }
            } else if !historyError.isEmpty { Text(historyError).foregroundStyle(Theme.danger) }
            else { ProgressView() }
        }
        .task(id: showHistory) {
            guard showHistory else { return }
            history = nil
            historyError = ""
            do {
                let rows = try await workspace.client.autoApprovalHistory()
                if !Task.isCancelled { history = rows }
            } catch {
                if !Task.isCancelled { historyError = (error as? CoreError)?.message ?? error.localizedDescription }
            }
        }
    }

    private func save(_ settings: AutoApprovalSettings, enabled: Bool, selection: CliTranslationSelection?, rules: String? = nil) {
        guard !saving else { return }
        saving = true
        errorText = ""
        Task {
            defer { saving = false }
            do {
                let saved = try await workspace.client.saveAutoApproval(enabled: enabled, selection: selection, script: rules ?? settings.script, version: settings.version)
                config = saved
                if rules != nil { draft = saved.rules }
            } catch {
                errorText = (error as? CoreError)?.message ?? error.localizedDescription
            }
        }
    }
}

/// Browsing a different provider never changes the saved pair until a model is picked.
struct SettingsModelField: View {
    let workspace: WorkspaceStore
    let label: String
    var title: String? = nil
    let providers: [ModelConnection]
    let selectedID: String?
    let value: String
    var emptyLabel: String? = nil
    var allowCustom = true
    var disabled = false
    var identifier: String? = nil
    var showProvider = true
    @Binding var isOpen: Bool
    let onChange: (ModelConnection, String) -> Void
    @State private var browsing: String?

    private var provider: ModelConnection? {
        providers.first { $0.id == browsing } ?? providers.first { $0.id == selectedID }
            ?? providers.first(where: \.isDefault) ?? providers.first
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let provider {
                if showProvider {
                    HStack {
                        if let title { Text(title).font(.caption.weight(.semibold)) }
                        Spacer(minLength: 4)
                        if providers.count > 1 {
                            ToneSelectField(
                                label: "切换供应商，当前：" + provider.name,
                                selection: Binding(get: { provider.id }, set: { id in
                                    browsing = id
                                    isOpen = true
                                }),
                                options: providers.map { ToneSelectOption(value: $0.id, title: $0.name) },
                                showsLabel: false, disabled: disabled, compact: true
                            )
                        } else {
                            Text(provider.name).font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
                        }
                    }
                }
                // nil means browsing another provider; an empty string selects the workspace default.
                let visible = emptyLabel == nil || value.isEmpty || provider.models?.contains(value) != false
                let selectedModel: String? = (provider.id == selectedID || selectedID == nil) && visible ? value : nil
                let source = ModelSource(cacheKey: "\(ModelCatalogCache.key(workspace, provider: provider.provider, endpoint: provider.endpoint, secret: ""))|\(provider.id)",
                                         fetch: { try await workspace.listModels(connectionID: provider.id) })
                #if os(macOS)
                ModelPickerField(label: label, value: selectedModel, emptyLabel: emptyLabel,
                                 models: provider.models, source: source, disabled: disabled, identifier: identifier,
                                 debugPrefix: identifier == "memory-fallback-model" ? "mf" : "mp", allowCustom: allowCustom && emptyLabel != nil && provider.models == nil,
                                 names: provider.names, isOpen: $isOpen) { onChange(provider, $0) }
                    .id(provider.id)
                #else
                ModelPickerField(label: label, value: selectedModel, emptyLabel: emptyLabel,
                                 models: provider.models, source: source, disabled: disabled, allowCustom: allowCustom && emptyLabel != nil && provider.models == nil,
                                 names: provider.names, isOpen: $isOpen) { onChange(provider, $0) }
                    .id(provider.id)
                #endif
            } else {
                Text("请先连接模型").font(.caption).foregroundStyle(Theme.muted)
            }
        }
        .onChange(of: isOpen) { _, open in if !open { browsing = nil } }
    }
}

struct ProviderDefaultModel: View {
    let workspace: WorkspaceStore
    let connection: ModelConnection
    let saving: Bool
    let onDefault: () -> Void
    let onModel: (String) -> Void
    @State private var open = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("默认模型").font(.subheadline.weight(.semibold))
                Spacer()
                if connection.isDefault {
                    Text("默认供应商").font(.caption).foregroundStyle(Theme.brand)
                } else {
                    Button("设为默认供应商", action: onDefault)
                        .disabled(saving || !connection.enabled || connection.defaultModel.isEmpty)
                }
            }
            SettingsModelField(workspace: workspace, label: "选择此供应商的默认模型", providers: [connection],
                               selectedID: connection.id, value: connection.defaultModel, disabled: saving || !connection.enabled,
                               showProvider: false, isOpen: $open) { _, model in if !model.isEmpty { onModel(model) } }
        }
    }
}

private extension View {
    func modelPaneVisible(_ visible: Bool) -> some View {
        frame(height: visible ? nil : 0, alignment: .top)
            .clipped().opacity(visible ? 1 : 0)
            .disabled(!visible).allowsHitTesting(visible).accessibilityHidden(!visible)
    }
}
