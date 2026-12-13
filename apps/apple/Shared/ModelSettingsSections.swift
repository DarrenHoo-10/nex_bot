import SwiftUI
import NexClientKit

private enum ModelSettingsTab: String, CaseIterable {
    case general = "常用模型"
    case providers = "供应商"
    case retrieval = "记忆检索"
}

struct ModelSettingsSections<Providers: View>: View {
    let workspace: WorkspaceStore
    var active = true
    @ViewBuilder let providers: (Bool) -> Providers
    @State private var selection: ModelSettingsTab?

    private var connections: [ModelConnection] { workspace.state?.connections ?? [] }
    private var providerScope: String {
        "\(workspace.state?.config?.providerID ?? "")|\(workspace.state?.config?.endpoint ?? "")"
    }
    private var initial: ModelSettingsTab { connections.contains(where: \.usable) ? .general : .providers }
    private var tab: ModelSettingsTab { selection ?? initial }

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Picker("模型设置", selection: Binding(get: { tab }, set: { selection = $0 })) {
                ForEach(ModelSettingsTab.allCases, id: \.self) { item in Text(item.rawValue).tag(item) }
            }
            .pickerStyle(.segmented).labelsHidden()
            VStack(alignment: .leading, spacing: 0) {
                if tab == .general { general }
                // Keep provider and retrieval drafts alive when switching sections.
                providers(active && tab == .providers).modelPaneVisible(tab == .providers)
                #if os(macOS)
                MBCard { RetrievalSection(workspace: workspace, active: active && tab == .retrieval) }
                    .modelPaneVisible(tab == .retrieval)
                #else
                RetrievalSection(workspace: workspace, active: active && tab == .retrieval)
                    .modelPaneVisible(tab == .retrieval)
                #endif
            }
        }
        .onChange(of: active, initial: true) { _, shown in
            if shown { selection = initial }
        }
    }

    private var general: some View {
        VStack(alignment: .leading, spacing: 16) {
            defaultModel
            #if os(macOS)
            MBCard(padding: 18) { MemorySettingsSection(workspace: workspace, active: active) }
            MBCard(padding: 18) {
                VStack(alignment: .leading, spacing: 16) {
                    TranslationModelSection(workspace: workspace, active: active)
                    Divider()
                    SummaryModelSection(workspace: workspace, active: active)
                    Divider()
                    ImageModelSection(workspace: workspace, active: active).id(providerScope)
                }
            }
            #else
            MemorySettingsSection(workspace: workspace, active: active).padding(14).cardStyle()
            TranslationModelSection(workspace: workspace, active: active)
            SummaryModelSection(workspace: workspace, active: active)
            ImageModelSection(workspace: workspace).id(providerScope)
            #endif
        }
    }

    private var defaultModel: some View {
        let provider = connections.first(where: \.isDefault)
        let id = provider?.defaultModel ?? workspace.state?.config?.defaultModel ?? ""
        return Button { selection = .providers } label: {
            HStack(spacing: 12) {
                Image(systemName: "cpu").font(.title3).foregroundStyle(Theme.brand)
                VStack(alignment: .leading, spacing: 4) {
                    Text(provider.map { "默认模型 · \($0.name)" } ?? "默认模型")
                        .font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
                    Text(id.isEmpty ? "未配置" : provider?.displayName(id) ?? id)
                        .font(.subheadline.weight(.semibold)).lineLimit(1).truncationMode(.middle)
                }
                Spacer(minLength: 4)
                HStack(spacing: 4) {
                    Text(connections.isEmpty ? "添加供应商" : "管理供应商")
                    Image(systemName: "chevron.right").font(.caption)
                }
                .font(.caption.weight(.medium)).foregroundStyle(Theme.brand).fixedSize(horizontal: true, vertical: false)
            }
            .padding(16).frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.border))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

private extension View {
    func modelPaneVisible(_ visible: Bool) -> some View {
        frame(height: visible ? nil : 0, alignment: .top)
            .clipped().opacity(visible ? 1 : 0)
            .disabled(!visible).allowsHitTesting(visible).accessibilityHidden(!visible)
    }
}
