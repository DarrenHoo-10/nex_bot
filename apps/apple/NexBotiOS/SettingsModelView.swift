import SwiftUI
import Observation
import NexClientKit

/// Unsaved 模型 form. Held by SettingsView so switching categories keeps the edits.
@MainActor @Observable
final class ModelForm {
    static let openAIDefault = "https://api.openai.com/v1"
    static let anthropicDefault = "https://api.anthropic.com"

    var provider: String { didSet { saved = false; resetModels(); clearEnteredKey(); resetLimits() } }
    var model: String { didSet { saved = false; if model != oldValue { resetLimits() } } }
    var endpoint: String { didSet { saved = false; resetModels(); clearEnteredKey(); resetLimits() } }
    var apiKey = "" { didSet { saved = false; if apiKey != oldValue { resetModels() } } }
    /// Fetched catalog (never saved by itself).
    var models: [String] = []
    var hasMore = false
    var loadingModels = false
    var modelNotice: String?
    var modelError: String?
    /// Type the ID by hand even though a catalog is loaded.
    var manual = false
    var showKey = false
    var saving = false
    var saved = false
    var errorText: String?

    // 模型参数: the limits of the current provider + endpoint + model. Blank text = automatic.
    var limits: ModelLimitInfo?
    var contextText = "" { didSet { if contextText != oldValue { saved = false } } }
    var outputText = "" { didSet { if outputText != oldValue { saved = false } } }
    var budgetText = "" { didSet { if budgetText != oldValue { saved = false } } }
    var contextEdited = false
    var outputEdited = false
    var budgetEdited = false
    var limitsLoading = false
    var limitsError: String?
    /// Scope the loaded `limits` belong to.
    var limitsScope: String?
    var scopeKey: String { "\(provider)\n\(endpoint.trimmingCharacters(in: .whitespaces))\n\(model.trimmingCharacters(in: .whitespaces))" }

    /// A different model: show that model's saved overrides, never the previous model's edits.
    func resetLimits() {
        limits = nil; limitsScope = nil; limitsError = nil; limitsLoading = false
        contextText = ""; outputText = ""; budgetText = ""; contextEdited = false; outputEdited = false; budgetEdited = false
    }

    /// Applies an answer for `scope`; ignored when the form moved on. Fields the user edited are kept.
    func apply(_ info: ModelLimitInfo, scope: String) {
        guard scope == scopeKey else { return }
        limits = info; limitsScope = scope
        if !contextEdited { contextText = info.manual.contextWindow.map(String.init) ?? "" }
        if !outputEdited { outputText = info.manual.maxOutputTokens.map(String.init) ?? "" }
        if !budgetEdited { budgetText = info.manual.contextBudget.map(String.init) ?? "" }
    }

    init(config: ModelConfig?) {
        provider = config?.providerID == "anthropic" ? "anthropic" : "openai"
        model = config?.defaultModel ?? ""
        endpoint = config?.endpoint.isEmpty == false ? config!.endpoint : Self.openAIDefault
    }

    /// Switching the protocol swaps the endpoint only while it is one of the two defaults.
    func changeProvider(to next: String) {
        guard next != provider else { return }
        let swap = endpoint == Self.openAIDefault || endpoint == Self.anthropicDefault
        provider = next
        if swap { endpoint = next == "anthropic" ? Self.anthropicDefault : Self.openAIDefault }
    }

    /// A key typed for one service is never sent to another.
    func clearEnteredKey() { if !apiKey.isEmpty { apiKey = "" }; showKey = false }
    func resetModels() { models = []; hasMore = false; modelNotice = nil; modelError = nil; manual = false }
}

/// Settings 模型 category content (embedded in SettingsView's scroll view).
/// Settings 模型 (web `ProviderSettings`): the providers ("供应商"), then one provider's name, base URL, API format, key,
/// 启用 and models. `form` is kept for callers; the provider screens hold their own drafts.
struct SettingsModelView: View {
    let workspace: WorkspaceStore
    @Bindable var form: ModelForm
    @State private var selected: String?
    @State private var autoPickID: String?

    private var connections: [ModelConnection] { workspace.state?.connections ?? [] }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            PageHeading(title: "模型")
            ModelSettingsSections(workspace: workspace) { _ in
                VStack(alignment: .leading, spacing: 16) { providerSettings }
            }
        }
    }

    @ViewBuilder private var providerSettings: some View {
        if let selected {
            Button { self.selected = nil } label: { Label("供应商", systemImage: "chevron.left").font(.subheadline) }
                .buttonStyle(.plain).foregroundStyle(Theme.muted)
            if selected == "new" {
                ProviderFormIOS(workspace: workspace, connection: nil, onDone: { self.selected = $0; self.autoPickID = $0 }).padding(14).cardStyle().id("form-new")
            } else if let connection = connections.first(where: { $0.id == selected }) {
                ProviderFormIOS(workspace: workspace, connection: connection, onDone: { self.selected = $0; self.autoPickID = $0 }).padding(14).cardStyle().id("form-\(connection.id)")
                if connection.configured { ProviderModelsIOS(workspace: workspace, connection: connection, autoPickDefault: autoPickID == connection.id, onAutoPicked: { autoPickID = nil }).padding(14).cardStyle().id("models-\(connection.id)") }
            } else {
                Text("这个供应商已删除").foregroundStyle(Theme.muted)
            }
        } else {
            VStack(spacing: 0) {
                ForEach(Array(connections.enumerated()), id: \.element.id) { index, connection in
                    if index > 0 { Divider().overlay(Theme.hairline) }
                    Button { selected = connection.id } label: {
                        HStack(spacing: 10) {
                            Image(systemName: "shippingbox").foregroundStyle(Theme.muted)
                            Text(connection.name).foregroundStyle(Theme.foreground).lineLimit(1)
                            if connection.isDefault { StatusChip(text: "默认", tone: .neutral) }
                            Spacer()
                            Circle().fill(connection.usable ? Theme.success : Theme.offline.opacity(0.5)).frame(width: 8, height: 8)
                            Image(systemName: "chevron.right").font(.caption).foregroundStyle(Theme.muted)
                        }
                        .padding(.horizontal, 14).frame(minHeight: 50).contentShape(Rectangle())
                    }
                    .iosTonePress(.row).accessibilityLabel(connection.name)
                }
                if !connections.isEmpty { Divider().overlay(Theme.hairline) }
                Button { selected = "new" } label: {
                    Label("添加供应商", systemImage: "plus").font(.subheadline).frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.horizontal, 14).frame(minHeight: 50).contentShape(Rectangle())
                }
                .iosTonePress(.row).foregroundStyle(Theme.brandInk)
            }
            .cardStyle()
        }
    }
}

private struct ProviderFieldNoteIOS: Equatable {
    let text: String
    let isError: Bool
}

/// Name, API format, base URL and key; for a saved provider also 启用, 设为默认 and 删除.
/// A provider with a saved key folds its connection to a summary until 修改;
/// pasted keys/addresses move to the right field, and errors show under the field.
private struct ProviderFormIOS: View {
    let workspace: WorkspaceStore
    let connection: ModelConnection?
    let onDone: (String) -> Void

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
    @State private var notes: [ProviderCredentialField: ProviderFieldNoteIOS] = [:]
    @State private var programmatic: [ProviderCredentialField: String] = [:]
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @FocusState private var focusedField: ProviderCredentialField?

    init(workspace: WorkspaceStore, connection: ModelConnection?, onDone: @escaping (String) -> Void) {
        self.workspace = workspace
        self.connection = connection
        self.onDone = onDone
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
        VStack(alignment: .leading, spacing: 16) {
            HStack(spacing: 10) {
                Text(connection?.name ?? "添加供应商").font(.headline).lineLimit(1)
                Spacer()
                if let connection {
                    Toggle("启用供应商", isOn: Binding(get: { connection.enabled }, set: { value in run { try await workspace.updateConnection(connection, enabled: value) } }))
                        .labelsHidden().disabled(saving || connection.isDefault)
                    Menu {
                        Button("删除供应商", role: .destructive) { confirmRemove = true }.disabled(connection.isDefault)
                    } label: { Image(systemName: "ellipsis.circle").foregroundStyle(Theme.muted) }
                        .accessibilityLabel("更多操作")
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
                    credentialField(title: "名称", field: .name) {
                        TextField("例如：公司 API", text: $name)
                            .autocorrectionDisabled()
                            .focused($focusedField, equals: .name)
                    }
                    credentialField(title: "Base URL", field: .endpoint) {
                        TextField("https://api.example.com/v1", text: $endpoint)
                            .keyboardType(.URL)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .focused($focusedField, equals: .endpoint)
                    }
                    VStack(alignment: .leading, spacing: 6) {
                        Text("API 格式").font(.footnote.weight(.semibold))
                        Picker("API 格式", selection: Binding(
                            get: { provider },
                            set: { provider = $0; saved = false }
                        )) {
                            Text("OpenAI 兼容").tag("openai")
                            Text("Anthropic").tag("anthropic")
                        }
                        .pickerStyle(.segmented)
                    }
                    credentialField(title: "API Key", field: .apiKey) {
                        HStack(spacing: 8) {
                            Group {
                                let placeholder = canKeepKey ? "留空保留已保存的 Key" : "输入 API Key"
                                if showKey { TextField(placeholder, text: $apiKey) } else { SecureField(placeholder, text: $apiKey) }
                            }
                            .font(.body.monospaced())
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .textContentType(.oneTimeCode)
                            .focused($focusedField, equals: .apiKey)
                            Button { showKey.toggle() } label: { Image(systemName: showKey ? "eye.slash" : "eye").foregroundStyle(Theme.muted) }
                                .buttonStyle(.plain).accessibilityLabel(showKey ? "隐藏 API Key" : "显示 API Key")
                        }
                    }
                    if let error { InlineBanner(text: error) }
                    HStack(spacing: 10) {
                        PrimaryButton(title: saving ? "保存中…" : connection == nil ? "添加" : "保存", busy: saving, brand: true) { save() }
                            .disabled(!changed || saving)
                        if connection?.configured == true {
                            Button("取消", action: cancel)
                                .buttonStyle(PillButtonStyle())
                                .disabled(saving)
                        } else if saved {
                            savedIndicator
                        }
                    }
                }
                .disabled(saving)
                .transition(.opacity)
            } else if let error {
                InlineBanner(text: error)
            }
        }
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
                    notes[.endpoint] = ProviderFieldNoteIOS(text: note, isError: false)
                }
            }
        }
        .iosToneConfirmSheet(
            isPresented: $confirmRemove,
            title: "删除供应商「\(connection?.name ?? "")」？",
            message: "它的 API Key 会被清除，正在用它的助手会改用默认供应商。",
            confirmTitle: "删除",
            destructive: true,
            onConfirm: { if let connection { run { try await workspace.removeConnection(connection) } } }
        )
    }

    private func connectionSummary(_ connection: ModelConnection) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Text("连接").font(.subheadline.weight(.semibold))
                Spacer()
                if saved { savedIndicator }
                if folded {
                    Button("修改") {
                        withAnimation(IOSToneMotion.animation(reduceMotion: reduceMotion)) {
                            editing = true
                            saved = false
                        }
                        focusedField = .name
                    }
                    .buttonStyle(PillButtonStyle())
                }
            }
            if folded {
                VStack(alignment: .leading, spacing: 8) {
                    summaryRow("名称", value: connection.name)
                    summaryRow("Base URL", value: connection.endpoint)
                    summaryRow("API 格式", value: CredentialShapes.formatDisplayName(connection.provider))
                    summaryRow("API Key", value: "••••••••", mono: true)
                }
                .padding(.top, 2)
                .transition(.opacity)
            }
        }
    }

    private func summaryRow(_ title: String, value: String, mono: Bool = false) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text(title)
                .font(.footnote)
                .foregroundStyle(Theme.muted)
                .frame(width: 72, alignment: .leading)
            Text(value)
                .font(mono ? .footnote.monospaced() : .footnote)
                .tracking(mono ? 1.2 : 0)
                .foregroundStyle(Theme.foreground)
                .lineLimit(1)
                .truncationMode(.tail)
            Spacer(minLength: 0)
        }
    }

    private var savedIndicator: some View {
        HStack(spacing: 6) {
            IOSToneDoneCheckmark(size: 16)
            Text("已保存")
                .font(.subheadline.weight(.medium))
                .foregroundStyle(Theme.done)
        }
        .fixedSize()
    }

    private func credentialField<Content: View>(
        title: String,
        field: ProviderCredentialField,
        @ViewBuilder content: () -> Content
    ) -> some View {
        let note = notes[field]
        let isError = note?.isError == true
        let shape = RoundedRectangle(cornerRadius: 10, style: .continuous)
        return VStack(alignment: .leading, spacing: 6) {
            Text(title).font(.footnote.weight(.semibold))
            content()
                .padding(.horizontal, 12).padding(.vertical, 11)
                .background(Theme.inset, in: shape)
                .overlay(shape.strokeBorder(isError ? Theme.danger.opacity(0.75) : Theme.hairline, lineWidth: isError ? 1 : 0.5))
            if let note {
                Text(note.text)
                    .font(.caption)
                    .foregroundStyle(note.isError ? Theme.danger : Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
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
                notes[.apiKey] = ProviderFieldNoteIOS(text: "这是 API Key，已移到这里", isError: false)
                focusedField = .apiKey
                return
            }
            if kind == .endpoint {
                let tidied = applyTidyEndpoint(new)
                saved = false
                if let tidied {
                    notes[.endpoint] = ProviderFieldNoteIOS(text: tidied, isError: false)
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
            notes[.endpoint] = ProviderFieldNoteIOS(text: message, isError: false)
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
        withAnimation(IOSToneMotion.animation(reduceMotion: reduceMotion)) {
            editing = false
        }
    }

    private func run(_ body: @escaping () async throws -> Void) {
        saving = true; error = nil; saved = false
        Task { defer { saving = false }; do { try await body() } catch { self.error = coreMessage(error) } }
    }

    private var canKeepKey: Bool {
        guard let connection, connection.configured else { return false }
        return CredentialShapes.sameEndpoint(connection.endpoint, endpoint, provider: provider)
    }

    private func save() {
        guard !saving else { return }
        let tidy = CredentialShapes.tidyEndpoint(endpoint, provider: provider)
        var found: [ProviderCredentialField: ProviderFieldNoteIOS] = [:]
        let pairs: [(ProviderCredentialField, String)] = [
            (.name, name),
            (.endpoint, tidy.endpoint),
            (.apiKey, apiKey)
        ]
        for (field, value) in pairs {
            if let problem = CredentialShapes.providerProblem(field, value, keySaved: canKeepKey) {
                found[field] = ProviderFieldNoteIOS(text: problem, isError: true)
            }
        }
        let firstError = [ProviderCredentialField.name, .endpoint, .apiKey].first { found[$0] != nil }
        if let firstError {
            notes = found
            focusedField = firstError
            return
        }
        notes = tidy.note.map { [.endpoint: ProviderFieldNoteIOS(text: $0, isError: false)] } ?? [:]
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
                withAnimation(IOSToneMotion.animation(reduceMotion: reduceMotion)) {
                    editing = false
                }
                if connection == nil || connection?.configured != true { onDone(id) }
            } catch {
                let text = coreMessage(error)
                if let field = CredentialShapes.providerErrorField(text) {
                    notes = [field: ProviderFieldNoteIOS(text: text, isError: true)]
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
private struct ProviderModelsIOS: View {
    let workspace: WorkspaceStore
    let connection: ModelConnection
    var autoPickDefault = false
    var onAutoPicked: () -> Void = {}
    @State private var fetched: [String] = []
    @State private var fetchedNames: [String: String] = [:]
    @State private var loading = false
    @State private var error = ""
    @State private var notice = ""
    @State private var custom = ""
    @State private var query = ""
    @State private var editing: String?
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
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("模型列表").font(.subheadline.weight(.semibold))
                Spacer()
                Button(loading ? "获取中…" : "获取模型") { Task { await load() } }.buttonStyle(PillButtonStyle()).disabled(loading)
            }
            HStack(spacing: 8) {
                TextField("手动添加模型 ID", text: $custom).textInputAutocapitalization(.never).autocorrectionDisabled().submitLabel(.done).onSubmit(addCustom)
                    .padding(.horizontal, 12).padding(.vertical, 9).iosToneInset(radius: IOSToneRadius.md)
                Button("添加", action: addCustom).buttonStyle(PillButtonStyle()).disabled(custom.trimmingCharacters(in: .whitespaces).isEmpty)
            }
            if !error.isEmpty { InlineBanner(text: error) }
            if let failure = autosave?.error, !failure.isEmpty { InlineBanner(text: failure) }
            if !notice.isEmpty { Text(notice).font(.caption).foregroundStyle(Theme.muted) }
            if all.count > 12 || !query.isEmpty {
                TextField("搜索模型", text: $query).textInputAutocapitalization(.never).autocorrectionDisabled()
                    .padding(.horizontal, 12).padding(.vertical, 9).iosToneInset(radius: IOSToneRadius.md)
            }
            HStack {
                Text("\(all.count) 个模型 · 已启用 \(enabled.count)\(autosave?.busy == true ? " · 保存中…" : "")").font(.caption.monospacedDigit()).foregroundStyle(Theme.muted)
                Spacer()
                Button("全选") { bulk(true) }.font(.caption).disabled(rows.isEmpty || rows.allSatisfy(enabled.contains))
                Button("全不选") { bulk(false) }.font(.caption).disabled(!rows.contains(where: enabled.contains))
            }
            VStack(spacing: 0) {
                ForEach(Array(rows.enumerated()), id: \.element) { index, model in
                    if index > 0 { Divider() }
                    row(model)
                }
                if rows.isEmpty { Text(loading ? "正在获取模型…" : "没有模型，可点「获取模型」或手动添加").font(.footnote).foregroundStyle(Theme.muted).padding(12) }
            }
        }
        .onAppear {
            guard autosave == nil else { return }
            let id = connection.id
            autosave = ModelSelectionAutosave(initial: stored) { [workspace] models, version in try await workspace.saveModelVisibility(connectionID: id, models: models, version: version) }
        }
        .onChange(of: stored) { autosave?.sync(stored) }
        .task { if !loaded { loaded = true; await load() } }
        .sheet(item: Binding(get: { editing.map(EditingModel.init) }, set: { editing = $0?.id })) { item in
            ModelOptionsSheetIOS(workspace: workspace, connection: connection, model: item.id)
                .presentationDetents([.medium, .large])
                .presentationCornerRadius(IOSToneRadius.xl)
        }
    }

    private struct EditingModel: Identifiable { let id: String }

    @ViewBuilder private func row(_ model: String) -> some View {
        let options = connection.options[model], isDefault = model == connection.defaultModel
        let name = displayName(model)
        HStack(spacing: 8) {
            VStack(alignment: .leading, spacing: 3) {
                ScrollView(.horizontal) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text(name).font(.callout.weight(.medium)).foregroundStyle(enabled.contains(model) ? Theme.foreground : Theme.muted)
                        if name != model { Text(model).font(.caption2.monospaced()).foregroundStyle(Theme.muted) }
                    }
                    .fixedSize()
                }
                .scrollIndicators(.hidden)
                let tags = [isDefault ? "默认" : nil, options?.imageInput != false ? "视觉" : nil].compactMap { $0 }
                if !tags.isEmpty { Text(tags.joined(separator: " · ")).font(.caption2).foregroundStyle(Theme.muted) }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            Menu {
                if !isDefault {
                    Button("设为默认模型") {
                        error = ""
                        Task {
                            do { try await workspace.updateConnection(connection, defaultModel: model) }
                            catch { self.error = (error as? CoreError)?.message ?? error.localizedDescription }
                        }
                    }
                }
                Button("编辑") { editing = model }
            } label: { Image(systemName: "ellipsis").foregroundStyle(Theme.muted).frame(width: 30, height: 30).hitSlop() }
                .accessibilityLabel("\(model) 的操作")
            Toggle("启用 \(model)", isOn: Binding(get: { enabled.contains(model) }, set: { _ in autosave?.toggle(model, all: all) })).tint(Theme.brand).labelsHidden().fixedSize()
        }
        .padding(.vertical, 6)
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
            fetched = result.models
            fetchedNames = result.names
            notice = result.hasMore ? "服务仍有未返回的模型，可手动添加。" : ""
            if autoPickDefault {
                onAutoPicked()
                if connection.defaultModel.isEmpty && connection.enabled {
                    let allowed = connection.models.map(Set.init)
                    if let first = result.models.first(where: { !$0.isEmpty && (allowed?.contains($0) ?? true) }) ?? result.models.first(where: { !$0.isEmpty }) {
                        try? await workspace.updateConnection(connection, defaultModel: first)
                    }
                }
            }
        }
        catch { self.error = (error as? CoreError)?.message ?? error.localizedDescription }
    }
}

/// One model's settings: context window, output ceiling, image input and the reasoning levels it offers.
private struct ModelOptionsSheetIOS: View {
    let workspace: WorkspaceStore
    let connection: ModelConnection
    let model: String
    @Environment(\.dismiss) private var dismiss
    @State private var info: ModelLimitInfo?
    @State private var context = ""
    @State private var output = ""
    @State private var imageInput = true
    @State private var saving = false
    @State private var error = ""

    var body: some View {
        NavigationStack {
            Form {
                Section("上下文") {
                    TextField(info.map { "上下文窗口（自动 · \($0.automatic.contextWindow.formatted())）" } ?? "上下文窗口（自动）", text: $context).keyboardType(.numberPad)
                    TextField(info.map { "最大输出（自动 · \($0.automatic.maxOutputTokens.formatted())）" } ?? "最大输出（自动）", text: $output).keyboardType(.numberPad)
                }
                Section { Toggle("支持图片输入", isOn: $imageInput) }
                if !error.isEmpty { Section { Text(error).foregroundStyle(Theme.danger) } }
            }
            .navigationTitle(model).navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("取消") { dismiss() } }
                ToolbarItem(placement: .confirmationAction) { Button(saving ? "保存中…" : "保存", action: save).disabled(saving) }
            }
        }
        .task {
            let stored = connection.options[model]
            imageInput = stored?.imageInput ?? true
            do {
                let result = try await workspace.modelLimits(provider: connection.provider, endpoint: connection.endpoint, model: model)
                info = result
                context = result.manual.contextWindow.map(String.init) ?? ""; output = result.manual.maxOutputTokens.map(String.init) ?? ""
            } catch {
                self.error = (error as? CoreError)?.message ?? error.localizedDescription
            }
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
                dismiss()
            } catch { self.error = (error as? CoreError)?.message ?? error.localizedDescription }
        }
    }
}
