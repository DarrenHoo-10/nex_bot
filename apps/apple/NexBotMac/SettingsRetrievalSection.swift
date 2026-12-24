import SwiftUI
import NexClientKit

/// 记忆检索 (web `RetrievalSettings.tsx`): the embedding and rerank models of memory retrieval, each saved on its own.
/// Core tests the settings with a real request before it stores them. The API key is write-only: it is never shown or logged.
struct RetrievalModelForm: View {
    let workspace: WorkspaceStore
    let kind: RetrievalKind
    let item: RetrievalItem
    let onSaved: (RetrievalView) -> Void

    @State private var enabled: Bool
    @State private var baseURL: String
    @State private var model: String
    @State private var dimensions: String
    @State private var format: RerankFormat
    @State private var apiKey = ""
    @State private var showKey = false
    @Binding var pending: Bool
    @State private var error = ""

    init(workspace: WorkspaceStore, kind: RetrievalKind, item: RetrievalItem, pending: Binding<Bool>, onSaved: @escaping (RetrievalView) -> Void) {
        self.workspace = workspace; self.kind = kind; self.item = item; self.onSaved = onSaved
        _pending = pending
        _enabled = State(initialValue: item.custom?.enabled ?? true)
        _baseURL = State(initialValue: item.custom?.baseURL ?? "")
        _model = State(initialValue: item.custom?.model ?? "")
        _dimensions = State(initialValue: item.custom?.dimensions.map(String.init) ?? "")
        _format = State(initialValue: item.custom?.format ?? .cohere)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 20) {
                MBInput(label: "地址", text: $baseURL, placeholder: "https://", identifier: "\(kind.rawValue)-baseURL")
                MBInput(label: "模型", text: $model, identifier: "\(kind.rawValue)-model")
                if kind == .embedding {
                    MBInput(label: "维度", text: $dimensions, identifier: "\(kind.rawValue)-dimensions")
                } else {
                    MBSelect(label: "格式", selection: Binding(get: { format.rawValue }, set: { format = RerankFormat(rawValue: $0) ?? .cohere }),
                             options: RerankFormat.allCases.map { ($0.rawValue, $0.title) })
                }
                keyField
                HStack {
                    Text("启用").font(Theme.font(12, weight: .medium))
                    Spacer()
                    Toggle("启用", isOn: $enabled).labelsHidden().toggleStyle(.switch).tint(Theme.brand).controlSize(.small)
                        .accessibilityIdentifier("\(kind.rawValue)-enabled")
                }
            }
            .disabled(pending)
            .padding(.top, 16)
            if !error.isEmpty { Text(error).font(Theme.font(11)).foregroundStyle(Theme.danger).textSelection(.enabled).padding(.top, 12) }
            HStack(spacing: 14) {
                MBButton(title: pending ? "测试并保存中…" : "保存", kind: .brand, busy: pending, action: save)
                if item.custom != nil { MBButton(title: "使用默认", enabled: !pending, action: useDefault) }
            }
            .padding(.top, 18)
        }
        .onChange(of: item.version) { sync() }
    }

    private var keyField: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("API Key").font(Theme.font(12, weight: .medium))
            HStack(spacing: 6) {
                Group {
                    let prompt = Text(item.custom?.hasKey == true ? "留空保留已保存的 Key" : "").foregroundStyle(Theme.muted.opacity(0.7))
                    if showKey { TextField("", text: $apiKey, prompt: prompt) } else { SecureField("", text: $apiKey, prompt: prompt) }
                }
                .textFieldStyle(.plain).font(Theme.font(12)).autocorrectionDisabled()
                .accessibilityLabel("API Key").accessibilityIdentifier("\(kind.rawValue)-apiKey")
                Button { showKey.toggle() } label: {
                    Image(systemName: showKey ? "eye.slash" : "eye").font(.system(size: 13)).foregroundStyle(Theme.muted)
                        .frame(width: 28, height: 28).contentShape(Rectangle())
                }
                .buttonStyle(.plain).help(showKey ? "隐藏 API Key" : "显示 API Key").accessibilityLabel(showKey ? "隐藏 API Key" : "显示 API Key")
            }
            .padding(.leading, 12).padding(.trailing, 6).frame(height: 38)
            .background(Theme.inset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
    }

    /// The form shows what Core stored; a typed key is dropped.
    private func sync() {
        enabled = item.custom?.enabled ?? true
        baseURL = item.custom?.baseURL ?? ""
        model = item.custom?.model ?? ""
        dimensions = item.custom?.dimensions.map(String.init) ?? ""
        format = item.custom?.format ?? .cohere
        apiKey = ""; showKey = false
    }

    private func save() {
        let size: Int?
        do { size = try kind == .embedding ? RetrievalSaveRequest.dimensions(from: dimensions) : nil }
        catch { self.error = mbFallbackMessage(error); return }
        submit(.save(kind: kind, version: item.version, enabled: enabled, baseURL: baseURL, model: model, dimensions: size, format: format, apiKey: apiKey))
    }

    private func useDefault() { submit(.useDefault(kind: kind, version: item.version)) }

    private func submit(_ request: RetrievalSaveRequest) {
        guard !pending else { return }
        pending = true; error = ""
        Task {
            defer { pending = false }
            do {
                let result = try await workspace.saveRetrieval(request)
                apiKey = ""; showKey = false
                onSaved(result)
            } catch { self.error = mbFallbackMessage(error) }
        }
    }
}
