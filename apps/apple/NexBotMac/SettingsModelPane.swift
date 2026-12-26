import SwiftUI
import NexClientKit

/// Settings 模型 category (web `ProviderSettings`): providers ("供应商") on the left, the chosen one on the right with
/// its name, base URL, API format, key, 启用 and models. Each model has 启用, image input, limits and reasoning levels.
struct SettingsModelPane: View {
    let workspace: WorkspaceStore
    /// The 模型 category is showing (a provider's model list loads on first show).
    var active = true
    @State private var selected = ""
    @State private var autoPickID: String?

    private var connections: [ModelConnection] { workspace.state?.connections ?? [] }
    private var connection: ModelConnection? { connections.first { $0.id == selected } }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            paneHeader("模型")
            ModelSettingsSections(workspace: workspace, active: active) { visible in
                HStack(alignment: .top, spacing: 0) {
                    providerList.frame(width: 196)
                    Hairline(vertical: true)
                    VStack(alignment: .leading, spacing: 0) {
                        if let connection {
                            ProviderForm(workspace: workspace, connection: connection, onCreated: { selected = $0; autoPickID = $0 }).id("form-\(connection.id)")
                            if connection.configured { ProviderModels(workspace: workspace, connection: connection, active: visible, autoPickDefault: autoPickID == connection.id, onAutoPicked: { autoPickID = nil }).id("models-\(connection.id)") }
                        } else {
                            ProviderForm(workspace: workspace, connection: nil, onCreated: { selected = $0; autoPickID = $0 }).id("form-new")
                        }
                    }
                    .padding(20).frame(maxWidth: .infinity, alignment: .leading)
                }
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border))
            }
        }
        .onAppear { if connection == nil { selected = preferred } }
        .onChange(of: connections.map(\.id)) { if selected != "new" && connection == nil { selected = preferred } }
    }

    private var preferred: String {
        connections.first(where: \.isDefault)?.id ?? connections.first?.id ?? "new"
    }

    private var providerList: some View {
        VStack(alignment: .leading, spacing: 4) {
            ForEach(connections) { item in
                Button { selected = item.id } label: {
                    HStack(spacing: 8) {
                        Image(systemName: "shippingbox").font(.system(size: 12)).foregroundStyle(Theme.muted)
                        Text(item.name).font(Theme.font(12.5, weight: .medium)).lineLimit(1).truncationMode(.tail)
                        if item.isDefault { Text("默认").font(Theme.font(9.5)).foregroundStyle(Theme.brand).padding(.horizontal, 5).padding(.vertical, 1).background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 4)) }
                        Spacer(minLength: 4)
                        Circle().fill(item.usable ? Theme.success : Theme.offline.opacity(0.5)).frame(width: 7, height: 7)
                    }
                    .padding(.horizontal, 10).frame(height: 36)
                    .background(selected == item.id ? Theme.background : Color.clear, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(selected == item.id ? Theme.border : Color.clear))
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain).accessibilityLabel(item.name).accessibilityAddTraits(selected == item.id ? .isSelected : [])
            }
            Button { selected = "new" } label: {
                HStack(spacing: 6) { Image(systemName: "plus").font(.system(size: 11)); Text("添加供应商").font(Theme.font(12)) }
                    .foregroundStyle(Theme.muted).frame(maxWidth: .infinity).frame(height: 34)
                    .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.border, style: StrokeStyle(lineWidth: 1, dash: [4, 3])))
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain).padding(.top, 6)
            Spacer(minLength: 0)
        }
        .padding(10).frame(maxHeight: .infinity, alignment: .top)
        .background(Theme.wash)
    }
}

private struct ProviderFieldNote: Equatable {
    let text: String
    let isError: Bool
}

/// Name, API format, base URL and key; for a saved provider also 启用, 设为默认 and 删除.
/// A provider with a saved key shows its connection folded to a summary until 修改;
/// a value pasted into the wrong field moves to its own, and problems show beside the field.
private struct ProviderForm: View {
    let workspace: WorkspaceStore
    let connection: ModelConnection?
    let onCreated: (String) -> Void

    @State private var name: String
    @State private var provider: String
    @State private var endpoint: String
    @State private var apiKey = ""
    @State private var showKey = false
    @State private var saving = false
    @State private var saved = false
    @State private var error: String?
    @State private var confirmRemove = false
    @State private var editing: Bool
    @State private var notes: [ProviderCredentialField: ProviderFieldNote] = [:]
    @State private var programmatic: [ProviderCredentialField: String] = [:]
    @FocusState private var focusedField: ProviderCredentialField?

    init(workspace: WorkspaceStore, connection: ModelConnection?, onCreated: @escaping (String) -> Void) {
        self.workspace = workspace
        self.connection = connection
        self.onCreated = onCreated
        _name = State(initialValue: connection?.name ?? "")
        _provider = State(initialValue: connection?.provider ?? "openai")
        _endpoint = State(initialValue: connection?.endpoint ?? "")
        _editing = State(initialValue: connection?.configured != true)
    }

    private var folded: Bool { connection?.configured == true && !editing }

    private var changed: Bool {
        guard let connection else { return true }
        return name != connection.name
            || provider != connection.provider
            || Self.trimTrailingSlashes(endpoint) != connection.endpoint
            || !apiKey.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            HStack(spacing: 10) {
                Image(systemName: "shippingbox").font(.system(size: 16))
                Text(connection?.name ?? "添加供应商").font(Theme.font(16, weight: .semibold)).lineLimit(1)
                Spacer()
                if let connection {
                    Toggle("", isOn: Binding(get: { connection.enabled }, set: { value in run { try await workspace.updateConnection(connection, enabled: value) } }))
                        .toggleStyle(.switch).tint(Theme.brand).labelsHidden().controlSize(.small).disabled(saving || connection.isDefault)
                        .help(connection.isDefault ? "默认供应商不能停用" : "启用供应商").accessibilityLabel("启用供应商")
                    Menu {
                        Button("删除供应商", role: .destructive) { confirmRemove = true }.disabled(connection.isDefault)
                    } label: { Image(systemName: "ellipsis").font(.system(size: 13)).foregroundStyle(Theme.muted).frame(width: 28, height: 28) }
                        .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize().accessibilityLabel("更多操作")
                }
            }
            if let connection, connection.configured {
                ProviderDefaultModel(workspace: workspace, connection: connection, saving: saving, onDefault: {
                    run { try await workspace.setDefaultConnection(id: connection.id, version: connection.version) }
                }, onModel: { model in
                    run { try await workspace.updateConnection(connection, defaultModel: model) }
                })
                Divider()
                connectionSummary(connection)
            }
            if !folded {
                VStack(alignment: .leading, spacing: 16) {
                    nameField
                    endpointField
                    MBSelect(label: "API 格式", selection: Binding(
                        get: { provider },
                        set: { provider = $0; saved = false }
                    ), options: [("openai", "OpenAI 兼容 (/chat/completions)"), ("anthropic", "Anthropic Messages (/v1/messages)")])
                    keyField
                    HStack(spacing: 10) {
                        MBButton(title: saving ? "保存中…" : connection == nil ? "添加" : "保存", kind: .brand, busy: saving, enabled: changed, action: save)
                        if connection?.configured == true {
                            MBButton(title: "取消", enabled: !saving, action: cancel)
                        } else if saved {
                            savedIndicator
                        }
                    }
                    if let error { Text(error).font(Theme.font(11)).foregroundStyle(Theme.danger).textSelection(.enabled) }
                }
                .transition(.opacity)
            } else if let error {
                Text(error).font(Theme.font(11)).foregroundStyle(Theme.danger).textSelection(.enabled)
            }
        }
        .disabled(saving)
        .onChange(of: connection?.version) { _, _ in
            guard let connection, !editing else { return }
            syncFromConnection(connection)
        }
        .onChange(of: name) { _, newValue in
            if consumeProgrammatic(.name, value: newValue) { return }
            markEdited(.name)
        }
        .onDisappear { showKey = false }
        .onChange(of: endpoint) { oldValue, newValue in
            if consumeProgrammatic(.endpoint, value: newValue) { return }
            handleEndpointChange(old: oldValue, new: newValue)
        }
        .onChange(of: apiKey) { oldValue, newValue in
            if consumeProgrammatic(.apiKey, value: newValue) { return }
            handleAPIKeyChange(old: oldValue, new: newValue)
        }
        .onChange(of: focusedField) { oldFocus, newFocus in
            if oldFocus == .endpoint && newFocus != .endpoint {
                let note = applyTidyEndpoint(endpoint)
                if let note {
                    notes[.endpoint] = ProviderFieldNote(text: note, isError: false)
                }
            }
        }
        .confirmationDialog("删除供应商「\(connection?.name ?? "")」？", isPresented: $confirmRemove) {
            Button("删除", role: .destructive) { if let connection { run { try await workspace.removeConnection(connection) } } }
        } message: { Text("它的 API Key 会被清除，正在用它的助手会改用默认供应商。") }
    }

    private func connectionSummary(_ connection: ModelConnection) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Text("连接").font(Theme.font(13, weight: .semibold))
                Spacer()
                if saved { savedIndicator }
                if folded {
                    Button("修改") {
                        withAnimation(.easeOut(duration: 0.2)) {
                            editing = true
                            saved = false
                        }
                        focusedField = .name
                    }
                    .buttonStyle(.plain)
                    .font(Theme.font(12, weight: .medium))
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 10).padding(.vertical, 5)
                    .background(Theme.wash, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                }
            }
            if folded {
                VStack(alignment: .leading, spacing: 8) {
                    summaryRow("名称", value: connection.name)
                    summaryRow("Base URL", value: connection.endpoint).help(connection.endpoint)
                    summaryRow("API 格式", value: CredentialShapes.formatDisplayName(connection.provider))
                    summaryRow("API Key", value: "••••••••", mono: true)
                }
                .padding(.top, 2)
                .transition(.opacity)
            }
        }
    }

    private func summaryRow(_ label: String, value: String, mono: Bool = false) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text(label)
                .font(Theme.font(12.5))
                .foregroundStyle(Theme.muted)
                .frame(width: 76, alignment: .leading)
            Text(value)
                .font(mono ? .system(size: 12, design: .monospaced) : Theme.font(12.5))
                .tracking(mono ? 1.2 : 0)
                .foregroundStyle(Theme.foreground)
                .lineLimit(1)
                .truncationMode(.tail)
            Spacer(minLength: 0)
        }
    }

    private var savedIndicator: some View {
        HStack(spacing: 5) {
            Image(systemName: "checkmark").font(.system(size: 11))
            Text("已保存").font(Theme.font(12))
        }
        .foregroundStyle(Theme.muted)
    }

    private var nameField: some View {
        fieldContainer(label: "名称", field: .name) {
            TextField("", text: $name, prompt: Text("例如：公司 API").foregroundStyle(Theme.muted.opacity(0.7)))
                .textFieldStyle(.plain)
                .font(Theme.font(12.5))
                .autocorrectionDisabled()
                .focused($focusedField, equals: .name)
                .onSubmit { save() }
                .accessibilityLabel("名称")
        }
    }

    private var endpointField: some View {
        fieldContainer(label: "Base URL", field: .endpoint) {
            TextField("", text: $endpoint, prompt: Text("https://api.example.com/v1").foregroundStyle(Theme.muted.opacity(0.7)))
                .textFieldStyle(.plain)
                .font(Theme.font(12.5))
                .autocorrectionDisabled()
                .focused($focusedField, equals: .endpoint)
                .onSubmit { save() }
                .accessibilityLabel("Base URL")
        }
    }

    private var keyField: some View {
        let note = notes[.apiKey]
        let isFocused = focusedField == .apiKey
        let isError = note?.isError == true
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
        return VStack(alignment: .leading, spacing: 6) {
            Text("API Key").font(Theme.font(12, weight: .medium))
            HStack(spacing: 6) {
                Group {
                    let prompt = Text(canKeepKey ? "留空保留已保存的 Key" : "输入 API Key").foregroundStyle(Theme.muted.opacity(0.7))
                    if showKey { TextField("", text: $apiKey, prompt: prompt) } else { SecureField("", text: $apiKey, prompt: prompt) }
                }
                .textFieldStyle(.plain)
                .font(.system(size: 12.5, design: .monospaced))
                .autocorrectionDisabled()
                .focused($focusedField, equals: .apiKey)
                .onSubmit { save() }
                .accessibilityLabel("API Key")
                Button { showKey.toggle() } label: {
                    Image(systemName: showKey ? "eye.slash" : "eye").font(.system(size: 13)).foregroundStyle(Theme.muted).frame(width: 28, height: 28).contentShape(Rectangle())
                }
                .buttonStyle(.plain).accessibilityLabel(showKey ? "隐藏 API Key" : "显示 API Key")
            }
            .padding(.leading, 12).padding(.trailing, 6).frame(height: 40)
            .background(Theme.card, in: shape)
            .overlay(shape.strokeBorder(fieldBorder(focused: isFocused, isError: isError), lineWidth: isError ? 1.2 : 1))
            .overlay(shape.stroke(fieldRing(focused: isFocused, isError: isError), lineWidth: 3))
            fieldNoteView(note)
        }
    }

    private func fieldContainer<Content: View>(
        label: String,
        field: ProviderCredentialField,
        @ViewBuilder content: () -> Content
    ) -> some View {
        let note = notes[field]
        let isFocused = focusedField == field
        let isError = note?.isError == true
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
        return VStack(alignment: .leading, spacing: 6) {
            Text(label).font(Theme.font(12, weight: .medium))
            content()
                .padding(.horizontal, 12).frame(height: 40)
                .background(Theme.card, in: shape)
                .overlay(shape.strokeBorder(fieldBorder(focused: isFocused, isError: isError), lineWidth: isError ? 1.2 : 1))
                .overlay(shape.stroke(fieldRing(focused: isFocused, isError: isError), lineWidth: 3))
            fieldNoteView(note)
        }
    }

    @ViewBuilder
    private func fieldNoteView(_ note: ProviderFieldNote?) -> some View {
        if let note {
            Text(note.text)
                .font(Theme.font(11.5))
                .foregroundStyle(note.isError ? Theme.danger : Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private func fieldBorder(focused _: Bool, isError: Bool) -> Color {
        isError ? Theme.danger.opacity(0.75) : Theme.borderStrong
    }

    private func fieldRing(focused _: Bool, isError: Bool) -> Color {
        isError ? Theme.danger.opacity(0.12) : .clear
    }

    private func setFieldProgrammatically(_ field: ProviderCredentialField, to value: String) {
        switch field {
        case .name:
            guard name != value else { return }
            programmatic[.name] = value
            name = value
        case .endpoint:
            guard endpoint != value else { return }
            programmatic[.endpoint] = value
            endpoint = value
        case .apiKey:
            guard apiKey != value else { return }
            programmatic[.apiKey] = value
            apiKey = value
        }
    }

    private func consumeProgrammatic(_ field: ProviderCredentialField, value: String) -> Bool {
        if programmatic[field] == value {
            programmatic.removeValue(forKey: field)
            return true
        }
        programmatic.removeValue(forKey: field)
        return false
    }

    private func syncFromConnection(_ connection: ModelConnection) {
        setFieldProgrammatically(.name, to: connection.name)
        provider = connection.provider
        setFieldProgrammatically(.endpoint, to: connection.endpoint)
    }

    private func markEdited(_ field: ProviderCredentialField) {
        saved = false
        if notes[field] != nil {
            notes.removeValue(forKey: field)
        }
    }

    @discardableResult
    private func applyTidyEndpoint(_ raw: String) -> String? {
        let tidy = CredentialShapes.tidyEndpoint(raw, provider: provider)
        if tidy.endpoint != endpoint {
            setFieldProgrammatically(.endpoint, to: tidy.endpoint)
            saved = false
        }
        if tidy.provider != provider {
            provider = tidy.provider
            saved = false
        }
        return tidy.note
    }

    private func handleEndpointChange(old: String, new: String) {
        if CredentialShapes.providerKind(new) != .apiKey && !old.isEmpty && !CredentialShapes.sameEndpoint(old, new, provider: provider) {
            setFieldProgrammatically(.apiKey, to: "")
            showKey = false
        }
        if CredentialShapes.isPasteLikeChange(old: old, new: new) {
            let kind = CredentialShapes.providerKind(new)
            if kind == .apiKey {
                setFieldProgrammatically(.endpoint, to: old)
                setFieldProgrammatically(.apiKey, to: new.trimmingCharacters(in: .whitespacesAndNewlines))
                saved = false
                notes.removeValue(forKey: .endpoint)
                notes[.apiKey] = ProviderFieldNote(text: "这是 API Key，已移到这里", isError: false)
                focusedField = .apiKey
                return
            }
            if kind == .endpoint {
                let tidied = applyTidyEndpoint(new)
                saved = false
                if let tidied {
                    notes[.endpoint] = ProviderFieldNote(text: tidied, isError: false)
                } else {
                    notes.removeValue(forKey: .endpoint)
                }
                return
            }
        }
        markEdited(.endpoint)
    }

    private func handleAPIKeyChange(old: String, new: String) {
        if CredentialShapes.isPasteLikeChange(old: old, new: new),
           CredentialShapes.providerKind(new) == .endpoint {
            setFieldProgrammatically(.apiKey, to: CredentialShapes.sameEndpoint(endpoint, new, provider: provider) ? old : "")
            showKey = false
            let tidied = applyTidyEndpoint(new)
            saved = false
            let message = ["这是地址，已移到这里", tidied].compactMap { $0 }.joined(separator: "；")
            notes.removeValue(forKey: .apiKey)
            notes[.endpoint] = ProviderFieldNote(text: message, isError: false)
            focusedField = .endpoint
            return
        }
        markEdited(.apiKey)
    }

    private func cancel() {
        guard let connection else { return }
        syncFromConnection(connection)
        setFieldProgrammatically(.apiKey, to: "")
        showKey = false
        notes = [:]
        error = nil
        withAnimation(.easeOut(duration: 0.2)) {
            editing = false
        }
    }

    private func run(_ body: @escaping () async throws -> Void) {
        saving = true; error = nil; saved = false
        Task { defer { saving = false }; do { try await body() } catch { self.error = mbFallbackMessage(error) } }
    }

    private var canKeepKey: Bool {
        guard let connection, connection.configured else { return false }
        return CredentialShapes.sameEndpoint(connection.endpoint, endpoint, provider: provider)
    }

    private func save() {
        guard !saving else { return }
        let tidy = CredentialShapes.tidyEndpoint(endpoint, provider: provider)
        var found: [ProviderCredentialField: ProviderFieldNote] = [:]
        let pairs: [(ProviderCredentialField, String)] = [
            (.name, name),
            (.endpoint, tidy.endpoint),
            (.apiKey, apiKey)
        ]
        for (field, value) in pairs {
            if let problem = CredentialShapes.providerProblem(field, value, keySaved: canKeepKey) {
                found[field] = ProviderFieldNote(text: problem, isError: true)
            }
        }
        let firstError = [ProviderCredentialField.name, .endpoint, .apiKey].first { found[$0] != nil }
        if let firstError {
            notes = found
            focusedField = firstError
            return
        }
        notes = tidy.note.map { [.endpoint: ProviderFieldNote(text: $0, isError: false)] } ?? [:]
        if tidy.endpoint != endpoint { setFieldProgrammatically(.endpoint, to: tidy.endpoint) }
        if tidy.provider != provider { provider = tidy.provider }

        let trimmedName = name.trimmingCharacters(in: .whitespacesAndNewlines)
        let keyToSend = apiKey.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? "" : apiKey
        saving = true; error = nil; saved = false
        Task {
            defer { saving = false }
            do {
                let id = try await workspace.saveConnection(
                    id: connection?.id,
                    version: connection?.version,
                    name: trimmedName,
                    provider: tidy.provider,
                    endpoint: tidy.endpoint,
                    apiKey: keyToSend,
                    enabled: connection?.enabled
                )
                setFieldProgrammatically(.name, to: trimmedName)
                setFieldProgrammatically(.apiKey, to: "")
                showKey = false
                notes = [:]
                saved = true
                withAnimation(.easeOut(duration: 0.2)) {
                    editing = false
                }
                if connection == nil || connection?.configured != true { onCreated(id) }
            } catch {
                let text = mbFallbackMessage(error)
                if let field = CredentialShapes.providerErrorField(text) {
                    notes = [field: ProviderFieldNote(text: text, isError: true)]
                    focusedField = field
                } else {
                    self.error = text
                }
                saved = false
            }
        }
    }

    private static func trimTrailingSlashes(_ value: String) -> String {
        var result = value
        while result.hasSuffix("/") { result.removeLast() }
        return result
    }
}

/// A provider's models: 启用 (全选 / 全不选), 设为默认模型 and each model's settings.
private struct ProviderModels: View {
    let workspace: WorkspaceStore
    let connection: ModelConnection
    var active = true
    var autoPickDefault = false
    var onAutoPicked: () -> Void = {}
    @State private var fetched: [String] = []
    @State private var fetchedNames: [String: String] = [:]
    @State private var loading = false
    @State private var error = ""
    @State private var notice = ""
    @State private var custom = ""
    @State private var query = ""
    @State private var editing = ""
    @State private var autosave: ModelSelectionAutosave?
    @State private var loaded = false

    private var stored: ModelVisibility { ModelVisibility(models: connection.models, version: connection.modelsVersion) }
    private var selection: [String]? { autosave?.selection ?? stored.models }
    private var all: [String] {
        var seen = Set<String>()
        return (fetched + (selection ?? []) + [connection.defaultModel] + Array(connection.options.keys)).filter { !$0.isEmpty && seen.insert($0).inserted }.sorted()
    }
    private var enabled: Set<String> { Set(selection ?? all) }
    private func displayName(_ model: String) -> String {
        fetchedNames[model] ?? connection.displayName(model)
    }
    private var rows: [String] {
        let terms = query.lowercased().split(separator: " ").map(String.init)
        return all.filter { model in terms.allSatisfy { (model + " " + displayName(model)).lowercased().contains($0) } }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Hairline().padding(.vertical, 14)
            HStack {
                Text("模型列表").font(Theme.font(13, weight: .semibold))
                Spacer()
                MBButton(title: loading ? "获取中…" : "获取模型", enabled: !loading) { Task { await load() } }
            }
            HStack(spacing: 8) {
                TextField("", text: $custom, prompt: Text("手动添加模型 ID").foregroundStyle(Theme.muted.opacity(0.7)))
                    .textFieldStyle(.plain).font(Theme.font(12)).padding(.horizontal, 10).frame(height: 32)
                    .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.border))
                    .onSubmit(addCustom).accessibilityLabel("添加模型 ID")
                MBButton(title: "添加模型", enabled: !custom.trimmingCharacters(in: .whitespaces).isEmpty, action: addCustom)
            }
            if !error.isEmpty { Text(error).font(Theme.font(11)).foregroundStyle(Theme.danger).textSelection(.enabled) }
            if let failure = autosave?.error, !failure.isEmpty { Text(failure).font(Theme.font(11)).foregroundStyle(Theme.danger) }
            if !notice.isEmpty { Text(notice).font(Theme.font(10)).foregroundStyle(Theme.muted) }
            HStack(spacing: 10) {
                Text("\(all.count) 个模型 · 已启用 \(enabled.count)\(autosave?.busy == true ? " · 保存中…" : "")").font(Theme.font(11)).foregroundStyle(Theme.muted)
                Spacer()
                if all.count > 12 || !query.isEmpty {
                    TextField("", text: $query, prompt: Text("搜索").foregroundStyle(Theme.muted.opacity(0.7))).textFieldStyle(.roundedBorder).font(Theme.font(11)).frame(width: 120).accessibilityLabel("搜索模型")
                }
                Button("全选") { bulk(true) }.buttonStyle(.plain).font(Theme.font(11.5)).foregroundStyle(Theme.brand).disabled(rows.isEmpty || rows.allSatisfy(enabled.contains))
                Button("全不选") { bulk(false) }.buttonStyle(.plain).font(Theme.font(11.5)).foregroundStyle(Theme.brand).disabled(!rows.contains(where: enabled.contains))
            }
            VStack(spacing: 0) {
                ForEach(Array(rows.enumerated()), id: \.element) { index, model in
                    if index > 0 { Hairline() }
                    row(model)
                }
                if rows.isEmpty { Text(loading ? "正在获取模型…" : "没有模型，可点「获取模型」或手动添加").font(Theme.font(12)).foregroundStyle(Theme.muted).padding(14).frame(maxWidth: .infinity, alignment: .leading) }
            }
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border))
        }
        .onAppear {
            guard autosave == nil else { return }
            let id = connection.id
            autosave = ModelSelectionAutosave(initial: stored) { [workspace] models, version in try await workspace.saveModelVisibility(connectionID: id, models: models, version: version) }
        }
        .onChange(of: stored) { autosave?.sync(stored) }
        .task(id: active) { if active && !loaded { loaded = true; await load() } }
    }

    @ViewBuilder private func row(_ model: String) -> some View {
        let options = connection.options[model], on = enabled.contains(model), isDefault = model == connection.defaultModel
        let name = displayName(model)
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                ScrollView(.horizontal) {
                    VStack(alignment: .leading, spacing: 1) {
                        Text(name).font(Theme.font(12.5, weight: .medium)).foregroundStyle(on ? Theme.foreground : Theme.muted)
                        if name != model { Text(model).font(.system(size: 10, design: .monospaced)).foregroundStyle(Theme.muted) }
                    }
                    .fixedSize()
                }
                .scrollIndicators(.hidden)
                .frame(maxWidth: .infinity, alignment: .leading)
                if isDefault { tag("默认", accent: true) }
                if options?.imageInput != false { tag("视觉") }
                if !isDefault {
                    Button {
                        error = ""
                        Task {
                            do { try await workspace.updateConnection(connection, defaultModel: model) }
                            catch { self.error = mbFallbackMessage(error) }
                        }
                    } label: { Image(systemName: "star").font(.system(size: 12)).foregroundStyle(Theme.muted).frame(width: 26, height: 26) }
                        .buttonStyle(.plain).help("设为默认模型").accessibilityLabel("设为默认模型：\(model)")
                }
                Button { editing = editing == model ? "" : model } label: { Image(systemName: "pencil").font(.system(size: 12)).foregroundStyle(Theme.muted).frame(width: 26, height: 26) }
                    .buttonStyle(.plain).help("编辑").accessibilityLabel("编辑 \(model)")
                Toggle("", isOn: Binding(get: { on }, set: { _ in autosave?.toggle(model, all: all) })).toggleStyle(.switch).tint(Theme.brand).labelsHidden().controlSize(.mini).fixedSize().accessibilityLabel("启用 \(model)")
            }
            .padding(.leading, 12).padding(.trailing, 8).frame(minHeight: 40)
            if editing == model { ModelOptionsEditor(workspace: workspace, connection: connection, model: model) { editing = "" } }
        }
    }

    private func tag(_ text: String, accent: Bool = false) -> some View {
        Text(text).font(Theme.font(9.5)).foregroundStyle(accent ? Theme.brand : Theme.muted).padding(.horizontal, 5).padding(.vertical, 1)
            .background(accent ? Theme.brandSoft : Color.clear, in: RoundedRectangle(cornerRadius: 4))
            .overlay(RoundedRectangle(cornerRadius: 4).strokeBorder(accent ? Color.clear : Theme.border))
    }

    private func bulk(_ checked: Bool) {
        var next = enabled
        for model in rows { if checked { next.insert(model) } else { next.remove(model) } }
        autosave?.set(checked && query.isEmpty ? nil : next.sorted())
    }

    private func addCustom() {
        let id = custom.trimmingCharacters(in: .whitespaces)
        guard !id.isEmpty, id.count <= 200 else { return }
        if !enabled.contains(id) { autosave?.set(Array(Set(selection ?? all).union([id])).sorted()) }
        if connection.defaultModel.isEmpty && connection.enabled {
            Task { try? await workspace.updateConnection(connection, defaultModel: id) }
        }
        custom = ""
    }

    private func load() async {
        guard !loading else { return }
        loading = true; error = ""
        defer { loading = false }
        do {
            let result = try await workspace.listModels(connectionID: connection.id)
            fetched = result.models; fetchedNames = result.names; notice = result.hasMore ? "服务仍有未返回的模型，可手动添加。" : ""
            if autoPickDefault {
                onAutoPicked()
                if connection.defaultModel.isEmpty && connection.enabled {
                    let allowed = connection.models.map(Set.init)
                    if let first = result.models.first(where: { !$0.isEmpty && (allowed?.contains($0) ?? true) }) ?? result.models.first(where: { !$0.isEmpty }) {
                        try? await workspace.updateConnection(connection, defaultModel: first)
                    }
                }
            }
        } catch { self.error = mbFallbackMessage(error) }
    }
}

/// One model's settings: context window, output ceiling, image input and the reasoning levels it offers.
private struct ModelOptionsEditor: View {
    let workspace: WorkspaceStore
    let connection: ModelConnection
    let model: String
    let close: () -> Void
    @State private var info: ModelLimitInfo?
    @State private var context = ""
    @State private var output = ""
    @State private var imageInput = true
    @State private var saving = false
    @State private var error = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 10) {
                limitField("上下文窗口", text: $context, automatic: info?.automatic.contextWindow)
                limitField("最大输出", text: $output, automatic: info?.automatic.maxOutputTokens)
            }
            Toggle("支持图片输入", isOn: $imageInput).toggleStyle(.checkbox).font(Theme.font(12))
            if !error.isEmpty { Text(error).font(Theme.font(11)).foregroundStyle(Theme.danger).textSelection(.enabled) }
            HStack { Spacer(); MBButton(title: "取消", action: close); MBButton(title: saving ? "保存中…" : "保存", kind: .brand, busy: saving, action: save) }
        }
        .padding(12).background(Theme.wash)
        .task {
            let stored = connection.options[model]
            imageInput = stored?.imageInput ?? true
            do {
                let result = try await workspace.modelLimits(provider: connection.provider, endpoint: connection.endpoint, model: model)
                info = result
                context = result.manual.contextWindow.map(String.init) ?? ""; output = result.manual.maxOutputTokens.map(String.init) ?? ""
            } catch {
                self.error = mbFallbackMessage(error)
            }
        }
    }

    private func limitField(_ label: String, text: Binding<String>, automatic: Int?) -> some View {
        VStack(alignment: .leading, spacing: 5) {
            Text(label).font(Theme.font(11)).foregroundStyle(Theme.muted)
            TextField("", text: text, prompt: Text(automatic.map { "自动 · \($0.formatted())" } ?? "自动").foregroundStyle(Theme.muted.opacity(0.7)))
                .textFieldStyle(.plain).font(Theme.font(12)).padding(.horizontal, 10).frame(height: 32)
                .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.border))
                .accessibilityLabel(label)
        }
    }

    private func save() {
        let trimmedContext = context.trimmingCharacters(in: .whitespaces), trimmedOutput = output.trimmingCharacters(in: .whitespaces)
        guard trimmedContext.isEmpty || Int(trimmedContext) != nil, trimmedOutput.isEmpty || Int(trimmedOutput) != nil else { error = "请输入整数"; return }
        saving = true; error = ""
        Task {
            defer { saving = false }
            do {
                try await workspace.saveModelOptions(connectionID: connection.id, model: model, version: connection.options[model]?.version ?? 0, imageInput: imageInput, reasoning: ReasoningLevel.defaults,
                                                     contextWindow: Int(trimmedContext), maxOutputTokens: Int(trimmedOutput))
                close()
            } catch { self.error = mbFallbackMessage(error) }
        }
    }
}
