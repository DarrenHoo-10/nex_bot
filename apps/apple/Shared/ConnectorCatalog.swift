import SwiftUI
import NexClientKit

enum ConnectorCatalogTarget: Hashable {
    case gmail, github, feishu, wecom, mcp(String)
}

private extension EnvironmentValues {
    @Entry var compactConnectorCards = false
}

struct ConnectorCatalogStatus {
    let label: String
    var color = Theme.muted

    static func accounts(_ accounts: [ConnectorView], available: Bool = true) -> Self {
        guard available else { return Self(label: "暂不可用") }
        guard !accounts.isEmpty else { return Self(label: "未连接") }
        let enabled = accounts.filter(\.enabled)
        guard !enabled.isEmpty else { return Self(label: "已停用") }
        let issues = enabled.filter { !$0.hasToken || $0.error != nil }
        if let first = issues.first {
            return Self(label: accounts.count == 1 ? first.statusChip : "\(issues.count) 个账户需处理", color: Theme.danger)
        }
        let connected = enabled.filter(\.isReady).count
        guard connected > 0 else { return Self(label: "等待测试") }
        return connected == enabled.count ? Self(label: "已连接", color: Theme.success) : Self(label: "部分已连接")
    }

    static func feishu(_ state: FeishuState) -> Self {
        guard !state.apps.isEmpty else {
            switch state.job?.stage {
            case "preparing": return Self(label: "正在生成二维码")
            case "qr", "polling": return Self(label: "等待扫码")
            case "error": return Self(label: "连接异常", color: Theme.danger)
            default: return Self(label: "未连接")
            }
        }
        let issues = state.apps.filter { $0.status == "busy" || $0.status == "error" }
        if let first = issues.first {
            return Self(label: state.apps.count == 1 ? first.statusLabel : "\(issues.count) 个异常", color: Theme.danger)
        }
        let enabled = state.apps.filter(\.enabled)
        guard !enabled.isEmpty else { return Self(label: "已停用") }
        let connected = enabled.filter { $0.status == "connected" }.count
        guard connected > 0 else { return Self(label: "未连接") }
        return connected == enabled.count ? Self(label: "已连接", color: Theme.success) : Self(label: "部分已连接")
    }

    static func wecom(_ state: WecomState) -> Self {
        let label = state.statusLabel
        switch label {
        case "已连接": return Self(label: label, color: Theme.success)
        case "连接异常": return Self(label: label, color: Theme.danger)
        default: return Self(label: label)
        }
    }

    var view: some View {
        HStack(spacing: 5) {
            Circle().fill(color).frame(width: 6, height: 6).accessibilityHidden(true)
            Text(label).font(.caption.weight(.medium)).foregroundStyle(Theme.foreground)
        }
    }
}

struct ConnectorCatalogCard: ViewModifier {
    func body(content: Content) -> some View {
        content
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay { RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.borderStrong).allowsHitTesting(false) }
    }
}

struct ConnectorAppLabel<Mark: View>: View {
    let name: String
    let description: String
    let status: ConnectorCatalogStatus?
    let count: String?
    @ViewBuilder let mark: () -> Mark
    @Environment(\.compactConnectorCards) private var compact

    var body: some View {
        VStack(alignment: .leading, spacing: 9) {
            HStack(spacing: 10) {
                mark()
                VStack(alignment: .leading, spacing: 3) {
                    Text(name).font(.headline).foregroundStyle(Theme.foreground)
                    if compact { summary; statusLine }
                }
                Spacer(minLength: 2)
                Image(systemName: "chevron.right").font(.caption2.weight(.semibold)).foregroundStyle(Theme.muted).accessibilityHidden(true)
            }
            if !compact {
                summary
                if status != nil { Divider(); statusLine }
            }
        }
        .multilineTextAlignment(.leading)
        .padding(compact ? 11 : 14).frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
    }

    private var summary: some View {
        Text(description).font(compact ? .caption : .subheadline).foregroundStyle(Theme.muted).lineLimit(2)
    }

    @ViewBuilder private var statusLine: some View {
        if let status {
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) { status.view.fixedSize(); if !compact { Spacer(minLength: 2) }; metadata.fixedSize() }
                VStack(alignment: .leading, spacing: 4) { status.view; metadata }
            }
        }
    }

    @ViewBuilder private var metadata: some View {
        if let count { Text(count).font(.caption).foregroundStyle(Theme.muted) }
    }
}

struct ConnectorCatalogSearch: View {
    @Binding var text: String
    @FocusState private var focused: Bool

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass").foregroundStyle(Theme.muted).accessibilityHidden(true)
            TextField("搜索连接器", text: $text)
                .textFieldStyle(.plain).focused($focused).autocorrectionDisabled()
                #if os(iOS)
                .textInputAutocapitalization(.never)
                #endif
            if !text.isEmpty {
                Button { text = ""; focused = true } label: {
                    Image(systemName: "xmark.circle.fill").foregroundStyle(Theme.muted).padding(4)
                }.buttonStyle(.plain).accessibilityLabel("清除搜索")
            }
        }
        .font(.subheadline).padding(.horizontal, 10).frame(minHeight: 38)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 10))
        .overlay { RoundedRectangle(cornerRadius: 10).strokeBorder(focused ? Theme.brand : Theme.borderStrong).allowsHitTesting(false) }
    }
}

struct ConnectorCatalog: View {
    let workspace: WorkspaceStore
    @Binding var search: String
    let open: (ConnectorCatalogTarget) -> Void
    @Environment(\.dynamicTypeSize) private var typeSize
    @State private var wide = false

    private var query: String { search.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
    private func matches(_ fields: [String]) -> Bool { query.isEmpty || fields.joined(separator: " ").lowercased().contains(query) }
    private var appLayout: AnyLayout {
        wide && !typeSize.isAccessibilitySize
            ? AnyLayout(HStackLayout(alignment: .top, spacing: 10))
            : AnyLayout(VStackLayout(alignment: .leading, spacing: 8))
    }

    var body: some View {
        let connectors = workspace.state?.connectors ?? []
        let feishu = workspace.state?.feishu
        let apps = feishu?.apps ?? []
        let showGmail = matches(["gmail google 邮箱 邮件"] + connectors.filter(\.isGmail).compactMap(\.account))
        let showGithub = matches(["github 仓库 pr ci issue"] + connectors.filter(\.isGithub).compactMap(\.account))
        let wecom = workspace.state?.wecom
        let showWecom = wecom != nil && matches(["企业微信 企微 wecom wework 机器人 群聊"] + (wecom?.apps.flatMap { [$0.displayName, $0.wecomBotID, $0.botName] } ?? []))
        let showFeishu = feishu != nil && matches(["飞书 feishu lark 群聊"] + apps.flatMap { [$0.displayName, $0.appID, $0.botName] })
        let appIDs = Set(apps.map(\.id))
        let custom = connectors.filter {
            !$0.isGmail && !$0.isGithub && $0.kind != "feishu" && $0.kind != "wecom" && !appIDs.contains($0.id) && matches(["自定义 mcp", $0.name, $0.url])
        }
        VStack(alignment: .leading, spacing: 22) {
            if showGmail || showGithub || showFeishu || showWecom {
                VStack(alignment: .leading, spacing: 8) {
                    heading("应用")
                    appLayout {
                        if showGmail { GmailCatalogButton(workspace: workspace) { open(.gmail) } }
                        if showGithub { GithubCatalogButton(workspace: workspace) { open(.github) } }
                        if showWecom, let wecom {
                            let names = Array(NSOrderedSet(array: wecom.apps.map(\.botName).filter { !$0.isEmpty })) as? [String] ?? []
                            Button { open(.wecom) } label: {
                                ConnectorAppLabel(name: "企业微信", description: names.isEmpty ? "接收和回复企业微信消息" : names.joined(separator: "、"),
                                                  status: .wecom(wecom),
                                                  count: wecom.apps.isEmpty ? nil : "\(wecom.apps.count) 个机器人") { WecomLogo(size: 36) }
                            }.buttonStyle(.plain).modifier(ConnectorCatalogCard())
                        }
                        if showFeishu, let feishu {
                            let summary = feishuReceivers(apps)
                            Button { open(.feishu) } label: {
                                ConnectorAppLabel(name: "飞书", description: summary.isEmpty ? "接收和回复飞书消息" : summary,
                                                  status: .feishu(feishu), count: apps.isEmpty ? nil : "\(apps.count) 个应用") { FeishuLogo(size: 36) }
                            }.buttonStyle(.plain).modifier(ConnectorCatalogCard())
                        }
                    }
                }
            }
            if !custom.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    heading("自定义 MCP")
                    VStack(spacing: 0) {
                        ForEach(custom) { connector in
                            if connector.id != custom.first?.id { Divider().padding(.leading, 62) }
                            Button { open(.mcp(connector.id)) } label: { mcpLabel(connector) }.buttonStyle(.plain)
                        }
                    }.modifier(ConnectorCatalogCard())
                }
            }
            if !showGmail && !showGithub && !showFeishu && !showWecom && custom.isEmpty {
                VStack(spacing: 9) {
                    Image(systemName: "magnifyingglass").font(.title3).accessibilityHidden(true)
                    Text("没有匹配的连接器").font(.subheadline)
                    Button("清除搜索") { search = "" }.buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                }.foregroundStyle(Theme.muted).frame(maxWidth: .infinity).padding(.vertical, 32)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .environment(\.compactConnectorCards, !wide || typeSize.isAccessibilitySize)
        .onGeometryChange(for: Bool.self) { $0.size.width >= 600 } action: { wide = $0 }
    }

    private func feishuReceivers(_ apps: [FeishuAppView]) -> String {
        var seen = Set<String>()
        return apps.map(\.botName).filter { !$0.isEmpty && seen.insert($0).inserted }.joined(separator: "、")
    }

    private func heading(_ title: String) -> some View {
        Text(title).font(.subheadline.weight(.semibold)).foregroundStyle(Theme.foreground).accessibilityAddTraits(.isHeader)
    }

    private func mcpLabel(_ c: ConnectorView) -> some View {
        let detail = c.checkedAt == nil ? c.transportLabel : "\(c.transportLabel) · \(c.tools.count) 个工具"
        let status = ConnectorCatalogStatus(label: c.statusChip, color: c.isReady ? Theme.success : c.enabled && c.error != nil ? Theme.danger : Theme.muted)
        let identity = VStack(alignment: .leading, spacing: 3) {
            Text(c.name).font(.subheadline.weight(.semibold)).foregroundStyle(Theme.foreground)
            Text(detail).font(.caption).foregroundStyle(Theme.muted)
        }
        return HStack(spacing: 10) {
            Image(systemName: "powerplug").foregroundStyle(Theme.brandInk).frame(width: 36, height: 36)
                .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 10)).accessibilityHidden(true)
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 10) { identity.fixedSize(); Spacer(minLength: 4); status.view.fixedSize() }
                VStack(alignment: .leading, spacing: 4) { identity; status.view }.frame(maxWidth: .infinity, alignment: .leading)
            }
            Image(systemName: "chevron.right").font(.caption2.weight(.semibold)).foregroundStyle(Theme.muted).accessibilityHidden(true)
        }
        .multilineTextAlignment(.leading).padding(14).frame(maxWidth: .infinity, alignment: .leading).contentShape(Rectangle())
    }
}
