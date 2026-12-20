import SwiftUI
import NexClientKit

struct ChatModelMenu: View {
    let workspace: WorkspaceStore
    let botID: String
    let close: () -> Void
    var onError: (String) -> Void = { _ in }
    var composer = false

    @State private var viewedID = ""
    @State private var picking = false
    @State private var catalogs: [String: [String]] = [:]
    @State private var loadingCatalog = false
    @State private var loadError = ""
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var state: WorkspaceState? { workspace.state }
    private var choice: AgentModelChoice? { workspace.agentModelChoice(botID) }
    private var usable: [ModelConnection] { (state?.connections ?? []).filter(\.usable) }
    private var current: ModelConnection? { usable.first { $0.id == choice?.connectionID } ?? usable.first(where: \.isDefault) ?? usable.first }
    private var viewed: ModelConnection? { usable.first { $0.id == viewedID } ?? current }
    private var chosenModel: String {
        if let model = choice?.model, !model.isEmpty { return model }
        return current?.defaultModel ?? ""
    }
    private var offered: [ReasoningLevel] { chosenModel.isEmpty ? [] : ReasoningLevel.defaults }
    private var resolved: String { ReasoningLevel.chatLevel(choice?.reasoning).rawValue }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if usable.isEmpty {
                Text("还没有可用的供应商，请在设置 → 模型中添加。").font(Theme.font(12)).foregroundStyle(Theme.muted).padding(12)
            } else if picking {
                providerButton(title: "供应商", back: true) {
                    withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) { picking = false }
                }
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(usable) { connection in
                        Button {
                            viewedID = connection.id
                            withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) { picking = false }
                        } label: {
                            HStack(spacing: 8) {
                                Text(connection.name).font(Theme.font(12.5)).lineLimit(1)
                                tag(connection.formatTag)
                                Spacer()
                                if connection.id == current?.id { Image(systemName: "checkmark").font(.system(size: 11)).foregroundStyle(Theme.brand) }
                            }
                            .padding(.horizontal, 10).frame(height: 34).frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
                        }
                        .buttonStyle(TonePressStyle(.row))
                        .toneGlideItem(id: connection.id)
                        .accessibilityLabel(connection.name)
                    }
                }
                .padding(.horizontal, 6).padding(.top, 4)
                .toneGlideContainer(fill: Theme.wash, cornerRadius: 8)
            } else {
                providerButton(title: viewed?.name ?? "", tag: viewed?.formatTag, chevron: usable.count > 1) {
                    if usable.count > 1 {
                        withAnimation(ToneAnimation.standard(reduceMotion: reduceMotion)) { picking = true }
                    }
                }
                Text("模型").font(Theme.font(11)).foregroundStyle(Theme.muted).padding(.horizontal, 12).padding(.top, 8).padding(.bottom, 2)
                if !offered.isEmpty && viewed?.id == current?.id { effort }
                ModelListView(models: models, value: viewed?.id == current?.id ? chosenModel : "", emptyLabel: nil, allowCustom: false, debugPrefix: "cm",
                              names: viewed?.names ?? [:], options: viewed?.options ?? [:], onSelect: { pick($0) }, onEscape: close)
                if loadingCatalog {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text("正在获取模型…").font(Theme.font(11)).foregroundStyle(Theme.muted)
                    }
                    .padding(.horizontal, 12).padding(.vertical, 6)
                }
                if !loadError.isEmpty { Text(loadError).font(Theme.font(11)).foregroundStyle(Theme.danger).padding(.horizontal, 12).padding(.vertical, 6) }
            }
        }
        .frame(width: 320).padding(.vertical, 4)
        .accessibilityElement(children: .contain).accessibilityLabel("模型")
        .onAppear { viewedID = current?.id ?? "" }
        .task(id: viewed?.id) { await loadCatalog() }
    }

    /// The viewed provider's enabled models; a provider showing every model lists them from the service.
    private var models: [String] {
        guard let viewed else { return [] }
        var seen = Set<String>()
        let listed = viewed.models ?? catalogs[viewed.id] ?? []
        return (listed + [viewed.defaultModel] + (viewed.id == current?.id ? [chosenModel] : [])).filter { !$0.isEmpty && seen.insert($0).inserted }
    }

    private var effort: some View {
        ChatEffortChoices(levels: offered.map(\.rawValue), selection: resolved,
                          label: ReasoningLevel.label, tint: Theme.brand, choose: commitLevel)
            .padding(.horizontal, 12).padding(.vertical, 6)
    }

    private func providerButton(title: String, tag text: String? = nil, chevron: Bool = false, back: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 8) {
                if back { Image(systemName: "chevron.left").font(.system(size: 11)) }
                Text(title).font(Theme.font(12.5, weight: .semibold)).lineLimit(1)
                if let text { tag(text) }
                Spacer()
                if chevron { Image(systemName: "chevron.right").font(.system(size: 11)).foregroundStyle(Theme.muted) }
            }
            .padding(.horizontal, 10).frame(height: 34)
            .background(Theme.wash, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .contentShape(Rectangle())
        }
        .buttonStyle(TonePressStyle(.row)).padding(.horizontal, 6).padding(.top, 2)
        .accessibilityLabel(back ? "返回" : "切换供应商，当前：\(title)")
    }

    private func tag(_ text: String) -> some View {
        Text(text).font(Theme.font(9.5)).foregroundStyle(Theme.muted).padding(.horizontal, 5).padding(.vertical, 1).background(Theme.wash, in: RoundedRectangle(cornerRadius: 4))
    }

    private func loadCatalog() async {
        guard let viewed, viewed.models == nil, catalogs[viewed.id] == nil else { return }
        loadingCatalog = true
        loadError = ""
        defer { loadingCatalog = false }
        do { catalogs[viewed.id] = try await workspace.listModels(connectionID: viewed.id).models }
        catch { loadError = mbFallbackMessage(error) }
    }

    private func pick(_ model: String) {
        guard let viewed else { return }
        if !composer { close() }
        if viewed.id == current?.id && model == chosenModel { return }
        workspace.chooseAgentModel(botID, .init(connectionID: viewed.id, model: model,
                                                 reasoning: viewed.id == current?.id ? choice?.reasoning : nil), onError: onError)
    }

    private func commitLevel(_ next: String) {
        guard let current, next != resolved else { return }
        workspace.chooseAgentModel(botID, .init(connectionID: current.id, model: choice?.model ?? "", reasoning: next), onError: onError)
    }
}
