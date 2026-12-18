import SwiftUI
import NexClientKit

#if os(macOS)
import AppKit
#elseif os(iOS)
import UIKit
#endif

let cliAccountEngines: [CliEngine] = [.codex, .claude, .agy]

func cliAccountEngineLabel(_ engine: CliEngine) -> String {
    switch engine {
    case .claude: "Claude Code"
    case .codex: "Codex"
    case .agy: "Antigravity CLI"
    case .zcode: "ZCode"
    }
}

func cliAccountStatusLabel(_ status: CliAccountStatus) -> (text: String, color: Color)? {
    switch status {
    case .ok: nil
    case .unauth: ("未登录", Theme.approval)
    case .missing: ("目录缺失", Theme.approval)
    case .conflict: ("配置冲突", Theme.danger)
    case .unknown: ("待检测", Theme.muted)
    }
}

func resolveCliAccount(_ accounts: [CliAccountView]?, engine: CliEngine, preferredId: String?) -> CliAccountView? {
    let list = (accounts ?? []).filter { $0.engine == engine }
    guard !list.isEmpty else { return nil }
    if let preferredId, let found = list.first(where: { $0.id == preferredId }) { return found }
    return list.first(where: \.isDefault) ?? list.first(where: \.builtIn) ?? list.first
}

struct CliAccountWeeklyQuotaView: View {
    let weekly: [CliAccountWeeklyWindow]?
    var compact: Bool = false

    var body: some View {
        if let weekly, !weekly.isEmpty {
            let multi = weekly.count > 1
            VStack(alignment: .leading, spacing: 3) {
                ForEach(Array(weekly.enumerated()), id: \.offset) { _, win in
                    let used = max(0, min(100, win.usedPercent))
                    let remaining = Int((100 - used).rounded())
                    let fresh = win.isFresh
                    let color: Color = !fresh ? Theme.muted : (used >= 100 ? Theme.danger : (used >= 80 ? Theme.approval : Theme.brand))
                    let prefix = multi && (win.provider?.isEmpty == false) ? "\(win.provider!) " : "周剩余 "
                    let text = used >= 100 ? (multi && (win.provider?.isEmpty == false) ? "\(win.provider!) 已用尽" : "已用尽") : "\(prefix)\(remaining)%"
                    HStack(spacing: 6) {
                        GeometryReader { geo in
                            ZStack(alignment: .leading) {
                                Capsule().fill(Theme.foreground.opacity(0.12))
                                Capsule().fill(color)
                                    .frame(width: max(remaining > 0 ? 3 : 0, geo.size.width * CGFloat(remaining) / 100))
                            }
                        }
                        .frame(height: 4)
                        Text(text)
                            .font(.system(size: 10.5))
                            .foregroundStyle(used >= 100 ? Theme.danger : Theme.muted)
                            .monospacedDigit()
                            .fixedSize(horizontal: true, vertical: false)
                    }
                }
            }
        } else if !compact {
            Text("周额度 —")
                .font(.system(size: 11))
                .foregroundStyle(Theme.muted)
        }
    }
}

struct CliAccountManagerSheet: View {
    let client: CoreClient
    let deviceId: String
    let deviceName: String
    var isCurrentDevice: Bool = false
    var model: CliAgentsModel? = nil
    var initialAuthAccountId: String? = nil
    var onAccountsChange: (([CliAccountView]) -> Void)? = nil

    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL

    private enum Route {
        case list
        case form(engine: CliEngine, editing: CliAccountView?)
        case auth(account: CliAccountView)
    }

    @State private var accounts: [CliAccountView] = []
    @State private var route: Route = .list
    @State private var probing = false
    @State private var busy = false
    @State private var error: String?
    @State private var removeTarget: CliAccountView?

    // Form fields
    @State private var formName = ""
    @State private var formSharedHome = true
    @State private var formConfigDir = ""
    @State private var formMainDir = ""
    @State private var showAdvanced = false

    // Auth fields
    @State private var codexMethod: CliAuthMethod = .device
    @State private var claudeType = "sub"
    @State private var flow: CliAuthFlowView?
    @State private var expectedFlow: (accountId: String, flowId: String)?
    @State private var pollTask: Task<Void, Never>?
    @State private var authInput = ""
    @State private var copied = false

    var body: some View {
        NavigationStack {
            Group {
                switch route {
                case .list:
                    listBody
                case .form(let engine, let editing):
                    formBody(engine: engine, editing: editing)
                case .auth(let account):
                    authBody(account: account)
                }
            }
            .navigationTitle(navigationTitle)
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    if case .list = route {
                        Button("关闭") { cancelAndDismiss() }
                    } else {
                        Button("返回") {
                            Task { await cancelActiveFlow() }
                            flow = nil
                            error = nil
                            route = .list
                        }
                    }
                }
                if case .list = route {
                    ToolbarItem(placement: .primaryAction) {
                        Button {
                            Task { await refresh(probe: true) }
                        } label: {
                            Image(systemName: "arrow.clockwise")
                        }
                        .disabled(probing)
                    }
                }
            }
        }
        #if os(macOS)
        .frame(minWidth: 500, minHeight: 460)
        #endif
        .task {
            await refresh(probe: true)
            if let initialAuthAccountId, let found = accounts.first(where: { $0.id == initialAuthAccountId }) {
                openAuth(found)
            }
        }
        .onChange(of: model?.activeAuthFlows) { _, flows in
            guard let expected = expectedFlow, let updated = flows?[expected.flowId] else { return }
            guard (updated.deviceId == nil || updated.deviceId == deviceId), updated.accountId == expected.accountId else { return }
            applyFlow(updated)
        }
        .onDisappear {
            pollTask?.cancel()
            pollTask = nil
        }
        .confirmationDialog(
            removeTarget.map { "移除「\($0.name)」？" } ?? "移除账号？",
            isPresented: Binding(get: { removeTarget != nil }, set: { if !$0 { removeTarget = nil } }),
            titleVisibility: .visible,
            presenting: removeTarget
        ) { target in
            Button("确认移除", role: .destructive) { Task { await remove(target) } }
            Button("取消", role: .cancel) {}
        } message: { _ in
            Text("仅从 NexBot 移除该账号配置，不删除电脑本地文件与会话历史。")
        }
    }

    private var navigationTitle: String {
        switch route {
        case .list: "\(deviceName) · 账号"
        case .form(let engine, let editing): editing != nil ? "编辑账号" : "添加 \(cliAccountEngineLabel(engine))"
        case .auth(let account): "登录 \(account.name)"
        }
    }

    private var listBody: some View {
        List {
            if let error {
                Text(error).font(.footnote).foregroundStyle(Theme.danger)
            }
            ForEach(cliAccountEngines, id: \.self) { engine in
                let items = accounts.filter { $0.engine == engine }
                Section {
                    if items.isEmpty {
                        Text(probing ? "检测中…" : "暂无账号")
                            .font(.footnote)
                            .foregroundStyle(Theme.muted)
                    } else {
                        ForEach(items) { acc in
                            accountRow(acc)
                        }
                    }
                } header: {
                    HStack {
                        Text(cliAccountEngineLabel(engine))
                        Spacer()
                        Button("添加") { openForm(engine: engine, editing: nil) }
                            .font(.caption.weight(.medium))
                            .textCase(nil)
                    }
                }
            }
        }
    }

    private func accountRow(_ acc: CliAccountView) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text(acc.name).font(.subheadline.weight(.medium))
                if acc.isDefault {
                    Text("默认").font(.caption2).padding(.horizontal, 5).padding(.vertical, 1)
                        .background(Theme.wash, in: Capsule())
                }
                if acc.engine == .codex && acc.sharedHome && !acc.builtIn {
                    Text("共享会话").font(.caption2).padding(.horizontal, 5).padding(.vertical, 1)
                        .background(Theme.wash, in: Capsule())
                }
                if let st = cliAccountStatusLabel(acc.status) {
                    Text(st.text).font(.caption2).foregroundStyle(st.color)
                        .padding(.horizontal, 5).padding(.vertical, 1)
                        .background(st.color.opacity(0.12), in: Capsule())
                }
                Spacer()
                Menu {
                    if !acc.isDefault {
                        Button("设为默认") { Task { await setDefault(acc) } }
                    }
                    Button(acc.status == .ok ? "重新登录" : "登录") { openAuth(acc) }
                    Button("编辑") { openForm(engine: acc.engine, editing: acc) }
                    if !acc.builtIn {
                        Button("移除", role: .destructive) { removeTarget = acc }
                    }
                } label: {
                    Image(systemName: "ellipsis.circle")
                        .foregroundStyle(Theme.muted)
                }
                .menuStyle(.borderlessButton)
                .fixedSize()
            }
            if let detail = acc.statusDetail ?? (acc.dirLabel.isEmpty ? nil : acc.dirLabel) {
                Text(detail).font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
            }
            CliAccountWeeklyQuotaView(weekly: acc.weekly)
        }
        .padding(.vertical, 2)
    }

    private func formBody(engine: CliEngine, editing: CliAccountView?) -> some View {
        Form {
            if let error {
                Text(error).font(.footnote).foregroundStyle(Theme.danger)
            }
            TextField("名称", text: $formName, prompt: Text("如：工作、个人"))
            if engine == .codex && editing?.builtIn != true {
                Toggle("共享会话历史", isOn: $formSharedHome)
            }
            if editing?.builtIn != true {
                DisclosureGroup("高级选项", isExpanded: $showAdvanced) {
                    TextField(engine == .codex ? (formSharedHome ? "凭证目录" : "CODEX_HOME") : "配置目录", text: $formConfigDir, prompt: Text("留空自动管理"))
                    if engine == .codex && formSharedHome {
                        TextField("主目录", text: $formMainDir, prompt: Text("默认 ~/.codex"))
                    }
                }
            }
            Section {
                Button(busy ? "保存中…" : "保存") {
                    Task { await saveForm(engine: engine, editing: editing) }
                }
                .disabled(busy || formName.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .formStyle(.grouped)
    }

    private func authBody(account: CliAccountView) -> some View {
        Form {
            if let error {
                Text(error).font(.footnote).foregroundStyle(Theme.danger)
            }
            if account.engine == .codex {
                Picker("方式", selection: $codexMethod) {
                    Text("设备码").tag(CliAuthMethod.device)
                    Text("API Key").tag(CliAuthMethod.apikey)
                    if isCurrentDevice { Text("本机浏览器").tag(CliAuthMethod.browser) }
                }
                .pickerStyle(.segmented)
                .onChange(of: codexMethod) { _, _ in
                    Task { await cancelActiveFlow() }
                    flow = nil
                }
            } else if account.engine == .claude {
                Picker("账号类型", selection: $claudeType) {
                    Text("Claude 订阅").tag("sub")
                    Text("Anthropic Console").tag("console")
                }
                .pickerStyle(.segmented)
                .onChange(of: claudeType) { _, _ in
                    Task { await cancelActiveFlow() }
                    flow = nil
                }
            }

            if flow == nil {
                Button(account.engine == .agy ? "使用 Google 登录" : "开始登录") {
                    Task {
                        let method: CliAuthMethod = account.engine == .codex ? codexMethod : .oauth
                        await startAuth(account: account, method: method, claudeType: account.engine == .claude ? claudeType : nil)
                    }
                }
                .disabled(busy)
            }

            if let flow {
                if let urlStr = flow.url, let url = URL(string: urlStr) {
                    Button {
                        openURL(url)
                    } label: {
                        Label("打开登录页面", systemImage: "safari")
                    }
                }
                if let code = flow.userCode, !code.isEmpty {
                    HStack {
                        Text(code).font(.title2.monospaced().bold())
                        Spacer()
                        Button(copied ? "已复制" : "复制") {
                            copyToPasteboard(code)
                            copied = true
                        }
                    }
                }
                if flow.phase == .codeInput {
                    if flow.method == .apikey {
                        SecureField("API Key", text: $authInput, prompt: Text("sk-..."))
                    } else {
                        TextField(account.engine == .agy ? "授权码或回调链接" : "授权码", text: $authInput, prompt: Text("粘贴到此处"))
                    }
                    Button(busy ? "验证中…" : "提交") {
                        Task { await submitAuth(flowId: flow.flowId) }
                    }
                    .disabled(busy || authInput.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                } else if flow.phase == .starting || flow.phase == .submitting || flow.phase == .deviceCode || flow.phase == .browser {
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text(flow.phase == .starting ? "正在连接电脑…" : flow.phase == .submitting ? "正在完成授权…" : "等待浏览器确认…")
                            .font(.footnote).foregroundStyle(Theme.muted)
                    }
                } else if flow.phase == .succeeded {
                    Label("登录成功", systemImage: "checkmark.circle.fill").foregroundStyle(Theme.brand)
                    Button("完成") { self.flow = nil; route = .list }
                } else if flow.phase == .failed || flow.phase == .cancelled {
                    if let msg = flow.error { Text(msg).font(.footnote).foregroundStyle(Theme.danger) }
                    Button("重试") { self.flow = nil }
                }
            }
        }
        .formStyle(.grouped)
    }

    private func openForm(engine: CliEngine, editing: CliAccountView?) {
        error = nil
        formName = editing?.name ?? ""
        formSharedHome = editing?.sharedHome ?? (engine == .codex)
        formConfigDir = ""
        formMainDir = ""
        showAdvanced = false
        route = .form(engine: engine, editing: editing)
    }

    private func openAuth(_ account: CliAccountView) {
        error = nil
        flow = nil
        authInput = ""
        copied = false
        codexMethod = .device
        claudeType = "sub"
        route = .auth(account: account)
    }

    private func refresh(probe: Bool) async {
        probing = true
        defer { probing = false }
        do {
            let next = probe ? try await client.cliProbeAccounts(deviceId: deviceId, includeQuota: true) : try await client.cliAccounts(deviceId: deviceId)
            accounts = next
            onAccountsChange?(next)
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func saveForm(engine: CliEngine, editing: CliAccountView?) async {
        busy = true; defer { busy = false }
        let input = CliAccountUpsertInput(
            id: editing?.id,
            engine: engine,
            name: formName.trimmingCharacters(in: .whitespacesAndNewlines),
            sharedHome: engine == .codex ? formSharedHome : nil,
            configDir: formConfigDir.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty,
            mainDir: engine == .codex ? formMainDir.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty : nil
        )
        do {
            let saved = try await client.cliUpsertAccount(deviceId: deviceId, input: input)
            await refresh(probe: false)
            if editing == nil && saved.status != .ok { openAuth(saved) } else { route = .list }
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func setDefault(_ acc: CliAccountView) async {
        busy = true; defer { busy = false }
        do {
            try await client.cliSetDefaultAccount(deviceId: deviceId, id: acc.id)
            await refresh(probe: false)
        } catch { self.error = error.localizedDescription }
    }

    private func remove(_ acc: CliAccountView) async {
        busy = true; defer { busy = false }
        do {
            try await client.cliRemoveAccount(deviceId: deviceId, id: acc.id)
            await refresh(probe: false)
        } catch { self.error = error.localizedDescription }
    }

    private func applyFlow(_ updated: CliAuthFlowView) {
        if let curr = flow, curr.flowId == updated.flowId, curr.updatedAt > updated.updatedAt { return }
        flow = updated
        if updated.phase == .succeeded {
            expectedFlow = nil
            Task { await refresh(probe: false) }
        } else if updated.isTerminal {
            expectedFlow = nil
        }
    }

    private func startAuth(account: CliAccountView, method: CliAuthMethod, claudeType: String?) async {
        busy = true; defer { busy = false }
        await cancelActiveFlow()
        let fid = UUID().uuidString
        expectedFlow = (accountId: account.id, flowId: fid)
        do {
            let started = try await client.cliAuthStart(deviceId: deviceId, flowId: fid, accountId: account.id, method: method, claudeType: claudeType)
            guard expectedFlow?.flowId == fid else { return }
            applyFlow(started)
            error = nil
            // When opened outside CliAgentsModel's live stream, poll the flow endpoint by flowId.
            if model == nil && !started.isTerminal {
                let targetAccountId = account.id
                pollTask?.cancel()
                pollTask = Task {
                    for _ in 0..<200 {
                        try? await Task.sleep(for: .milliseconds(1500))
                        guard !Task.isCancelled, expectedFlow?.flowId == fid else { return }
                        let fetched = try? await client.cliAuthFlow(deviceId: deviceId, flowId: fid)
                        guard !Task.isCancelled, expectedFlow?.flowId == fid else { return }
                        if let latest = fetched, latest.accountId == targetAccountId {
                            applyFlow(latest)
                            if latest.isTerminal { return }
                        }
                    }
                    guard !Task.isCancelled, expectedFlow?.flowId == fid else { return }
                    expectedFlow = nil
                    error = "登录状态轮询超时，请重试"
                }
            }
        } catch {
            if expectedFlow?.flowId == fid { expectedFlow = nil }
            self.error = error.localizedDescription
        }
    }

    private func submitAuth(flowId: String) async {
        guard expectedFlow?.flowId == flowId else { return }
        busy = true; defer { busy = false }
        do {
            let updated = try await client.cliAuthSubmit(deviceId: deviceId, flowId: flowId, value: authInput.trimmingCharacters(in: .whitespacesAndNewlines))
            guard expectedFlow?.flowId == flowId && updated.flowId == flowId else { return }
            authInput = ""
            applyFlow(updated)
        } catch {
            guard expectedFlow?.flowId == flowId else { return }
            self.error = error.localizedDescription
        }
    }

    private func cancelActiveFlow() async {
        pollTask?.cancel()
        pollTask = nil
        guard let fid = expectedFlow?.flowId else { return }
        expectedFlow = nil
        try? await client.cliAuthCancel(deviceId: deviceId, flowId: fid)
    }

    private func cancelAndDismiss() {
        Task { await cancelActiveFlow() }
        dismiss()
    }

    private func copyToPasteboard(_ value: String) {
        #if os(macOS)
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(value, forType: .string)
        #elseif os(iOS)
        UIPasteboard.general.string = value
        #endif
    }
}

func cliAccountQuotaSummary(_ weekly: [CliAccountWeeklyWindow]?) -> String {
    guard let weekly, !weekly.isEmpty else { return "" }
    let fresh = weekly.filter(\.isFresh)
    guard !fresh.isEmpty else { return "" }
    let multi = fresh.count > 1
    let parts = fresh.map { win -> String in
        let rem = Int(max(0, min(100, 100 - win.usedPercent)).rounded())
        let label = multi && (win.provider?.isEmpty == false) ? "\(win.provider!) " : ""
        return rem == 0 ? "\(label)已用尽" : "\(label)余\(rem)%"
    }
    return " · " + parts.joined(separator: "/")
}

private extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}

struct AgentInspectorAccountRow: View {
    let model: CliAgentsModel
    let session: CliSession
    var cardStyle = false
    @State private var managing = false
    @State private var confirmBusy: CliAccountView?
    @State private var confirmBusyReason: String?
    @State private var confirmBusyStartOpId: String?
    @State private var switchError: String?

    private var list: [CliAccountView] {
        model.accounts(for: session.deviceId, engine: session.engine)
    }

    private var active: CliAccountView? {
        resolveCliAccount(list, engine: session.engine, preferredId: model.workbenchMeta[session.key]?.activeAccountId ?? session.accountId)
    }

    private var supportsAccounts: Bool {
        model.device(session.deviceId)?.cliAgents?.features.contains("accounts") == true
    }

    private var accountMenu: some View {
        Menu {
            ForEach(list) { acc in
                let selected = active?.id == acc.id
                let quotaSuffix = cliAccountQuotaSummary(acc.weekly)
                let stSuffix = cliAccountStatusLabel(acc.status).map { " · \($0.text)" } ?? ""
                Button {
                    Task { await performSwitch(acc, forceStop: false) }
                } label: {
                    let label = acc.name + (acc.isDefault ? " (默认)" : "") + stSuffix + quotaSuffix
                    if selected { Label(label, systemImage: "checkmark") } else { Text(label) }
                }
            }
            Divider()
            Button { managing = true } label: { Label("管理账号…", systemImage: "key") }
        } label: {
            if cardStyle {
                Text("切换")
                    .font(Theme.font(11.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            } else {
                Text("切换")
                    .font(.caption)
            }
        }
        #if os(macOS)
        .menuStyle(.borderlessButton)
        #endif
        .fixedSize()
    }

    var body: some View {
        if list.count > 1 && supportsAccounts {
            VStack(alignment: .leading, spacing: 4) {
                if cardStyle {
                    HStack(spacing: 8) {
                        Image(systemName: "key")
                            .font(.system(size: 13.5))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .frame(width: 16, alignment: .center)
                        Text("账号")
                            .font(Theme.font(13))
                            .foregroundStyle(Theme.nexAgentInk)
                        Spacer(minLength: 8)
                        Text(active?.name ?? "默认")
                            .font(Theme.font(13, weight: .medium))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        accountMenu
                    }
                    .frame(minHeight: 31)
                } else {
                    HStack(spacing: 6) {
                        Text("账号").font(.caption).foregroundStyle(Theme.nexAgentMuted).frame(width: 56, alignment: .leading)
                        Text(active?.name ?? "默认")
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(1)
                        Spacer(minLength: 0)
                        accountMenu
                    }
                }
                if let switchError {
                    Text(switchError)
                        .font(.caption2)
                        .foregroundStyle(Theme.danger)
                        .padding(.leading, cardStyle ? 24 : 62)
                }
            }
            .sheet(isPresented: $managing) {
                if let dev = model.device(session.deviceId) {
                    CliAccountManagerSheet(client: model.currentClient(), deviceId: dev.id, deviceName: dev.name, model: model)
                }
            }
            .alert(
                "切换账号",
                isPresented: Binding(get: { confirmBusy != nil }, set: { if !$0 { confirmBusy = nil } }),
                presenting: confirmBusy
            ) { acc in
                Button("取消", role: .cancel) {
                    confirmBusyReason = nil
                    confirmBusyStartOpId = nil
                }
                Button(confirmBusyReason == "handoff_start_unknown" ? "放弃并切换" : "停止并切换") {
                    let opId = confirmBusyStartOpId
                    confirmBusyReason = nil
                    confirmBusyStartOpId = nil
                    Task { await performSwitch(acc, forceStop: true, expectedStartOpId: opId) }
                }
            } message: { acc in
                Text(confirmBusyReason == "handoff_start_unknown"
                     ? "上次切换的启动结果待确认，放弃并切换到「\(acc.name)」？待发消息将保留，若原进程稍后启动将自动停止并隐藏。"
                     : "停止当前回复并切换到「\(acc.name)」？")
            }
        }
    }

    private func performSwitch(_ acc: CliAccountView, forceStop: Bool, expectedStartOpId: String? = nil) async {
        switchError = nil
        do {
            _ = try await model.switchAccount(key: session.key, accountId: acc.id, forceStop: forceStop, expectedStartOpId: expectedStartOpId)
        } catch let err as CoreError {
            let msg = err.message
            let isUnknownStart = msg == "handoff_start_unknown" || msg.hasPrefix("handoff_start_unknown:")
            let nextOpId: String? = msg.hasPrefix("handoff_start_unknown:") ? {
                let s = String(msg.dropFirst("handoff_start_unknown:".count))
                return s.isEmpty ? nil : s
            }() : nil
            if err.code == "busy" && ((msg == "session_busy" && !forceStop) || (isUnknownStart && (!forceStop || nextOpId != expectedStartOpId))) {
                confirmBusyReason = isUnknownStart ? "handoff_start_unknown" : "session_busy"
                confirmBusyStartOpId = nextOpId
                confirmBusy = acc
            } else {
                if expectedStartOpId != nil {
                    confirmBusy = nil
                    confirmBusyReason = nil
                    confirmBusyStartOpId = nil
                    await model.refresh()
                }
                switchError = err.message
            }
        } catch {
            switchError = error.localizedDescription
        }
    }
}
