import SwiftUI
import NexClientKit

enum ConnectorCatalogTarget: Hashable {
    case gmail, github, feishu, wecom, mcp(String)
}

enum ConnectorCatalogFilter: String, CaseIterable, Identifiable {
    case all, connected, mcp
    var id: String { rawValue }
    var title: String {
        switch self {
        case .all: return "全部"
        case .connected: return "已连接"
        case .mcp: return "自定义 MCP"
        }
    }
}

struct ConnectorCatalogStatus {
    enum Tone { case neutral, ready, error }

    let label: String
    var tone: Tone = .neutral

    var color: Color {
        switch tone {
        case .ready: return Theme.success
        case .error: return Theme.danger
        case .neutral: return Theme.muted
        }
    }

    var pillBackground: Color {
        switch tone {
        case .ready: return Theme.successSoft
        case .error: return Theme.danger.opacity(0.12)
        case .neutral: return Theme.inset
        }
    }

    static func accounts(_ accounts: [ConnectorView], available: Bool = true) -> Self {
        guard available else { return Self(label: "暂不可用") }
        guard !accounts.isEmpty else { return Self(label: "未连接") }
        let enabled = accounts.filter(\.enabled)
        guard !enabled.isEmpty else { return Self(label: "已停用") }
        let issues = enabled.filter { !$0.hasToken || $0.error != nil }
        if let first = issues.first {
            return Self(label: accounts.count == 1 ? first.statusChip : "\(issues.count) 个账户需处理", tone: .error)
        }
        let connected = enabled.filter(\.isReady).count
        guard connected > 0 else { return Self(label: "等待测试") }
        return connected == enabled.count ? Self(label: "已连接", tone: .ready) : Self(label: "部分已连接")
    }

    static func feishu(_ state: FeishuState) -> Self {
        guard !state.apps.isEmpty else {
            switch state.job?.stage {
            case "preparing": return Self(label: "正在生成二维码")
            case "qr", "polling": return Self(label: "等待扫码")
            case "error": return Self(label: "连接异常", tone: .error)
            default: return Self(label: "未连接")
            }
        }
        let issues = state.apps.filter { $0.status == "busy" || $0.status == "error" }
        if let first = issues.first {
            return Self(label: state.apps.count == 1 ? first.statusLabel : "\(issues.count) 个异常", tone: .error)
        }
        let enabled = state.apps.filter(\.enabled)
        guard !enabled.isEmpty else { return Self(label: "已停用") }
        let connected = enabled.filter { $0.status == "connected" }.count
        guard connected > 0 else { return Self(label: "未连接") }
        return connected == enabled.count ? Self(label: "已连接", tone: .ready) : Self(label: "部分已连接")
    }

    static func wecom(_ state: WecomState) -> Self {
        let label = state.statusLabel
        switch label {
        case "已连接": return Self(label: label, tone: .ready)
        case "连接异常": return Self(label: label, tone: .error)
        default: return Self(label: label)
        }
    }
}

struct ConnectorCatalogCard: ViewModifier {
    func body(content: Content) -> some View {
        content
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Theme.card, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
            .overlay {
                RoundedRectangle(cornerRadius: 16, style: .continuous)
                    .strokeBorder(Theme.border)
                    .allowsHitTesting(false)
            }
    }
}

struct ConnectorRowDivider: View {
    var body: some View {
        Divider()
            .overlay(Theme.border)
            .padding(.leading, 66)
            .padding(.trailing, 14)
    }
}

struct ConnectorIconBadge<Mark: View>: View {
    let status: ConnectorCatalogStatus?
    @ViewBuilder let mark: () -> Mark

    var body: some View {
        mark()
            .overlay(alignment: .bottomTrailing) {
                if let status {
                    Circle()
                        .fill(status.color)
                        .frame(width: 9, height: 9)
                        .overlay { Circle().stroke(Theme.card, lineWidth: 2) }
                        .offset(x: 2, y: 2)
                        .accessibilityHidden(true)
                }
            }
    }
}

struct ConnectorStatusPill: View {
    let text: String
    let status: ConnectorCatalogStatus

    var body: some View {
        Text(text)
            .font(.caption.weight(.medium))
            .monospacedDigit()
            .foregroundStyle(status.color)
            .padding(.horizontal, 9)
            .padding(.vertical, 4)
            .background(status.pillBackground, in: Capsule())
            .lineLimit(1)
            .fixedSize()
    }
}

struct ConnectorConnectPill: View {
    var title: String = "连接"
    var busy: Bool = false
    var disabled: Bool = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            HStack(spacing: 5) {
                if busy { ProgressView().controlSize(.small) }
                Text(title)
            }
            .font(.footnote.weight(.medium))
            .foregroundStyle(Theme.foreground)
            .padding(.horizontal, 13)
            .padding(.vertical, 6)
            .background(Theme.inset, in: Capsule())
        }
        .buttonStyle(.plain)
        .disabled(disabled || busy)
    }
}

/// Unified Tone catalog row: connected rows show live icon dot + status pill + chevron;
/// unconnected rows show a sleek single-line row with an inline trailing Connect pill.
struct ConnectorCatalogRow<Mark: View, Trailing: View>: View {
    let name: String
    let description: String
    let connected: Bool
    let status: ConnectorCatalogStatus
    var count: String?
    var accessibilityID: String?
    let open: () -> Void
    @ViewBuilder let mark: () -> Mark
    @ViewBuilder let trailing: () -> Trailing

    private var pillText: String {
        status.tone == .ready ? (count ?? status.label) : status.label
    }

    var body: some View {
        if connected {
            Button(action: open) {
                HStack(spacing: 12) {
                    ConnectorIconBadge(status: status, mark: mark)
                    copy
                    Spacer(minLength: 6)
                    ConnectorStatusPill(text: pillText, status: status)
                    Image(systemName: "chevron.right")
                        .font(.caption2.weight(.semibold))
                        .foregroundStyle(Theme.muted.opacity(0.75))
                        .accessibilityHidden(true)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 11)
                .frame(maxWidth: .infinity, minHeight: 62, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .modifier(OptionalAccessibilityID(id: accessibilityID))
        } else {
            HStack(spacing: 10) {
                Button(action: open) {
                    HStack(spacing: 12) {
                        ConnectorIconBadge(status: nil, mark: mark)
                        copy
                    }
                    .padding(.leading, 14)
                    .padding(.vertical, 11)
                    .frame(maxWidth: .infinity, minHeight: 62, alignment: .leading)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .modifier(OptionalAccessibilityID(id: accessibilityID))
                trailing()
                    .padding(.trailing, 14)
            }
        }
    }

    private var copy: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(name)
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(Theme.foreground)
                .lineLimit(1)
            Text(description)
                .font(.caption)
                .foregroundStyle(Theme.muted)
                .lineLimit(1)
        }
    }
}

private struct OptionalAccessibilityID: ViewModifier {
    let id: String?
    @ViewBuilder
    func body(content: Content) -> some View {
        if let id { content.accessibilityIdentifier(id) } else { content }
    }
}

struct ConnectorCatalogSearch: View {
    @Binding var text: String
    @FocusState private var focused: Bool

    var body: some View {
        HStack(spacing: 8) {
            Image(systemName: "magnifyingglass")
                .font(.subheadline)
                .foregroundStyle(Theme.muted)
                .accessibilityHidden(true)
            TextField("搜索连接器", text: $text)
                .textFieldStyle(.plain)
                .focused($focused)
                .autocorrectionDisabled()
                #if os(iOS)
                .textInputAutocapitalization(.never)
                #endif
            if !text.isEmpty {
                Button { text = ""; focused = true } label: {
                    Image(systemName: "xmark.circle.fill")
                        .foregroundStyle(Theme.muted)
                        .padding(4)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("清除搜索")
            }
        }
        .font(.subheadline)
        .padding(.horizontal, 12)
        .frame(minHeight: 38)
        .background(Theme.inset, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
    }
}

struct ConnectorCatalog: View {
    let workspace: WorkspaceStore
    @Binding var search: String
    var onAddMCP: (() -> Void)? = nil
    let open: (ConnectorCatalogTarget) -> Void

    @State private var filter: ConnectorCatalogFilter = .all

    private var query: String { search.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() }
    private func matches(_ fields: [String]) -> Bool { query.isEmpty || fields.joined(separator: " ").lowercased().contains(query) }

    private enum BuiltinID: Hashable { case gmail, github, wecom, feishu }
    private struct BuiltinEntry {
        let id: BuiltinID
        let connected: Bool
        let matched: Bool
    }

    private func buildBuiltinEntries(
        gmailAccounts: [ConnectorView],
        githubAccounts: [ConnectorView],
        wecom: WecomState?,
        feishu: FeishuState?,
        feishuApps: [FeishuAppView]
    ) -> [BuiltinEntry] {
        var entries: [BuiltinEntry] = [
            BuiltinEntry(id: .gmail, connected: !gmailAccounts.isEmpty, matched: matches(["gmail google 邮箱 邮件"] + gmailAccounts.compactMap(\.account))),
            BuiltinEntry(id: .github, connected: !githubAccounts.isEmpty, matched: matches(["github 仓库 pr ci issue"] + githubAccounts.compactMap(\.account))),
        ]
        if let wecom {
            entries.append(BuiltinEntry(
                id: .wecom,
                connected: !wecom.apps.isEmpty,
                matched: matches(["企业微信 企微 wecom wework 机器人 群聊"] + wecom.apps.flatMap { [$0.displayName, $0.wecomBotID, $0.botName] })
            ))
        }
        if feishu != nil {
            entries.append(BuiltinEntry(
                id: .feishu,
                connected: !feishuApps.isEmpty,
                matched: matches(["飞书 feishu lark 群聊"] + feishuApps.flatMap { [$0.displayName, $0.appID, $0.botName] })
            ))
        }
        return entries
    }

    var body: some View {
        let connectors = workspace.state?.connectors ?? []
        let gmailAccounts = connectors.filter(\.isGmail)
        let githubAccounts = connectors.filter(\.isGithub)
        let wecom = workspace.state?.wecom
        let feishu = workspace.state?.feishu
        let feishuApps = feishu?.apps ?? []
        let feishuAppIDs = Set(feishuApps.map(\.id))

        let allCustom = connectors.filter {
            !$0.isGmail && !$0.isGithub && $0.kind != "feishu" && $0.kind != "wecom" && !feishuAppIDs.contains($0.id)
        }
        let matchedCustom = allCustom.filter { matches(["自定义 mcp", $0.name, $0.url]) }

        let allBuiltins = buildBuiltinEntries(
            gmailAccounts: gmailAccounts,
            githubAccounts: githubAccounts,
            wecom: wecom,
            feishu: feishu,
            feishuApps: feishuApps
        )

        let connectedBuiltins = allBuiltins.filter { $0.matched && $0.connected }.map(\.id)
        let availableBuiltins = allBuiltins.filter { $0.matched && !$0.connected }.map(\.id)

        let totalCount = allBuiltins.count + allCustom.count
        let connectedCount = allBuiltins.filter(\.connected).count + allCustom.filter(\.isReady).count
        let mcpCount = allCustom.count

        let visibleCustom = filter == .connected ? matchedCustom.filter(\.isReady) : matchedCustom
        let showConnectedSection = filter != .mcp && !connectedBuiltins.isEmpty
        let showAvailableSection = filter == .all && !availableBuiltins.isEmpty
        let showMcpSection = filter == .mcp ? (query.isEmpty || !visibleCustom.isEmpty) : !visibleCustom.isEmpty
        let hasItems = showConnectedSection || showAvailableSection || !visibleCustom.isEmpty

        VStack(alignment: .leading, spacing: 18) {
            filterBar(total: totalCount, connected: connectedCount, mcp: mcpCount)

            if showConnectedSection {
                VStack(alignment: .leading, spacing: 8) {
                    sectionHeader("已连接", count: connectedBuiltins.count)
                    VStack(spacing: 0) {
                        ForEach(Array(connectedBuiltins.enumerated()), id: \.element) { index, id in
                            if index > 0 { ConnectorRowDivider() }
                            builtinRow(id, wecom: wecom, feishu: feishu, feishuApps: feishuApps)
                        }
                    }
                    .modifier(ConnectorCatalogCard())
                }
            }

            if showAvailableSection {
                VStack(alignment: .leading, spacing: 8) {
                    sectionHeader(connectedBuiltins.isEmpty ? "应用" : "可连接", count: availableBuiltins.count)
                    VStack(spacing: 0) {
                        ForEach(Array(availableBuiltins.enumerated()), id: \.element) { index, id in
                            if index > 0 { ConnectorRowDivider() }
                            builtinRow(id, wecom: wecom, feishu: feishu, feishuApps: feishuApps)
                        }
                    }
                    .modifier(ConnectorCatalogCard())
                }
            }

            if showMcpSection {
                VStack(alignment: .leading, spacing: 8) {
                    sectionHeader("自定义 MCP", count: visibleCustom.count, showAdd: filter != .connected ? onAddMCP : nil)
                    if !visibleCustom.isEmpty {
                        VStack(spacing: 0) {
                            ForEach(Array(visibleCustom.enumerated()), id: \.element.id) { index, connector in
                                if index > 0 { ConnectorRowDivider() }
                                mcpRow(connector)
                            }
                        }
                        .modifier(ConnectorCatalogCard())
                    } else if let onAddMCP {
                        Button(action: onAddMCP) {
                            HStack(spacing: 12) {
                                Image(systemName: "plus")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(Theme.muted)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text("添加自定义 MCP 连接器")
                                        .font(.subheadline.weight(.medium))
                                        .foregroundStyle(Theme.foreground)
                                    Text("支持 Streamable HTTP 或 SSE 服务")
                                        .font(.caption)
                                        .foregroundStyle(Theme.muted)
                                }
                                Spacer(minLength: 0)
                            }
                            .padding(15)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .overlay {
                                RoundedRectangle(cornerRadius: 16, style: .continuous)
                                    .strokeBorder(Theme.borderStrong, style: StrokeStyle(lineWidth: 1, dash: [5, 4]))
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                }
            }

            if !hasItems && !query.isEmpty {
                VStack(spacing: 9) {
                    Image(systemName: "magnifyingglass").font(.title3).accessibilityHidden(true)
                    Text("没有匹配的连接器").font(.subheadline)
                    Button("清除搜索") { search = "" }.buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                }
                .foregroundStyle(Theme.muted)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 32)
            } else if !hasItems && query.isEmpty && filter == .connected {
                VStack(spacing: 9) {
                    Image(systemName: "powerplug").font(.title3).accessibilityHidden(true)
                    Text("暂无已连接的连接器").font(.subheadline)
                    Button("查看全部") { filter = .all }.buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                }
                .foregroundStyle(Theme.muted)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 32)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func filterBar(total: Int, connected: Int, mcp: Int) -> some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 7) {
                filterPill(.all, count: total)
                filterPill(.connected, count: connected)
                filterPill(.mcp, count: mcp)
            }
        }
    }

    private func filterPill(_ item: ConnectorCatalogFilter, count: Int) -> some View {
        let active = filter == item
        return Button {
            withAnimation(.easeOut(duration: 0.16)) { filter = item }
        } label: {
            HStack(spacing: 5) {
                Text(item.title)
                Text("\(count)")
                    .monospacedDigit()
                    .opacity(0.68)
            }
            .font(.caption.weight(.medium))
            .foregroundStyle(active ? Theme.onInk : Theme.foreground.opacity(0.78))
            .padding(.horizontal, 12)
            .padding(.vertical, 6)
            .background(active ? Theme.ink : Theme.inset, in: Capsule())
        }
        .buttonStyle(.plain)
    }

    private func sectionHeader(_ title: String, count: Int, showAdd: (() -> Void)? = nil) -> some View {
        HStack {
            HStack(spacing: 5) {
                Text(title)
                Text("\(count)").monospacedDigit().opacity(0.72)
            }
            .font(.footnote.weight(.semibold))
            .foregroundStyle(Theme.muted)
            .accessibilityAddTraits(.isHeader)
            Spacer()
            if let showAdd {
                Button(action: showAdd) {
                    HStack(spacing: 3) {
                        Image(systemName: "plus").font(.caption2.weight(.semibold))
                        Text("添加").font(.caption.weight(.medium))
                    }
                    .foregroundStyle(Theme.muted)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 4)
    }

    @ViewBuilder
    private func builtinRow(_ id: BuiltinID, wecom: WecomState?, feishu: FeishuState?, feishuApps: [FeishuAppView]) -> some View {
        switch id {
        case .gmail:
            GmailCatalogButton(workspace: workspace) { open(.gmail) }
        case .github:
            GithubCatalogButton(workspace: workspace) { open(.github) }
        case .wecom:
            if let wecom {
                let names = Array(NSOrderedSet(array: wecom.apps.map(\.botName).filter { !$0.isEmpty })) as? [String] ?? []
                ConnectorCatalogRow(
                    name: "企业微信",
                    description: names.isEmpty ? "接收和回复企业微信消息" : names.joined(separator: "、"),
                    connected: !wecom.apps.isEmpty,
                    status: .wecom(wecom),
                    count: wecom.apps.isEmpty ? nil : "\(wecom.apps.count) 个机器人",
                    open: { open(.wecom) },
                    mark: { WecomLogo(size: 40) },
                    trailing: { ConnectorConnectPill { open(.wecom) } }
                )
            }
        case .feishu:
            if let feishu {
                let summary = feishuReceivers(feishuApps)
                ConnectorCatalogRow(
                    name: "飞书",
                    description: summary.isEmpty ? "接收和回复飞书消息" : summary,
                    connected: !feishuApps.isEmpty,
                    status: .feishu(feishu),
                    count: feishuApps.isEmpty ? nil : "\(feishuApps.count) 个应用",
                    open: { open(.feishu) },
                    mark: { FeishuLogo(size: 40) },
                    trailing: { ConnectorConnectPill { open(.feishu) } }
                )
            }
        }
    }

    private func mcpRow(_ c: ConnectorView) -> some View {
        let detail = c.checkedAt == nil ? c.transportLabel : "\(c.transportLabel) · \(c.tools.count) 个工具"
        let tone: ConnectorCatalogStatus.Tone = c.isReady ? .ready : (c.enabled && c.error != nil ? .error : .neutral)
        let status = ConnectorCatalogStatus(label: c.statusChip, tone: tone)
        return ConnectorCatalogRow(
            name: c.name,
            description: detail,
            connected: true,
            status: status,
            open: { open(.mcp(c.id)) },
            mark: {
                Image(systemName: "powerplug")
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                    .frame(width: 40, height: 40)
                    .background(Theme.inset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .accessibilityHidden(true)
            },
            trailing: { EmptyView() }
        )
    }

    private func feishuReceivers(_ apps: [FeishuAppView]) -> String {
        var seen = Set<String>()
        return apps.map(\.botName).filter { !$0.isEmpty && seen.insert($0).inserted }.joined(separator: "、")
    }
}
