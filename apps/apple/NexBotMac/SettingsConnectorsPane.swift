import SwiftUI
import NexClientKit

/// Settings 连接器 category: MCP connectors and their tool catalogs (web `ConnectorsPage` inside settings).
struct SettingsConnectorsPane: View {
    let workspace: WorkspaceStore

    private struct Feedback { var text: String; var isError = false }
    private struct Editor: Identifiable { var id: String; var existing: ConnectorView? }

    @State private var selection: ConnectorCatalogTarget?
    @State private var search = ""
    @State private var feedback: Feedback?
    @State private var editor: Editor?
    @State private var testing = false
    @State private var busy = false
    @State private var confirmingRemove = false
    @State private var scrollTarget: String?
    @State private var openTools: Set<String> = []
    private var selected: ConnectorView? {
        guard case .mcp(let id) = selection else { return nil }
        return workspace.state?.connectors.first { $0.id == id }
    }

    var body: some View {
        ZStack {
            switch selection {
            case .gmail: GmailConnectorView(workspace: workspace, back: goBack)
            case .github: GithubConnectorView(workspace: workspace, back: goBack)
            default:
                ScrollViewReader { proxy in
                    ScrollView {
                        VStack(alignment: .leading, spacing: 16) {
                            if selection != nil {
                                Button(action: goBack) { Label("连接器", systemImage: "chevron.left") }
                                    .buttonStyle(.plain).foregroundStyle(Theme.brandInk)
                            } else {
                                header
                            }
                            if let feedback { MBBanner(text: feedback.text, isError: feedback.isError) }
                            if selection == .wecom {
                                WecomConnectorView(workspace: workspace)
                            } else if selection == .feishu {
                                SettingsFeishuCard(workspace: workspace)
                            } else if let c = selected {
                                detail(c).modifier(ConnectorCatalogCard())
                            } else {
                                ConnectorCatalog(workspace: workspace, search: $search, onAddMCP: { editor = Editor(id: "new", existing: nil) }) { target in
                                    feedback = nil; selection = target
                                }
                            }
                        }
                        .padding(.bottom, 34).frame(maxWidth: .infinity, alignment: .leading)
                    }
                    #if DEBUG
                    .onChange(of: scrollTarget) { _, id in if let id { proxy.scrollTo(id, anchor: .top) } }
                    #endif
                }
            }
            if let editor {
                ConnectorEditor(existing: editor.existing, close: { self.editor = nil }) { name, url, transport, token, clear in
                    let id = try await workspace.saveConnector(existing: editor.existing, name: name, url: url, transport: transport, token: token, clearToken: clear)
                    selection = .mcp(id); search = ""
                    feedback = Feedback(text: "已保存。点击“测试连接”获取工具目录。")
                    self.editor = nil
                }
            }
        }
        .onChange(of: selected?.id) {
            confirmingRemove = false
            if case .mcp = selection, selected == nil { goBack() }
        }
        #if DEBUG
        .task { MBDebug.start() }
        .onReceive(NotificationCenter.default.publisher(for: .mbDebug)) { handleDebug($0) }
        #endif
    }

    private func goBack() {
        selection = nil; feedback = nil; confirmingRemove = false
    }

    private var header: some View {
        paneHeader("连接器") {
            HStack(spacing: 9) {
                ConnectorCatalogSearch(text: $search).frame(minWidth: 110, idealWidth: 180, maxWidth: 200)
                MBButton(title: "添加连接器", kind: .brand, icon: "plus") { editor = Editor(id: "new", existing: nil) }
            }
        }
    }

    private func detail(_ c: ConnectorView) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top, spacing: 12) {
                Image(systemName: "powerplug").font(.system(size: 14)).foregroundStyle(Theme.muted)
                    .frame(width: 38, height: 38).background(Theme.secondary, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                VStack(alignment: .leading, spacing: 6) {
                    Text(c.name).font(Theme.font(16, weight: .semibold))
                    Text(c.statusChip).font(Theme.font(10, weight: .medium)).foregroundStyle(chipColor(c))
                }
                Spacer()
                Button("编辑") { editor = Editor(id: c.id, existing: c) }.buttonStyle(.plain)
                    .font(Theme.font(11)).foregroundStyle(Theme.muted).padding(.top, 6)
            }
            VStack(alignment: .leading, spacing: 12) {
                MBInfoRow(label: "服务地址", value: c.url, mono: true)
                MBInfoRow(label: "认证", value: c.authLabel)
                MBInfoRow(label: "传输方式", value: c.transportLabel)
            }
            .padding(.top, 22)
            HStack(spacing: 8) {
                MBButton(title: "测试连接", icon: "arrow.triangle.2.circlepath", busy: testing) { test(c) }
                MBButton(title: c.enabled ? "停用" : "启用", enabled: !testing) {
                    perform(nil) { try await workspace.setConnectorEnabled(c.id, enabled: !c.enabled) }
                }
            }
            .padding(.top, 20)
            if let error = c.error {
                Text(error).font(Theme.font(11)).foregroundStyle(Theme.danger).textSelection(.enabled)
                    .padding(12).frame(maxWidth: .infinity, alignment: .leading)
                    .background(Theme.danger.opacity(0.08), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .padding(.top, 14)
            }
            catalog(c).padding(.top, 28)
            Hairline().padding(.top, 28)
            removal(c).padding(.top, 18).id("remove")
        }
        .padding(24)
        .accessibilityLabel("连接器详情")
    }

    private func chipColor(_ c: ConnectorView) -> Color {
        c.error != nil && c.enabled ? Theme.danger : c.enabled && c.checkedAt != nil ? Theme.success : Theme.muted
    }

    private func catalog(_ c: ConnectorView) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("工具目录").font(Theme.font(12, weight: .semibold))
                Spacer()
                Text("\(c.tools.count)").font(Theme.font(10)).foregroundStyle(Theme.muted)
            }
            .padding(.bottom, 12)
            Hairline()
            if c.tools.isEmpty {
                Text("测试连接后，工具会显示在这里。").font(Theme.font(12)).foregroundStyle(Theme.muted).padding(.top, 14)
            }
            ForEach(c.tools) { tool in
                let key = c.id + "/" + tool.name
                let open = openTools.contains(key)
                VStack(alignment: .leading, spacing: 0) {
                    Button { if open { openTools.remove(key) } else { openTools.insert(key) } } label: {
                        HStack {
                            VStack(alignment: .leading, spacing: 6) {
                                Text(tool.name).font(Theme.font(11, weight: .semibold))
                                Text(tool.displayDescription).font(Theme.font(11)).foregroundStyle(Theme.muted).multilineTextAlignment(.leading)
                            }
                            Spacer()
                            Image(systemName: open ? "chevron.down" : "chevron.right").font(.system(size: 10, weight: .semibold))
                        }
                        .padding(.vertical, 16).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    if open {
                        Text(tool.inputSchemaText.isEmpty ? "{}" : tool.inputSchemaText)
                            .font(.system(size: 10, design: .monospaced)).textSelection(.enabled)
                            .padding(12).frame(maxWidth: .infinity, alignment: .leading)
                            .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            .padding(.bottom, 14)
                    }
                    Hairline()
                }
            }
        }
    }

    @ViewBuilder private func removal(_ c: ConnectorView) -> some View {
        if confirmingRemove {
            VStack(alignment: .leading, spacing: 12) {
                Text("移除连接器？").font(Theme.font(12, weight: .semibold))
                HStack(spacing: 8) {
                    MBButton(title: "确认移除", kind: .danger, busy: busy) {
                        perform(nil) { try await workspace.removeConnector(c.id); goBack() }
                    }
                    MBButton(title: "取消") { confirmingRemove = false }
                }
            }
        } else {
            Button { confirmingRemove = true } label: {
                HStack(spacing: 6) { Image(systemName: "trash").font(.system(size: 11)); Text("移除连接器").font(Theme.font(12)) }
                    .foregroundStyle(Theme.danger).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        }
    }

    // MARK: Actions

    private func test(_ c: ConnectorView) {
        testing = true
        Task {
            defer { testing = false }
            do { _ = try await workspace.testConnector(c.id); feedback = Feedback(text: "连接成功，工具目录已更新。") }
            catch { feedback = Feedback(text: mbFallbackMessage(error), isError: true) }
        }
    }

    /// Runs a mutation; on failure shows Core's text and reloads the state.
    private func perform(_ success: String?, _ work: @escaping () async throws -> Void) {
        busy = true
        Task {
            defer { busy = false }
            do { try await work(); feedback = success.map { Feedback(text: $0) } }
            catch { feedback = Feedback(text: mbFallbackMessage(error), isError: true); await workspace.refresh() }
        }
    }

    #if DEBUG
    private func handleDebug(_ note: Notification) {
        guard let cmd = note.mbCommand, cmd.prefix == "cx" else { return }
        switch cmd.verb {
        case "scroll": scrollTarget = nil; DispatchQueue.main.async { scrollTarget = cmd.arg }
        case "add": editor = Editor(id: "new", existing: nil)
        case "edit": if let c = selected { editor = Editor(id: c.id, existing: c) }
        case "search": goBack(); search = cmd.arg
        case "open": if let c = workspace.state?.connectors.first(where: { $0.provider == "mcp" && $0.kind != "wecom" && $0.kind != "feishu" && $0.name == cmd.arg }) { selection = .mcp(c.id) }
        case "test": if let c = selected { test(c) }
        case "toggle": if let c = selected { perform(nil) { try await workspace.setConnectorEnabled(c.id, enabled: !c.enabled) } }
        case "expand": if let c = selected { openTools.insert(c.id + "/" + cmd.arg) }
        case "confirmremove": confirmingRemove = true
        case "remove": if let c = selected { perform(nil) { try await workspace.removeConnector(c.id); goBack() } }
        default: break
        }
    }
    #endif
}

/// The 添加连接器 / 编辑连接器 modal.
private struct ConnectorEditor: View {
    let existing: ConnectorView?
    let close: () -> Void
    let save: (_ name: String, _ url: String, _ transport: String, _ token: String, _ clearToken: Bool) async throws -> Void

    @State private var name: String
    @State private var url: String
    @State private var transport: String
    @State private var token = ""
    @State private var clearToken = false
    @State private var busy = false
    @State private var error: String?

    init(existing: ConnectorView?, close: @escaping () -> Void,
         save: @escaping (String, String, String, String, Bool) async throws -> Void) {
        self.existing = existing; self.close = close; self.save = save
        _name = State(initialValue: existing?.name ?? "")
        _url = State(initialValue: existing?.url ?? "")
        _transport = State(initialValue: existing?.transport ?? "http")
    }

    private var valid: Bool { !name.trimmingCharacters(in: .whitespaces).isEmpty && !url.trimmingCharacters(in: .whitespaces).isEmpty }

    var body: some View {
        MBModal(title: existing == nil ? "添加连接器" : "编辑连接器", closeLabel: "关闭连接器编辑", canClose: !busy, close: close) {
            VStack(alignment: .leading, spacing: 16) {
                MBInput(label: "名称", text: $name, placeholder: "例如：团队知识库")
                MBInput(label: "MCP 服务地址", text: $url, placeholder: "https://example.com/mcp", mono: true)
                MBSelect(label: "传输方式", selection: $transport, options: [("http", "Streamable HTTP"), ("sse", "SSE")])
                MBInput(label: "Bearer Token（选填）", text: $token,
                        placeholder: existing?.hasToken == true ? "留空保留原令牌；更换地址时需重新填写" : "服务无需认证时留空", secure: true)
                if existing?.hasToken == true {
                    Toggle("清除已保存的令牌", isOn: $clearToken).toggleStyle(.checkbox).font(Theme.font(12))
                }
                Text("地址由后端 Core 访问。本机地址指后端所在的电脑。").font(Theme.font(10)).foregroundStyle(Theme.muted)
                if let error { Text(error).font(Theme.font(11)).foregroundStyle(Theme.danger).textSelection(.enabled) }
                HStack(spacing: 8) {
                    MBButton(title: busy ? "保存中…" : "保存连接器", kind: .primary, busy: busy, enabled: valid, action: submit)
                    MBButton(title: "取消", enabled: !busy, action: close)
                }
            }
        }
        #if DEBUG
        .onReceive(NotificationCenter.default.publisher(for: .mbDebug)) { note in
            guard let cmd = note.mbCommand, cmd.prefix == "cx" else { return }
            switch cmd.verb {
            case "fill":
                let p = cmd.arg.components(separatedBy: "|")
                if p.count > 0 { name = p[0] }; if p.count > 1 { url = p[1] }; if p.count > 2 { token = p[2] }
                if p.count > 3 { transport = p[3] }
            case "submit": submit()
            case "cleartoken": clearToken = true
            default: break
            }
        }
        #endif
    }

    private func submit() {
        guard valid, !busy else { return }
        busy = true; error = nil
        Task {
            defer { busy = false }
            do { try await save(name.trimmingCharacters(in: .whitespaces), url.trimmingCharacters(in: .whitespaces), transport, token, clearToken) }
            catch { self.error = mbFallbackMessage(error) }
        }
    }
}
