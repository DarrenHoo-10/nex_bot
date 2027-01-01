import SwiftUI
import Observation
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
    case .pi: "Pi"
    case .zcode: "ZCode"
    }
}

func cliAccountStatusLabel(_ account: CliAccountView) -> (text: String, color: Color)? {
    // An API account has nothing to sign in to: its check only says what went wrong.
    if account.api != nil, account.status != .ok, let detail = account.statusDetail {
        return (detail, account.status == .conflict ? Theme.danger : Theme.approval)
    }
    if account.agyPool != nil {
        guard let st = CliAgyPool.status(for: account) else { return nil }
        return (st.label, st.tone == .danger ? Theme.danger : Theme.approval)
    }
    return switch account.status {
    case .ok: nil
    case .unauth: ("未登录", Theme.approval)
    case .missing: ("目录缺失", Theme.approval)
    case .conflict: ("配置冲突", Theme.danger)
    case .unknown: ("待检测", Theme.muted)
    }
}

func cliAccountProviderLabel(_ raw: String?) -> String? {
    guard let raw else { return nil }
    let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return nil }
    let lower = trimmed.lowercased()
    if lower == "claude and gpt" || lower == "claude and gpt models" {
        return "Claude / GPT"
    }
    if lower == "gemini models" {
        return "Gemini"
    }
    if lower.hasSuffix(" models") {
        let stripped = String(trimmed.dropLast(" models".count)).trimmingCharacters(in: .whitespacesAndNewlines)
        if !stripped.isEmpty { return stripped }
    }
    return trimmed
}

func cliAccountDefaultBadge(_ acc: CliAccountView) -> String? {
    guard acc.isDefault else { return nil }
    return acc.name.trimmingCharacters(in: .whitespacesAndNewlines) == "默认" ? "当前默认" : "默认"
}

private let savedAccountsKey = "nexagent.new-session.accounts"

/// The account last picked for each computer and CLI, by `<device>\n<engine>`. Absent means the computer's default.
func savedCliAccounts() -> [String: String] {
    (UserDefaults.standard.dictionary(forKey: savedAccountsKey) as? [String: String]) ?? [:]
}

func saveCliAccount(_ id: String?, deviceId: String, engine: CliEngine) {
    var saved = savedCliAccounts()
    saved["\(deviceId)\n\(engine.rawValue)"] = id
    UserDefaults.standard.set(saved, forKey: savedAccountsKey)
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
            Grid(alignment: .leading, horizontalSpacing: 8, verticalSpacing: compact ? 3 : 4) {
                ForEach(Array(weekly.enumerated()), id: \.offset) { _, win in
                    let used = max(0, min(100, win.usedPercent))
                    let remaining = Int((100 - used).rounded())
                    let fresh = win.isFresh
                    let barColor: Color = !fresh
                        ? Theme.muted.opacity(0.42)
                        : (used >= 100 ? Theme.danger : (used >= 80 ? Theme.approval : Theme.success))
                    let valueColor: Color = !fresh
                        ? Theme.muted
                        : (used >= 100 ? Theme.danger : (used >= 80 ? Theme.approval : Theme.nexAgentMuted))
                    let label = (multi ? cliAccountProviderLabel(win.provider) : nil) ?? "周剩余"
                    let valueText = used >= 100 ? "已用尽" : "\(remaining)%"
                    GridRow {
                        Text(label)
                            .font(Theme.font(compact ? 10.5 : 11))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .gridColumnAlignment(.leading)
                        GeometryReader { geo in
                            ZStack(alignment: .leading) {
                                Capsule().fill(Theme.nexAgentInk.opacity(0.09))
                                if remaining > 0 {
                                    Capsule().fill(barColor)
                                        .frame(width: max(4, geo.size.width * CGFloat(remaining) / 100))
                                }
                            }
                        }
                        .frame(minWidth: 48, maxWidth: .infinity)
                        .frame(height: compact ? 4.5 : 5)
                        Text(valueText)
                            .font(Theme.font(compact ? 10.5 : 11, weight: used >= 80 ? .semibold : .medium).monospacedDigit())
                            .foregroundStyle(valueColor)
                            .lineLimit(1)
                            .gridColumnAlignment(.trailing)
                    }
                    .accessibilityElement(children: .ignore)
                    .accessibilityLabel("\(label) \(used >= 100 ? "已用尽" : "剩余 \(remaining)%")")
                }
            }
        } else if !compact {
            Text("周额度 —")
                .font(Theme.font(11))
                .foregroundStyle(Theme.muted)
        }
    }
}

struct CliAccountOptionRow: View {
    let account: CliAccountView
    let selected: Bool
    let onSelect: () -> Void

    var body: some View {
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let defaultBadge = cliAccountDefaultBadge(account)
        let statusBadge = cliAccountStatusLabel(account)
        let hasQuota = account.api != nil || account.agyPool != nil || account.weekly?.isEmpty == false
        Button(action: onSelect) {
            HStack(alignment: hasQuota ? .top : .center, spacing: 10) {
                VStack(alignment: .leading, spacing: 5) {
                    HStack(spacing: 5) {
                        Text(account.name)
                            .font(Theme.font(13.5, weight: selected ? .semibold : .medium))
                            .foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(1)
                            .truncationMode(.tail)
                        if let defaultBadge {
                            Text(defaultBadge)
                                .font(Theme.font(10, weight: .semibold))
                                .foregroundStyle(selected ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                                .padding(.horizontal, 5.5)
                                .padding(.vertical, 1.5)
                                .background(selected ? Theme.nexAgentSurface : Theme.nexAgentInset, in: Capsule())
                                .fixedSize()
                        }
                        if let statusBadge {
                            Text(statusBadge.text)
                                .font(Theme.font(10, weight: .semibold))
                                .foregroundStyle(statusBadge.color)
                                .padding(.horizontal, 5.5)
                                .padding(.vertical, 1.5)
                                .background(statusBadge.color.opacity(0.13), in: Capsule())
                                .fixedSize()
                        }
                    }
                    if let api = account.api {
                        Text(api.summary)
                            .font(Theme.font(11))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    } else if let pool = account.agyPool {
                        Text(pool.host)
                            .font(Theme.font(11))
                            .foregroundStyle(Theme.nexAgentMuted)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    } else if hasQuota {
                        CliAccountWeeklyQuotaView(weekly: account.weekly, compact: true)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                if selected {
                    Image(systemName: "checkmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentAccent)
                        .padding(.top, hasQuota ? 2 : 0)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, hasQuota ? 8 : 9)
            .frame(minHeight: 38, alignment: .leading)
            .background(selected ? Theme.nexAgentSoft.opacity(0.55) : Color.clear, in: shape)
            .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.row))
        .toneGlideItem(id: account.id, suppressed: selected)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// Single-purpose tool picker popover for New Session.
/// Selecting an engine applies it immediately using its default/saved account;
/// account switching lives in its own adjacent trigger (`CliAccountSwitchPopover`).
struct AgentHarnessPicker: View {
    let startable: [CliEngine]
    let installedEngines: [CliEngine]
    let selectedEngine: CliEngine
    let accountsForEngine: (CliEngine) -> [CliAccountView]
    let preferredAccountId: (CliEngine) -> String?
    let agyNeedsUpdate: Bool
    let missingPickable: Bool
    let supportsAccounts: Bool
    var popoverWidth: CGFloat = 296
    let onSelectEngine: @MainActor (CliEngine) -> Void
    let onManageAccounts: @MainActor () -> Void

    @State private var openManageOnDisappear = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("运行工具")
                    .font(Theme.font(12, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentMuted)
                Spacer(minLength: 4)
            }
            .padding(.horizontal, 12)
            .padding(.top, 10)
            .padding(.bottom, 6)

            Divider().overlay(Theme.nexAgentBorder).padding(.horizontal, 10)

            PopoverAdaptiveScroll(maxHeight: 300) {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(startable, id: \.self) { e in
                        engineRow(e)
                    }
                }
                .padding(.horizontal, 6)
                .padding(.vertical, 6)
                .toneGlideContainer(fill: Theme.nexAgentInset, cornerRadius: ToneRadius.md)
            }

            if supportsAccounts {
                Divider().overlay(Theme.nexAgentBorder).padding(.horizontal, 10)
                Button {
                    openManageOnDisappear = true
                    dismiss()
                } label: {
                    HStack(spacing: 7) {
                        Image(systemName: "key")
                            .font(.system(size: 12.5, weight: .medium))
                        Text("管理账号与 API…")
                            .font(Theme.font(13, weight: .medium))
                        Spacer(minLength: 0)
                    }
                    .foregroundStyle(Theme.nexAgentMuted)
                    .padding(.horizontal, 10)
                    .frame(minHeight: 36)
                    .contentShape(Rectangle())
                }
                .buttonStyle(TonePressStyle(.row))
                .padding(.horizontal, 6)
                .padding(.vertical, 4)
            }
        }
        .frame(width: popoverWidth, alignment: .leading)
        .background(Theme.nexAgentSurface)
        #if os(iOS)
        .presentationCompactAdaptation(.popover)
        #else
        .focusable()
        .focusEffectDisabled()
        .onKeyPress(.escape) {
            dismiss()
            return .handled
        }
        #endif
        .onDisappear {
            guard openManageOnDisappear else { return }
            openManageOnDisappear = false
            let open = onManageAccounts
            #if os(iOS)
            Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(80))
                open()
            }
            #else
            Task { @MainActor in
                open()
            }
            #endif
        }
    }

    private func engineRow(_ e: CliEngine) -> some View {
        let installed = installedEngines.contains(e)
        let accList = installed ? accountsForEngine(e) : []
        let resolved = !accList.isEmpty ? resolveCliAccount(accList, engine: e, preferredId: preferredAccountId(e)) : nil
        let isSelected = e == selectedEngine && installed
        let unavailableReason: String? = installed ? nil : (e == .agy && agyNeedsUpdate ? "需要更新" : missingPickable ? "未安装" : "不可用")
        let disabled = !installed && !missingPickable
        let shape = RoundedRectangle(cornerRadius: ToneRadius.md, style: .continuous)
        let statusBadge = resolved.flatMap { cliAccountStatusLabel($0) }
        let subtitle: (text: String, color: Color)? = {
            if let unavailableReason { return (unavailableReason, Theme.nexAgentMuted) }
            if let statusBadge {
                let text = (accList.count > 1 && resolved != nil) ? "\(resolved?.name ?? "") · \(statusBadge.text)" : statusBadge.text
                return (text, statusBadge.color)
            }
            if accList.count > 1, let resolved {
                let prefix = resolved.isDefault ? "默认账号" : "当前账号"
                return ("\(prefix)：\(resolved.name)", Theme.nexAgentMuted)
            }
            return nil
        }()

        return Button {
            onSelectEngine(e)
        } label: {
            HStack(spacing: 10) {
                AgentEngineIcon(engine: e, tone: installed ? .idle : .offline, size: 22, showStatusDot: false)
                VStack(alignment: .leading, spacing: 1.5) {
                    Text(cliAccountEngineLabel(e))
                        .font(Theme.font(13.5, weight: isSelected ? .semibold : .medium))
                        .foregroundStyle(installed ? Theme.nexAgentInk : Theme.nexAgentMuted)
                        .lineLimit(1)
                    if let subtitle {
                        Text(subtitle.text)
                            .font(Theme.font(11.5))
                            .foregroundStyle(subtitle.color)
                            .lineLimit(1)
                            .truncationMode(.tail)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                if isSelected {
                    Image(systemName: "checkmark")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Theme.nexAgentAccent)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 7)
            .frame(minHeight: 40)
            .background(isSelected ? Theme.nexAgentSoft.opacity(0.55) : Color.clear, in: shape)
            .contentShape(shape)
        }
        .buttonStyle(TonePressStyle(.row))
        .disabled(disabled)
        .opacity(disabled ? 0.55 : 1)
        .toneGlideItem(id: e, suppressed: disabled || isSelected)
        .accessibilityAddTraits(isSelected ? .isSelected : [])
    }
}

/// Standalone account switcher popover used from both New Session and the session inspector.
struct CliAccountSwitchPopover: View {
    let engine: CliEngine
    let accounts: [CliAccountView]
    let activeAccountId: String?
    var title: String = "切换账号"
    var popoverWidth: CGFloat = 316
    let onSelect: @MainActor (CliAccountView) -> Void
    let onManageAccounts: @MainActor () -> Void

    @State private var openManageOnDisappear = false
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                AgentEngineIcon(engine: engine, tone: .idle, size: 18, showStatusDot: false)
                Text(title)
                    .font(Theme.font(13, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
                Spacer(minLength: 4)
                Text("\(accounts.count) 个账号")
                    .font(Theme.font(11).monospacedDigit())
                    .foregroundStyle(Theme.nexAgentMuted)
            }
            .padding(.horizontal, 12)
            .padding(.top, 10)
            .padding(.bottom, 6)

            Divider().overlay(Theme.nexAgentBorder).padding(.horizontal, 10)

            PopoverAdaptiveScroll(maxHeight: 300) {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(accounts) { acc in
                        CliAccountOptionRow(account: acc, selected: activeAccountId == acc.id) {
                            dismiss()
                            onSelect(acc)
                        }
                    }
                }
                .padding(.horizontal, 6)
                .padding(.vertical, 6)
                .toneGlideContainer(fill: Theme.nexAgentInset, cornerRadius: ToneRadius.md)
            }

            Divider().overlay(Theme.nexAgentBorder).padding(.horizontal, 10)
            Button {
                openManageOnDisappear = true
                dismiss()
            } label: {
                HStack(spacing: 7) {
                    Image(systemName: "key")
                        .font(.system(size: 12.5, weight: .medium))
                    Text("管理账号与 API…")
                        .font(Theme.font(13, weight: .medium))
                    Spacer(minLength: 0)
                }
                .foregroundStyle(Theme.nexAgentMuted)
                .padding(.horizontal, 10)
                .frame(minHeight: 36)
                .contentShape(Rectangle())
            }
            .buttonStyle(TonePressStyle(.row))
            .padding(.horizontal, 6)
            .padding(.vertical, 4)
        }
        .frame(width: popoverWidth, alignment: .leading)
        .background(Theme.nexAgentSurface)
        #if os(iOS)
        .presentationCompactAdaptation(.popover)
        #else
        .focusable()
        .focusEffectDisabled()
        .onKeyPress(.escape) {
            dismiss()
            return .handled
        }
        #endif
        .onDisappear {
            guard openManageOnDisappear else { return }
            openManageOnDisappear = false
            let open = onManageAccounts
            #if os(iOS)
            Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(80))
                open()
            }
            #else
            Task { @MainActor in
                open()
            }
            #endif
        }
    }
}

/// Shared account-switch state & busy-session confirmation coordinator for both
/// `AgentComposer` (model popover) and `AgentInspectorAccountRow` (session overview card).
@MainActor @Observable
final class CliAccountSwitchController {
    var managing = false
    var confirmBusy: CliAccountView?
    var confirmBusyReason: String?
    var confirmBusyStartOpId: String?
    var switchError: String?

    func switchAccount(
        model: CliAgentsModel,
        sessionKey: CliSessionKey,
        to acc: CliAccountView,
        forceStop: Bool = false,
        expectedStartOpId: String? = nil,
        onError: (@MainActor (String) -> Void)? = nil
    ) async {
        switchError = nil
        do {
            _ = try await model.switchAccount(key: sessionKey, accountId: acc.id, forceStop: forceStop, expectedStartOpId: expectedStartOpId)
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
                onError?(err.message)
            }
        } catch {
            switchError = error.localizedDescription
            onError?(error.localizedDescription)
        }
    }
}

struct CliAccountSwitchDialogsModifier: ViewModifier {
    @Bindable var controller: CliAccountSwitchController
    let model: CliAgentsModel
    let session: CliSession
    var onError: (@MainActor (String) -> Void)? = nil

    func body(content: Content) -> some View {
        content
            .sheet(isPresented: $controller.managing) {
                if let dev = model.device(session.deviceId) {
                    CliAccountManagerSheet(client: model.currentClient, deviceId: dev.id, deviceName: dev.name, model: model)
                }
            }
            .alert(
                "切换账号",
                isPresented: Binding(get: { controller.confirmBusy != nil }, set: { if !$0 { controller.confirmBusy = nil } }),
                presenting: controller.confirmBusy
            ) { acc in
                Button("取消", role: .cancel) {
                    controller.confirmBusyReason = nil
                    controller.confirmBusyStartOpId = nil
                }
                Button(controller.confirmBusyReason == "handoff_start_unknown" ? "放弃并切换" : "停止并切换") {
                    let opId = controller.confirmBusyStartOpId
                    controller.confirmBusyReason = nil
                    controller.confirmBusyStartOpId = nil
                    Task {
                        await controller.switchAccount(
                            model: model,
                            sessionKey: session.key,
                            to: acc,
                            forceStop: true,
                            expectedStartOpId: opId,
                            onError: onError
                        )
                    }
                }
            } message: { acc in
                Text(controller.confirmBusyReason == "handoff_start_unknown"
                     ? "上次切换的启动结果待确认，放弃并切换到「\(acc.name)」？待发消息将保留，若原进程稍后启动将自动停止并隐藏。"
                     : "停止当前回复并切换到「\(acc.name)」？")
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
    var embedded: Bool = false
    var refreshToken: Int = 0
    var onSubRouteChange: ((Bool) -> Void)? = nil
    var onAccountsChange: (([CliAccountView]) -> Void)? = nil

    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL

    private enum Route {
        case list
        case form(engine: CliEngine, editing: CliAccountView?)
        case pool(editing: CliAccountView?)
        case auth(account: CliAccountView)
        case shell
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
    @State private var formUsesApi = false
    @State private var formBaseUrl = ""
    @State private var formKey = ""
    @State private var formModel = ""
    @State private var formTeam = false
    @State private var support = (api: false, shell: false, pool: false)

    // Account pool state
    @State private var poolImport: CliAgyPoolLocalImport?
    @State private var poolImportGeneration = 0
    @State private var sheetActive = true
    @State private var poolName = ""
    @State private var poolUrl = ""
    @State private var poolCode = ""
    @State private var poolTeam = true
    @State private var poolNameEdited = false
    @State private var poolConnector = CliAgyPoolConnector()

    // Shell alias import
    @State private var shellImports: [CliShellImport]?
    @State private var shellPicked: Set<String> = []

    // Auth fields
    @State private var codexMethod: CliAuthMethod = .device
    @State private var claudeType = "sub"
    @State private var flow: CliAuthFlowView?
    @State private var expectedFlow: (accountId: String, flowId: String)?
    @State private var pollTask: Task<Void, Never>?
    @State private var authInput = ""
    @State private var copied = false

    private var isListRoute: Bool {
        if case .list = route { return true }
        return false
    }

    @ViewBuilder
    private var routedContent: some View {
        switch route {
        case .list:
            listBody
        case .form(let engine, let editing):
            formBody(engine: engine, editing: editing)
        case .pool(let editing):
            poolBody(editing: editing)
        case .auth(let account):
            authBody(account: account)
        case .shell:
            shellBody
        }
    }

    var body: some View {
        Group {
            if embedded {
                VStack(spacing: 0) {
                    if !isListRoute {
                        HStack(spacing: 8) {
                            Button {
                                backToList()
                            } label: {
                                Label("返回账号列表", systemImage: "chevron.left")
                                    .font(.subheadline.weight(.medium))
                            }
                            .buttonStyle(.plain)
                            Spacer()
                            Text(navigationTitle)
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(Theme.muted)
                                .lineLimit(1)
                        }
                        .padding(.horizontal, 16)
                        .padding(.vertical, 10)
                        Divider()
                    }
                    routedContent
                }
            } else {
                NavigationStack {
                    routedContent
                        .navigationTitle(navigationTitle)
                        #if os(iOS)
                        .navigationBarTitleDisplayMode(.inline)
                        #endif
                        .toolbar {
                            ToolbarItem(placement: .cancellationAction) {
                                if isListRoute {
                                    Button("关闭") { cancelAndDismiss() }
                                } else {
                                    Button("返回") { backToList() }
                                }
                            }
                            if isListRoute {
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
            }
        }
        .onChange(of: refreshToken) { _, newValue in
            guard embedded, newValue > 0 else { return }
            Task { await refresh(probe: true) }
        }
        .onChange(of: isListRoute) { _, inList in
            onSubRouteChange?(!inList)
        }
        .task {
            if let known = try? await client.cliAccountSupport(deviceId: deviceId) {
                support = known
                if known.pool {
                    Task { await refreshPoolImport() }
                }
            }
            await refresh(probe: true)
            if let initialAuthAccountId, let found = accounts.first(where: { $0.id == initialAuthAccountId }) {
                if found.api != nil {
                    openForm(engine: found.engine, editing: found)
                } else if found.agyPool != nil {
                    if CliAgyPool.action(for: found) == .loginLocal {
                        openAuth(defaultAgyAccount())
                    } else {
                        openPool(editing: found)
                    }
                } else {
                    openAuth(found)
                }
            }
        }
        .onChange(of: model?.activeAuthFlows) { _, flows in
            guard let expected = expectedFlow, let updated = flows?[expected.flowId] else { return }
            guard (updated.deviceId == nil || updated.deviceId == deviceId), updated.accountId == expected.accountId else { return }
            applyFlow(updated)
        }
        .onAppear {
            sheetActive = true
        }
        .onDisappear {
            sheetActive = false
            poolImportGeneration &+= 1
            poolConnector.cancel()
            poolCode = ""
            pollTask?.cancel()
            pollTask = nil
            Task { await cancelActiveFlow() }
        }
        .confirmationDialog(
            removeTarget.map { "移除「\($0.name)」？" } ?? "移除账号？",
            isPresented: Binding(get: { removeTarget != nil }, set: { if !$0 { removeTarget = nil } }),
            titleVisibility: .visible,
            presenting: removeTarget
        ) { target in
            Button("确认移除", role: .destructive) { Task { await remove(target) } }
            Button("取消", role: .cancel) {}
        } message: { target in
            Text(
                target.api != nil
                    ? "同时删除这台电脑上保存的 API Key，会话历史保留。"
                    : target.agyPool != nil
                        ? "同时删除这台电脑上保存的账号池令牌，不影响本机 agy-rotate 配置和会话历史。"
                        : "仅从 NexBot 移除该账号配置，不删除电脑本地文件与会话历史。"
            )
        }
    }

    private var navigationTitle: String {
        switch route {
        case .list: "\(deviceName) · 账号"
        case .form(let engine, let editing): editing != nil ? "编辑账号" : "添加 \(cliAccountEngineLabel(engine))"
        case .pool(let editing): editing.map { "编辑 \($0.name)" } ?? "接入账号池"
        case .auth(let account): "登录 \(account.name)"
        case .shell: "从终端 alias 导入"
        }
    }

    private var listBody: some View {
        List {
            if let error {
                Text(error).font(.footnote).foregroundStyle(Theme.danger)
            }
            if support.shell {
                Button { Task { await openShell() } } label: {
                    Label("从终端 alias 导入", systemImage: "terminal")
                }
            }
            if support.pool, poolImport?.available == true, let gatewayUrl = poolImport?.gatewayUrl, poolImport?.added != true {
                CliAgyPoolImportRow(
                    subtitle: CliAgyPool.displayHost(for: gatewayUrl),
                    busy: busy || poolConnector.isRunning
                ) {
                    startLocalPoolImport(gatewayUrl: gatewayUrl)
                }
            }
            if support.pool {
                Button { openPool(editing: nil) } label: {
                    Label("接入账号池", systemImage: "key")
                }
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
                    HStack(spacing: 6) {
                        AgentEngineIcon(engine: engine, tone: .idle, size: 17, showStatusDot: false)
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
        let poolAction = CliAgyPool.action(for: acc)
        let hasPrimaryAction = accountRowHasPrimaryAction(acc, poolAction: poolAction)
        return VStack(alignment: .leading, spacing: 6) {
            if hasPrimaryAction {
                ViewThatFits(in: .horizontal) {
                    HStack(spacing: 6) {
                        accountRowIdentity(acc)
                        Spacer(minLength: 6)
                        accountRowPrimaryAction(acc, poolAction: poolAction)
                        accountRowMenu(acc, poolAction: poolAction)
                    }
                    VStack(alignment: .leading, spacing: 6) {
                        HStack(spacing: 6) {
                            accountRowIdentity(acc)
                            Spacer(minLength: 6)
                            accountRowMenu(acc, poolAction: poolAction)
                        }
                        HStack(spacing: 8) {
                            accountRowPrimaryAction(acc, poolAction: poolAction)
                            Spacer(minLength: 0)
                        }
                    }
                }
            } else {
                HStack(spacing: 6) {
                    accountRowIdentity(acc)
                    Spacer(minLength: 6)
                    accountRowMenu(acc, poolAction: poolAction)
                }
            }
            if let api = acc.api {
                Text(api.keyHint.isEmpty ? api.summary : "\(api.summary) · Key …\(api.keyHint)")
                    .font(.caption).foregroundStyle(Theme.muted).lineLimit(1).truncationMode(.middle)
            } else if let pool = acc.agyPool {
                let parts = [pool.host, acc.statusDetail?.nilIfEmpty].compactMap { $0 }
                Text(parts.joined(separator: " · "))
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
                    .lineLimit(2)
                    .truncationMode(.middle)
            } else {
                if let detail = acc.statusDetail ?? (acc.dirLabel.isEmpty ? nil : acc.dirLabel) {
                    Text(detail).font(.caption).foregroundStyle(Theme.muted).lineLimit(1)
                }
                CliAccountWeeklyQuotaView(weekly: acc.weekly)
            }
        }
        .padding(.vertical, 3)
    }

    @ViewBuilder
    private func accountRowIdentity(_ acc: CliAccountView) -> some View {
        HStack(spacing: 6) {
            Text(acc.name)
                .font(.subheadline.weight(.medium))
                .lineLimit(1)
            if let defaultBadge = cliAccountDefaultBadge(acc) {
                Text(defaultBadge)
                    .font(.caption2.weight(.semibold))
                    .foregroundStyle(Theme.nexAgentAccent)
                    .padding(.horizontal, 6).padding(.vertical, 1.5)
                    .background(Theme.nexAgentSoft, in: Capsule())
                    .fixedSize()
            }
            if acc.api != nil {
                Text("API").font(.caption2).padding(.horizontal, 5).padding(.vertical, 1)
                    .background(Theme.wash, in: Capsule())
                    .fixedSize()
            }
            if acc.agyPool != nil {
                Text("账号池").font(.caption2).padding(.horizontal, 5).padding(.vertical, 1)
                    .background(Theme.wash, in: Capsule())
                    .fixedSize()
            }
            if acc.team == true && !acc.isDefault {
                Text("协作可用").font(.caption2).padding(.horizontal, 5).padding(.vertical, 1)
                    .background(Theme.wash, in: Capsule())
                    .fixedSize()
            }
            if acc.engine == .codex && acc.sharedHome && !acc.builtIn && acc.api == nil && acc.agyPool == nil {
                Text("共享会话").font(.caption2).padding(.horizontal, 5).padding(.vertical, 1)
                    .background(Theme.wash, in: Capsule())
                    .fixedSize()
            }
            if let st = cliAccountStatusLabel(acc) {
                Text(st.text).font(.caption2.weight(.semibold)).foregroundStyle(st.color)
                    .lineLimit(1)
                    .padding(.horizontal, 6).padding(.vertical, 1.5)
                    .background(st.color.opacity(0.12), in: Capsule())
            }
        }
    }

    private func accountRowHasPrimaryAction(_ acc: CliAccountView, poolAction: CliAgyPoolNextAction) -> Bool {
        if acc.agyPool != nil {
            return poolAction == .loginLocal || poolAction == .reconnect
        }
        return acc.status != .ok && acc.api == nil
    }

    @ViewBuilder
    private func accountRowPrimaryAction(_ acc: CliAccountView, poolAction: CliAgyPoolNextAction) -> some View {
        if acc.agyPool != nil {
            if poolAction == .loginLocal {
                Button { openAuth(defaultAgyAccount()) } label: {
                    Text("登录本机")
                        .font(Theme.font(11.5, weight: .semibold))
                        .foregroundStyle(Theme.primaryForeground)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(Theme.primary, in: Capsule())
                }
                .buttonStyle(.plain)
                .fixedSize()
            } else if poolAction == .reconnect {
                Button { openPool(editing: acc) } label: {
                    Text("重新接入")
                        .font(Theme.font(11.5, weight: .semibold))
                        .foregroundStyle(Theme.primaryForeground)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(Theme.primary, in: Capsule())
                }
                .buttonStyle(.plain)
                .fixedSize()
            }
        } else if acc.status != .ok && acc.api == nil {
            Button { openAuth(acc) } label: {
                Text("登录")
                    .font(Theme.font(11.5, weight: .semibold))
                    .foregroundStyle(Theme.primaryForeground)
                    .padding(.horizontal, 9)
                    .padding(.vertical, 4)
                    .background(Theme.primary, in: Capsule())
            }
            .buttonStyle(.plain)
            .fixedSize()
        }
    }

    @ViewBuilder
    private func accountRowMenu(_ acc: CliAccountView, poolAction: CliAgyPoolNextAction) -> some View {
        Menu {
            if !acc.isDefault {
                Button("设为默认") { Task { await setDefault(acc) } }
            }
            if acc.agyPool != nil {
                if poolAction == .loginLocal {
                    Button("登录本机") { openAuth(defaultAgyAccount()) }
                } else if poolAction == .reconnect {
                    Button("重新接入") { openPool(editing: acc) }
                }
            } else if acc.api == nil {
                Button(acc.status == .ok ? "重新登录" : "登录") { openAuth(acc) }
            }
            Button("编辑") {
                if acc.agyPool != nil {
                    openPool(editing: acc)
                } else {
                    openForm(engine: acc.engine, editing: acc)
                }
            }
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

    private func formBody(engine: CliEngine, editing: CliAccountView?) -> some View {
        Form {
            if let error {
                Text(error).font(.footnote).foregroundStyle(Theme.danger)
            }
            if editing == nil && support.api && engine != .agy {
                Picker("账号类型", selection: $formUsesApi) {
                    Text("原生登录").tag(false)
                    Text("API 配置").tag(true)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
            }
            if editing == nil && support.pool && engine == .agy {
                Picker("账号类型", selection: Binding(
                    get: { false },
                    set: { if $0 { openPool(editing: nil) } }
                )) {
                    Text("原生登录").tag(false)
                    Text("账号池").tag(true)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
            }
            TextField("名称", text: $formName, prompt: Text(formUsesApi ? "如：GLM、公司中转" : "如：工作、个人"))
            if formUsesApi {
                TextField("接口地址", text: $formBaseUrl, prompt: Text(engine == .codex ? "https://api.example.com/v1" : "https://api.example.com"))
                    .autocorrectionDisabled()
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    .keyboardType(.URL)
                    #endif
                SecureField("API Key", text: $formKey, prompt: Text(savedKeyPrompt(editing)))
                TextField("默认模型", text: $formModel, prompt: Text("选填"))
                    .autocorrectionDisabled()
                    #if os(iOS)
                    .textInputAutocapitalization(.never)
                    #endif
            }
            if support.api && editing?.isDefault != true {
                Toggle("允许协作使用", isOn: $formTeam)
            }
            if engine == .codex && !formUsesApi && editing?.builtIn != true {
                Toggle("共享会话历史", isOn: $formSharedHome)
            }
            if !formUsesApi && editing?.builtIn != true {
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

    private var shellBody: some View {
        List {
            if let error {
                Text(error).font(.footnote).foregroundStyle(Theme.danger)
            }
            if let shellImports {
                if shellImports.isEmpty {
                    Text("没有找到带接口地址和 Key 的 alias").font(.footnote).foregroundStyle(Theme.muted)
                }
                ForEach(shellImports) { entry in
                    Toggle(isOn: Binding(
                        get: { entry.added || shellPicked.contains(entry.id) },
                        set: { if $0 { shellPicked.insert(entry.id) } else { shellPicked.remove(entry.id) } }
                    )) {
                        HStack(spacing: 10) {
                            AgentEngineIcon(engine: entry.engine, tone: .idle, size: 20, showStatusDot: false)
                            VStack(alignment: .leading, spacing: 2) {
                                Text(entry.added ? "\(entry.name) · 已添加" : entry.name).font(.subheadline.weight(.medium))
                                Text(entry.keyHint.isEmpty ? entry.api.summary : "\(entry.api.summary) · Key …\(entry.keyHint)")
                                    .font(.caption).foregroundStyle(Theme.muted).lineLimit(1).truncationMode(.middle)
                            }
                        }
                    }
                    .disabled(entry.added || busy)
                }
                if !shellImports.isEmpty {
                    Button(busy ? "导入中…" : shellPicked.isEmpty ? "导入" : "导入 \(shellPicked.count) 个") {
                        Task { await importShell() }
                    }
                    .disabled(busy || shellPicked.isEmpty)
                }
            } else {
                Text("正在读取终端配置…").font(.footnote).foregroundStyle(Theme.muted)
            }
        }
    }

    private func openShell() async {
        error = nil
        shellImports = nil
        shellPicked = []
        route = .shell
        do {
            let found = try await client.cliScanShellAccounts(deviceId: deviceId)
            shellPicked = Set(found.filter { !$0.added }.map(\.id))
            shellImports = found
        } catch {
            shellImports = []
            self.error = error.localizedDescription
        }
    }

    private func importShell() async {
        busy = true; defer { busy = false }
        do {
            let next = try await client.cliImportShellAccounts(deviceId: deviceId, ids: Array(shellPicked))
            accounts = next
            onAccountsChange?(next)
            error = nil
            route = .list
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func savedKeyPrompt(_ editing: CliAccountView?) -> String {
        guard let api = editing?.api else { return "sk-..." }
        return api.keyHint.isEmpty ? "已保存，留空不改" : "已保存 …\(api.keyHint)，留空不改"
    }

    /// Adds a missing scheme for a bare domain host and drops the request path a copied address ends with; the CLIs add their own.
    private func tidiedBaseUrl(_ raw: String, engine: CliEngine) -> String {
        var value = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if value.wholeMatch(of: #/^(?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,63}(?::\d+)?(?:\/\S*)?$/#) != nil {
            value = "https://" + value
        }
        value = value.replacing(#/\/(chat\/completions|messages|models)\/?$/#.ignoresCase(), with: "")
        if engine == .claude { value = value.replacing(#/\/v1\/?$/#.ignoresCase(), with: "") }
        return value
    }

    private func apiUrlProblem(_ raw: String) -> String? {
        guard !raw.isEmpty else { return "请填写接口地址" }
        guard raw.firstMatch(of: #/[\s&|<>^%!"\r\n]/#) == nil else {
            return "接口地址包含不支持的字符"
        }
        guard let components = URLComponents(string: raw),
              let url = components.url,
              let scheme = url.scheme?.lowercased(),
              let host = (components.host ?? url.host())?.lowercased(),
              !host.isEmpty else {
            return "接口地址格式无效，须以 https:// 开头"
        }
        let isLocalhost = host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "[::1]"
        guard scheme == "https" || (scheme == "http" && isLocalhost) else {
            return "接口地址须以 https:// 开头（本地可用 http://localhost）"
        }
        guard components.user == nil, components.password == nil,
              components.query == nil, components.fragment == nil,
              url.user == nil, url.password == nil,
              url.query == nil, url.fragment == nil,
              !raw.contains("?"), !raw.contains("#") else {
            return "接口地址不能包含账号、查询参数或 #"
        }
        guard url.absoluteString.firstMatch(of: #/[\s&|<>^%!"\r\n]/#) == nil else {
            return "接口地址包含不支持的字符"
        }
        return nil
    }

    @ViewBuilder
    private func poolBody(editing: CliAccountView?) -> some View {
        if let progress = poolConnector.progress {
            CliAgyPoolProgressView(
                progress: progress,
                isRunning: poolConnector.isRunning,
                authBusy: busy,
                error: error,
                flow: flow,
                authInput: $authInput,
                onStartLocalLogin: {
                    Task { await startAuth(account: defaultAgyAccount(), method: .oauth, claudeType: nil) }
                },
                onOpenLoginUrl: { url in openURL(url) },
                onSubmitAuth: { flowId in
                    Task { await submitAuth(flowId: flowId) }
                },
                onRetryLogin: { flow = nil },
                onDone: { backToList() },
                onBackToForm: {
                    Task { await cancelActiveFlow() }
                    flow = nil
                    error = nil
                    poolConnector.backToForm()
                },
                onCancel: { backToList() },
                onRetry: {
                    error = nil
                    configurePoolConnector()
                    poolConnector.retry()
                }
            )
        } else {
            CliAgyPoolFormView(
                editing: editing,
                supportTeam: support.api || support.pool,
                poolImport: poolImport,
                busy: busy || poolConnector.isRunning,
                error: error,
                name: $poolName,
                poolUrl: $poolUrl,
                poolCode: $poolCode,
                team: $poolTeam,
                nameEdited: $poolNameEdited,
                onSwitchToNativeAgy: {
                    poolConnector.cancel()
                    poolCode = ""
                    openForm(engine: .agy, editing: nil)
                },
                onStartLocalImport: { gatewayUrl in
                    startLocalPoolImport(gatewayUrl: gatewayUrl)
                },
                onSubmit: {
                    Task { await submitPool(editing: editing) }
                }
            )
        }
    }

    private func defaultAgyAccount() -> CliAccountView {
        accounts.first(where: { $0.id == CliAgyPool.defaultAgyAccountId }) ?? CliAgyPool.defaultAgyAccountFallback()
    }

    private func configurePoolConnector() {
        let deps = CliAgyPoolConnectDependencies.live(
            client: client,
            deviceId: deviceId,
            supportsPool: support.pool,
            fallbackAccounts: { accounts },
            onAccountsUpdated: { next in
                guard sheetActive else { return }
                accounts = next
                onAccountsChange?(next)
            },
            onPoolImportUpdated: { next in
                guard sheetActive else { return }
                poolImportGeneration &+= 1
                poolImport = next
            }
        )
        poolConnector.configure(dependencies: deps) {
            poolCode = ""
        }
    }

    private func refreshPoolImport() async {
        poolImportGeneration &+= 1
        let generation = poolImportGeneration
        guard support.pool else {
            poolImport = nil
            return
        }
        if let scanned = try? await client.cliScanAgyPool(deviceId: deviceId),
           sheetActive,
           poolImportGeneration == generation {
            poolImport = scanned
        }
    }

    private func backToList() {
        poolConnector.cancel()
        poolCode = ""
        Task { await cancelActiveFlow() }
        flow = nil
        error = nil
        route = .list
    }

    private func openPool(editing: CliAccountView?) {
        poolConnector.cancel()
        Task { await cancelActiveFlow() }
        error = nil
        flow = nil
        authInput = ""
        poolNameEdited = editing != nil
        poolUrl = editing?.agyPool?.gatewayUrl ?? ""
        poolCode = ""
        poolName = editing?.name ?? ""
        poolTeam = editing.map { $0.team == true } ?? true
        route = .pool(editing: editing)
        Task { await refreshPoolImport() }
    }

    private func startLocalPoolImport(gatewayUrl: String) {
        let hostName = CliAgyPool.defaultName(for: gatewayUrl).nilIfEmpty ?? CliAgyPool.displayHost(for: gatewayUrl)
        let inPoolRoute: Bool = if case .pool = route { true } else { false }
        let trimmedName = (inPoolRoute && poolNameEdited ? poolName.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty : nil) ?? hostName
        let allowTeam = inPoolRoute ? poolTeam : true
        error = nil
        flow = nil
        authInput = ""
        poolUrl = gatewayUrl
        poolCode = ""
        poolName = trimmedName
        poolTeam = allowTeam
        route = .pool(editing: nil)
        configurePoolConnector()
        poolConnector.start(
            mode: .importLocal,
            gatewayUrl: gatewayUrl,
            accountName: trimmedName,
            team: allowTeam,
            includeTeam: support.api || support.pool
        )
    }

    private func submitPool(editing: CliAccountView?) async {
        guard !busy && !poolConnector.isRunning else { return }
        switch CliAgyPool.validateForm(rawUrl: poolUrl, rawName: poolName, rawCode: poolCode, editing: editing) {
        case .failure(let formError):
            error = formError.localizedDescription
            return
        case .success(let form):
            if form.metadataOnly, let editing {
                busy = true; defer { busy = false }
                error = nil
                let input = CliAccountUpsertInput(
                    id: editing.id,
                    engine: .agy,
                    name: form.name,
                    agyPool: CliAgyPoolInput(gatewayUrl: form.gatewayUrl),
                    team: (support.api || support.pool) && !editing.isDefault ? poolTeam : nil
                )
                do {
                    _ = try await client.cliUpsertAccount(deviceId: deviceId, input: input)
                    await refresh(probe: false)
                    if case .pool(let currentEditing) = route, currentEditing?.id == editing.id {
                        poolCode = ""
                        route = .list
                    }
                } catch {
                    if case .pool(let currentEditing) = route, currentEditing?.id == editing.id {
                        self.error = error.localizedDescription
                    }
                }
                return
            }
            error = nil
            configurePoolConnector()
            poolConnector.start(
                mode: editing != nil && form.accessCode == nil ? .edit : .code,
                gatewayUrl: form.gatewayUrl,
                accountName: form.name,
                team: poolTeam,
                accessCode: form.accessCode,
                existingId: editing?.id,
                existingIsDefault: editing?.isDefault == true,
                includeTeam: support.api || support.pool
            )
        }
    }

    private func openForm(engine: CliEngine, editing: CliAccountView?) {
        error = nil
        formName = editing?.name ?? ""
        formUsesApi = editing?.api != nil
        formBaseUrl = editing?.api?.baseUrl ?? ""
        formKey = ""
        formModel = editing?.api?.model ?? ""
        formTeam = editing?.team == true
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
        let usesApi = formUsesApi && engine != .agy
        let key = formKey.trimmingCharacters(in: .whitespacesAndNewlines)
        let model = formModel.trimmingCharacters(in: .whitespacesAndNewlines)
        if usesApi {
            formBaseUrl = tidiedBaseUrl(formBaseUrl, engine: engine)
            if let urlProblem = apiUrlProblem(formBaseUrl) {
                error = urlProblem
                return
            }
            guard !key.isEmpty || editing?.api != nil else {
                error = "请填写 API Key"
                return
            }
            if !key.isEmpty && !key.unicodeScalars.allSatisfy({ $0.value >= 0x21 && $0.value <= 0x7e }) {
                error = "API Key 仅支持英文可见字符，不能包含空白"
                return
            }
            if !model.isEmpty && model.wholeMatch(of: #/[A-Za-z0-9][A-Za-z0-9._:/\-\[\]]{0,199}/#) == nil {
                error = "默认模型名称格式无效"
                return
            }
        }
        busy = true; defer { busy = false }
        let input = CliAccountUpsertInput(
            id: editing?.id,
            engine: engine,
            name: formName.trimmingCharacters(in: .whitespacesAndNewlines),
            sharedHome: engine == .codex && !usesApi ? formSharedHome : nil,
            configDir: formConfigDir.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty,
            mainDir: engine == .codex ? formMainDir.trimmingCharacters(in: .whitespacesAndNewlines).nilIfEmpty : nil,
            api: usesApi ? CliAccountApiInput(baseUrl: formBaseUrl, key: key.nilIfEmpty, model: model) : nil,
            team: support.api && editing?.isDefault != true ? formTeam : nil
        )
        do {
            let saved = try await client.cliUpsertAccount(deviceId: deviceId, input: input)
            formKey = ""
            await refresh(probe: false)
            if editing == nil && saved.api == nil && saved.status != .ok { openAuth(saved) } else { route = .list }
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func setDefault(_ acc: CliAccountView) async {
        busy = true; defer { busy = false }
        do {
            try await client.cliSetDefaultAccount(deviceId: deviceId, id: acc.id)
            saveCliAccount(nil, deviceId: deviceId, engine: acc.engine)
            await refresh(probe: false)
        } catch { self.error = error.localizedDescription }
    }

    private func remove(_ acc: CliAccountView) async {
        busy = true; defer { busy = false }
        do {
            try await client.cliRemoveAccount(deviceId: deviceId, id: acc.id)
            await refresh(probe: false)
            await refreshPoolImport()
        } catch { self.error = error.localizedDescription }
    }

    private func applyFlow(_ updated: CliAuthFlowView) {
        if let curr = flow, curr.flowId == updated.flowId, curr.updatedAt > updated.updatedAt { return }
        flow = updated
        if updated.phase == .succeeded {
            expectedFlow = nil
            pollTask?.cancel()
            pollTask = nil
            Task { await refresh(probe: false) }
            if case .pool = route, updated.accountId == CliAgyPool.defaultAgyAccountId, poolConnector.resumeAfterLocalLogin() {
                flow = nil
                authInput = ""
            }
        } else if updated.isTerminal {
            expectedFlow = nil
            pollTask?.cancel()
            pollTask = nil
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
        poolConnector.cancel()
        poolCode = ""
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
        let label = multi ? (cliAccountProviderLabel(win.provider).map { "\($0) " } ?? "") : ""
        return rem == 0 ? "\(label)已用尽" : "\(label)余 \(rem)%"
    }
    return " · " + parts.joined(separator: " / ")
}

private extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}

struct AgentInspectorAccountRow: View {
    let model: CliAgentsModel
    let session: CliSession
    var cardStyle = false
    @State private var picking = false
    @State private var switcher = CliAccountSwitchController()
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    #endif

    private var list: [CliAccountView] {
        model.accounts(for: session.deviceId, engine: session.engine)
    }

    private var active: CliAccountView? {
        resolveCliAccount(list, engine: session.engine, preferredId: model.workbenchMeta[session.key]?.activeAccountId ?? session.accountId)
    }

    private var supportsAccounts: Bool {
        model.device(session.deviceId)?.cliAgents?.features.contains("accounts") == true
    }

    private var isRegularPopover: Bool {
        #if os(iOS)
        horizontalSizeClass == .regular
        #else
        true
        #endif
    }

    private var accountButton: some View {
        Button {
            picking.toggle()
        } label: {
            if cardStyle {
                Text("切换")
                    .font(Theme.font(11.5, weight: .medium))
                    .foregroundStyle(Theme.nexAgentInk)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 3)
                    .background(picking ? Theme.nexAgentSoft : Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
            } else {
                Text("切换")
                    .font(.caption)
            }
        }
        .buttonStyle(.plain)
        .fixedSize()
        .popover(isPresented: $picking, arrowEdge: .bottom) {
            CliAccountSwitchPopover(
                engine: session.engine,
                accounts: list,
                activeAccountId: active?.id,
                popoverWidth: isRegularPopover ? 316 : 300,
                onSelect: { acc in
                    Task { await switcher.switchAccount(model: model, sessionKey: session.key, to: acc) }
                },
                onManageAccounts: {
                    switcher.managing = true
                }
            )
        }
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
                        accountButton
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
                        accountButton
                    }
                }
                if let switchError = switcher.switchError {
                    Text(switchError)
                        .font(.caption2)
                        .foregroundStyle(Theme.danger)
                        .padding(.leading, cardStyle ? 24 : 62)
                }
            }
            .modifier(CliAccountSwitchDialogsModifier(controller: switcher, model: model, session: session))
        }
    }
}

enum DeviceManageTab: String, CaseIterable, Hashable {
    case nexbot
    case harnesses
    case accounts
}

struct DeviceManageTarget: Identifiable {
    let device: ManagedDevice
    let tab: DeviceManageTab
    var id: String { "\(device.id):\(tab.rawValue)" }
}

private let cliHarnessOrder: [CliEngine] = [.codex, .claude, .agy, .zcode, .pi]

struct DeviceManageSheet: View {
    let client: CoreClient
    let deviceId: String
    let deviceName: String
    var platform: String = "unknown"
    var osLabel: String? = nil
    var online: Bool = true
    var isCurrentDevice: Bool = false
    var initialNexBot: DeviceNexBotInfo? = nil
    let initialTab: DeviceManageTab

    @Environment(\.dismiss) private var dismiss

    enum HarnessNotice: Equatable {
        case unchanged
        case installed
        case upgraded(version: String?)
        case error(message: String, output: String?)
    }

    @State private var tab: DeviceManageTab
    @State private var nexbot: DeviceNexBotInfo?
    @State private var nexbotLoading = false
    @State private var nexbotError: String?
    @State private var confirmNexBotUpgrade = false
    @State private var confirmRepairFor: String?
    private var repairFor: String? {
        guard nexbot?.installKind == "windows-client", let up = nexbot?.upgrade,
              up.phase == "failed", up.canRepairDefaultProfile == true else { return nil }
        return up.requestId
    }
    @State private var nexbotStarting = false
    @State private var nexbotLogExpanded = false
    @State private var harnesses: [CliHarnessStatus] = []
    @State private var harnessLoaded = false
    @State private var harnessLoading = false
    @State private var harnessError: String?
    @State private var confirmInstall: CliEngine?
    @State private var expandedLogs: Set<CliEngine> = []
    @State private var accountInSub = false
    @State private var accountRefreshToken = 0
    private var harnessTasks: CliHarnessTaskStore { CliHarnessTaskStore.shared }

    init(
        client: CoreClient,
        deviceId: String,
        deviceName: String,
        platform: String = "unknown",
        osLabel: String? = nil,
        online: Bool = true,
        isCurrentDevice: Bool = false,
        initialNexBot: DeviceNexBotInfo? = nil,
        initialTab: DeviceManageTab
    ) {
        self.client = client
        self.deviceId = deviceId
        self.deviceName = deviceName
        self.platform = platform
        self.osLabel = osLabel
        self.online = online
        self.isCurrentDevice = isCurrentDevice
        self.initialNexBot = initialNexBot
        self.initialTab = initialTab
        _tab = State(initialValue: initialTab)
        _nexbot = State(initialValue: initialNexBot)
    }

    private var nexbotUpgrading: Bool { nexbotStarting || nexbot?.isUpgrading == true }
    private var displayedHarnesses: [CliHarnessStatus] {
        harnessTasks.applyingOverrides(to: harnesses, deviceId: deviceId)
    }
    private var upgradingWithRunning: Bool {
        displayedHarnesses.contains { harnessTasks.isUpgrading(deviceId: deviceId, engine: $0.engine) && $0.running > 0 }
    }

    private var installKindLabel: String {
        switch nexbot?.installKind {
        case "windows-client": "Windows 客户端"
        case "mac-app": "macOS 客户端"
        case "linux-node": "Linux 节点"
        case "core-host": "Core 主机"
        default:
            switch platform {
            case "windows": "Windows 客户端"
            case "macos": "macOS 客户端"
            case "linux": "Linux 节点"
            default: "NexBot"
            }
        }
    }

    private func runtimeModeLabel(_ info: DeviceNexBotInfo) -> String? {
        if info.installKind == "core-host" || info.runtimeMode == "core" { return "Core 服务" }
        if info.serviceScope == "system" { return "systemd (系统服务)" }
        if info.serviceScope == "user" { return "systemd (用户服务)" }
        if info.runtimeMode == "daemon" {
            if info.guiAttached == true { return "后台服务 · 界面已连接" }
            if info.guiAttached == false { return "仅后台服务运行" }
            return "后台服务"
        }
        if info.runtimeMode == "service" { return "后台服务" }
        if info.runtimeMode == "app" { return "客户端应用" }
        return nil
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if !accountInSub {
                    Picker("", selection: $tab) {
                        Text("NexBot").tag(DeviceManageTab.nexbot)
                        Text("Harness 管理").tag(DeviceManageTab.harnesses)
                        Text("账号管理").tag(DeviceManageTab.accounts)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .padding(.horizontal, 16)
                    .padding(.vertical, 10)
                    Divider()
                }
                if tab == .nexbot {
                    nexbotView
                } else if tab == .harnesses {
                    harnessList
                } else {
                    CliAccountManagerSheet(
                        client: client,
                        deviceId: deviceId,
                        deviceName: deviceName,
                        isCurrentDevice: isCurrentDevice,
                        embedded: true,
                        refreshToken: accountRefreshToken,
                        onSubRouteChange: { accountInSub = $0 }
                    )
                }
            }
            .navigationTitle(isCurrentDevice ? "\(deviceName)（本机）" : deviceName)
            #if os(iOS)
            .navigationBarTitleDisplayMode(.inline)
            #endif
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { dismiss() }
                }
                if !accountInSub {
                    ToolbarItem(placement: .primaryAction) {
                        Button {
                            if tab == .nexbot {
                                Task { await loadNexBot(refresh: true) }
                            } else if tab == .harnesses {
                                Task { await loadHarnesses(refresh: true) }
                            } else {
                                accountRefreshToken += 1
                            }
                        } label: {
                            Image(systemName: "arrow.clockwise")
                        }
                        .disabled(
                            (tab == .harnesses && harnessLoading)
                            || (tab == .nexbot && (nexbotLoading || nexbotStarting))
                        )
                    }
                }
            }
        }
        #if os(macOS)
        .frame(minWidth: 520, minHeight: 480)
        #endif
        .alert(
            "安装运行工具",
            isPresented: Binding(get: { confirmInstall != nil }, set: { if !$0 { confirmInstall = nil } }),
            presenting: confirmInstall
        ) { engine in
            Button("取消", role: .cancel) {}
            Button("确认安装") { performInstall(engine) }
        } message: { engine in
            Text("在「\(deviceName)」上安装 \(cliAccountEngineLabel(engine))？")
        }
        .alert(
            confirmRepairFor == nil ? "后台升级 NexBot" : "修复安装登记并升级",
            isPresented: $confirmNexBotUpgrade
        ) {
            Button("取消", role: .cancel) {}
            Button(confirmRepairFor == nil ? "确认升级" : "仅用默认目录，修复并升级") {
                let confirmed = confirmRepairFor
                Task { await performNexBotUpgrade(confirmed: confirmed) }
            }
        } message: {
            if confirmRepairFor != nil {
                Text("「\(deviceName)」上的 NexBot 是否一直只用默认数据目录？如用过 --profile 指定其他目录或不确定，请取消。")
            } else if let cur = nexbot?.version, !cur.isEmpty, let latest = nexbot?.latestVersion, !latest.isEmpty {
                Text("在「\(deviceName)」后台将 NexBot 从 \(DevicePresentation.formatNexBotVersion(cur)) 升级至 \(DevicePresentation.formatNexBotVersion(latest))？升级后服务将自动重启，运行中的 Agent 终端不受影响。")
            } else {
                Text("在「\(deviceName)」后台升级 NexBot？升级后服务将自动重启，运行中的 Agent 终端不受影响。")
            }
        }
        .task {
            if tab == .nexbot {
                await loadNexBot(refresh: false)
            } else if tab == .harnesses && !harnessLoaded {
                await loadHarnesses(refresh: false)
            }
        }
        .task(id: "\(tab.rawValue):\(nexbot?.upgrade?.phase ?? "")") {
            guard tab == .nexbot, nexbot?.isUpgrading == true else { return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(1500))
                if Task.isCancelled { break }
                if let latest = try? await client.deviceNexBotStatus(deviceID: deviceId, refresh: false) {
                    nexbot = latest
                    if !latest.isUpgrading { break }
                }
            }
        }
        .onChange(of: tab) { _, next in
            if next != .accounts { accountInSub = false }
            if next == .nexbot && nexbot == nil && !nexbotLoading {
                Task { await loadNexBot(refresh: false) }
            } else if next == .harnesses && !harnessLoaded && !harnessLoading {
                Task { await loadHarnesses(refresh: false) }
            }
        }
    }

    private var nexbotView: some View {
        List {
            if let nexbotError {
                Text(nexbotError)
                    .font(.footnote)
                    .foregroundStyle(Theme.danger)
            }
            if nexbot == nil && nexbotLoading && nexbotError == nil {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("正在读取 NexBot 信息…")
                        .font(.footnote)
                        .foregroundStyle(Theme.muted)
                }
            } else if let info = nexbot {
                let up = info.upgrade
                let phaseText = DevicePresentation.nexBotUpgradePhaseText(info)
                let versionSummary: String = {
                    let cur = DevicePresentation.formatNexBotVersion(info.version)
                    if info.updateAvailable == true, let latest = info.latestVersion, !latest.isEmpty {
                        return "\(cur) → \(DevicePresentation.formatNexBotVersion(latest))"
                    }
                    return cur
                }()

                Section {
                    VStack(alignment: .leading, spacing: 8) {
                        HStack(spacing: 10) {
                            Image(systemName: "shippingbox")
                                .font(.system(size: 14, weight: .medium))
                                .foregroundStyle(Theme.brand)
                                .frame(width: 28, height: 28)
                                .background(Theme.brandSoft, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            VStack(alignment: .leading, spacing: 2) {
                                HStack(spacing: 6) {
                                    Text("NexBot")
                                        .font(.body.weight(.medium))
                                        .foregroundStyle(Theme.foreground)
                                    Text(installKindLabel)
                                        .font(.caption2.weight(.medium))
                                        .foregroundStyle(Theme.muted)
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(Theme.wash, in: Capsule())
                                }
                                Text(versionSummary)
                                    .font(.system(.caption, design: .monospaced))
                                    .foregroundStyle(Theme.muted)
                            }
                            Spacer()
                            if nexbotUpgrading {
                                HStack(spacing: 6) {
                                    ProgressView().controlSize(.small)
                                    Text(phaseText ?? "升级中…")
                                        .font(.caption)
                                        .foregroundStyle(Theme.muted)
                                        .monospacedDigit()
                                }
                            } else if up?.phase == "succeeded" {
                                let label = up?.targetVersion.flatMap { $0.isEmpty ? nil : DevicePresentation.formatNexBotVersion($0) }
                                Label(label.map { "已升级至 \($0)" } ?? "已升级", systemImage: "checkmark")
                                    .font(.caption.weight(.medium))
                                    .foregroundStyle(Theme.success)
                            } else if info.updateAvailable == false, let v = info.version, !v.isEmpty {
                                Label("已是最新", systemImage: "checkmark")
                                    .font(.caption.weight(.medium))
                                    .foregroundStyle(Theme.success)
                            } else if info.canRemoteUpgrade != true {
                                Text(info.cannotUpgradeReason ?? (online ? "手动更新" : "设备离线"))
                                    .font(.caption)
                                    .foregroundStyle(Theme.muted)
                                    .multilineTextAlignment(.trailing)
                            } else {
                                Button(repairFor != nil ? "修复并升级" : up?.phase == "failed" ? "重试升级" : (info.updateAvailable == true ? "后台升级" : "检查并升级")) {
                                    confirmRepairFor = repairFor
                                    confirmNexBotUpgrade = true
                                }
                                .buttonStyle(.borderedProminent)
                                .controlSize(.small)
                                .disabled(nexbotLoading)
                            }
                        }

                        if up?.phase == "downloading", let progress = up?.progress {
                            ProgressView(value: max(0, min(1, progress)))
                                .tint(Theme.brand)
                        }

                        if up?.phase == "failed", let errMsg = up?.error, !errMsg.isEmpty {
                            VStack(alignment: .leading, spacing: 4) {
                                HStack(alignment: .top, spacing: 6) {
                                    Text(errMsg)
                                        .font(.caption)
                                        .foregroundStyle(Theme.danger)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                    if let output = up?.output, !output.isEmpty {
                                        Button(nexbotLogExpanded ? "收起日志" : "查看日志") {
                                            nexbotLogExpanded.toggle()
                                        }
                                        .font(.caption2.weight(.semibold))
                                        .buttonStyle(.plain)
                                        .foregroundStyle(Theme.danger)
                                    }
                                }
                                if nexbotLogExpanded, let output = up?.output, !output.isEmpty {
                                    Text(output)
                                        .font(.system(size: 10, design: .monospaced))
                                        .foregroundStyle(Theme.foreground)
                                        .textSelection(.enabled)
                                        .padding(8)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .background(Theme.wash, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                                }
                            }
                            .padding(8)
                            .background(Theme.danger.opacity(0.09), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        }
                    }
                    .padding(.vertical, 2)
                }

                Section {
                    nexbotFactRow("当前版本", value: DevicePresentation.formatNexBotVersion(info.version), mono: true)
                    nexbotFactRow(
                        "最新版本",
                        value: info.latestVersion.flatMap { !$0.isEmpty ? (info.updateAvailable == false ? "\(DevicePresentation.formatNexBotVersion($0))（已是最新）" : DevicePresentation.formatNexBotVersion($0)) : nil } ?? "—",
                        mono: true
                    )
                    nexbotFactRow("安装类型", value: installKindLabel)
                    if let mode = runtimeModeLabel(info) {
                        nexbotFactRow("运行方式", value: mode)
                    }
                    if let osLabel, !osLabel.isEmpty {
                        nexbotFactRow("系统环境", value: osLabel)
                    }
                    if let unit = info.serviceUnit, !unit.isEmpty {
                        nexbotFactRow("服务单元", value: unit, mono: true)
                    }
                }

                if info.updateAvailable == true, let notes = info.releaseNotes, !notes.isEmpty {
                    Section("更新内容") {
                        Text(notes)
                            .font(.footnote)
                            .foregroundStyle(Theme.foreground)
                            .textSelection(.enabled)
                    }
                }
            }
        }
    }

    private func nexbotFactRow(_ title: String, value: String, mono: Bool = false) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text(title)
                .font(.footnote)
                .foregroundStyle(Theme.muted)
            Spacer(minLength: 8)
            Text(value)
                .font(mono ? .system(.footnote, design: .monospaced) : .footnote)
                .foregroundStyle(Theme.foreground)
                .multilineTextAlignment(.trailing)
        }
    }

    private func loadNexBot(refresh: Bool) async {
        nexbotLoading = true
        nexbotError = nil
        defer { nexbotLoading = false }
        do {
            nexbot = try await client.deviceNexBotStatus(deviceID: deviceId, refresh: refresh)
        } catch let err as CoreError {
            nexbotError = err.message
        } catch {
            nexbotError = error.localizedDescription
        }
    }

    private func performNexBotUpgrade(confirmed: String?) async {
        guard !nexbotUpgrading, !nexbotLoading else { return }
        guard confirmed == repairFor else {
            nexbotError = "升级状态已变化，请刷新后重试"
            return
        }
        nexbotStarting = true
        nexbotError = nil
        nexbotLogExpanded = false
        defer { nexbotStarting = false }
        do {
            let res = try await client.upgradeDeviceNexBot(deviceID: deviceId, confirmDefaultProfileFor: confirmed)
            if let info = res.nexbot {
                nexbot = info
            }
        } catch let err as CoreError {
            nexbotError = err.message
        } catch {
            nexbotError = error.localizedDescription
        }
    }

    private var harnessList: some View {
        List {
            if let harnessError {
                Text(harnessError)
                    .font(.footnote)
                    .foregroundStyle(Theme.danger)
            }
            if upgradingWithRunning {
                Text("升级过程中不会中断正在运行的会话，新版本将在下次启动会话时生效。")
                    .font(.footnote)
                    .foregroundStyle(Theme.approval)
            }
            if !harnessLoaded && harnessLoading && harnessError == nil {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("正在检测版本…")
                        .font(.footnote)
                        .foregroundStyle(Theme.muted)
                }
            }
            ForEach(displayedHarnesses) { item in
                harnessRow(item)
            }
        }
    }

    private func harnessRow(_ item: CliHarnessStatus) -> some View {
        let isInstalling = harnessTasks.isInstalling(deviceId: deviceId, engine: item.engine)
        let isUpgrading = harnessTasks.isUpgrading(deviceId: deviceId, engine: item.engine)
        let notice = harnessTasks.notice(deviceId: deviceId, engine: item.engine)
        let logExpanded = expandedLogs.contains(item.engine)
        let versionText: String = {
            if !item.installed { return "未安装" }
            guard let v = item.version, !v.isEmpty else { return "已安装" }
            return v.lowercased().hasPrefix("v") ? v : "v\(v)"
        }()

        return VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 10) {
                AgentEngineIcon(engine: item.engine, tone: item.installed ? .idle : .offline, size: 22, showStatusDot: false)
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        Text(cliAccountEngineLabel(item.engine))
                            .font(.body.weight(.medium))
                            .foregroundStyle(item.installed ? Theme.foreground : Theme.muted)
                        if item.running > 0 {
                            Text("\(item.running) 运行中")
                                .font(.caption2.weight(.medium))
                                .foregroundStyle(Theme.success)
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(Theme.successSoft, in: Capsule())
                        }
                    }
                    Text(versionText)
                        .font(.system(.caption, design: .monospaced))
                        .foregroundStyle(Theme.muted)
                }
                Spacer()
                if isInstalling {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text("安装中…").font(.caption).foregroundStyle(Theme.muted)
                    }
                } else if !item.installed && item.canInstall == true {
                    let isRetry: Bool = if case .error = notice { true } else { false }
                    Button { confirmInstall = item.engine } label: {
                        Label(isRetry ? "重试" : "安装", systemImage: "arrow.down.circle")
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(isUpgrading || harnessLoading)
                } else if !item.installed && item.engine == .zcode, let url = URL(string: "https://zcode.z.ai/cn/docs/install") {
                    Link("手动安装", destination: url).font(.caption)
                } else if !item.installed {
                    Text(item.canInstall == nil ? "请更新设备端" : "手动安装")
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                } else if case .installed = notice {
                    Label("已安装", systemImage: "checkmark")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(Theme.success)
                } else if !item.canUpgrade {
                    Text("手动更新")
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                } else if isUpgrading {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text("升级中…")
                            .font(.caption)
                            .foregroundStyle(Theme.muted)
                    }
                } else if case .unchanged = notice {
                    Text("版本未变").font(.caption).foregroundStyle(Theme.muted)
                } else if case .upgraded(let v) = notice {
                    let label = v.flatMap { $0.isEmpty ? nil : ($0.lowercased().hasPrefix("v") ? $0 : "v\($0)") }
                    Label(label.map { "已升级至 \($0)" } ?? "已升级", systemImage: "checkmark")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(Theme.success)
                } else if item.updateAvailable == false {
                    Label("已是最新", systemImage: "checkmark")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(Theme.success)
                } else {
                    let isRetry: Bool = if case .error = notice { true } else { false }
                    Button(isRetry ? "重试" : (item.updateAvailable == true ? "升级" : "检查并升级")) {
                        performUpgrade(item.engine)
                    }
                    .disabled(isInstalling || harnessLoading)
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
            }
            if case .error(let message, let output) = notice {
                VStack(alignment: .leading, spacing: 4) {
                    HStack(alignment: .top, spacing: 6) {
                        Text(message)
                            .font(.caption)
                            .foregroundStyle(Theme.danger)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        if let output, !output.isEmpty {
                            Button(logExpanded ? "收起日志" : "查看日志") {
                                if logExpanded { expandedLogs.remove(item.engine) }
                                else { expandedLogs.insert(item.engine) }
                            }
                            .font(.caption2.weight(.semibold))
                            .buttonStyle(.plain)
                            .foregroundStyle(Theme.danger)
                        }
                    }
                    if logExpanded, let output, !output.isEmpty {
                        Text(output)
                            .font(.system(size: 10, design: .monospaced))
                            .foregroundStyle(Theme.foreground)
                            .textSelection(.enabled)
                            .padding(8)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(Theme.wash, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    }
                }
                .padding(8)
                .background(Theme.danger.opacity(0.09), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }
        }
        .padding(.vertical, 2)
    }

    private func loadHarnesses(refresh: Bool) async {
        harnessLoading = true
        harnessError = nil
        defer { harnessLoading = false }
        do {
            let list = try await client.cliHarnessStatus(deviceId: deviceId, refresh: refresh)
            let byEngine = Dictionary(uniqueKeysWithValues: list.map { ($0.engine, $0) })
            harnesses = cliHarnessOrder.compactMap { byEngine[$0] }
            harnessLoaded = true
            if refresh { harnessTasks.clearCompletedResults(deviceId: deviceId) }
        } catch let err as CoreError {
            harnessError = err.message
        } catch {
            harnessError = error.localizedDescription
        }
    }

    private func performInstall(_ engine: CliEngine) {
        guard !harnessLoading else { return }
        harnessTasks.startInstall(client: client, deviceId: deviceId, engine: engine)
    }

    private func performUpgrade(_ engine: CliEngine) {
        harnessTasks.startUpgrade(client: client, deviceId: deviceId, engine: engine)
    }
}

/// Process-wide background tracker for harness install/upgrade tasks so dismissing `DeviceManageSheet`
/// never blocks the user or cancels in-flight operations, and reopening preserves progress and results.
@MainActor @Observable
final class CliHarnessTaskStore {
    static let shared = CliHarnessTaskStore()

    private struct VersionOverride {
        let version: String
        let current: Bool?
    }

    private var installing: [String: Set<CliEngine>] = [:]
    private var upgrading: [String: Set<CliEngine>] = [:]
    private var notices: [String: [CliEngine: DeviceManageSheet.HarnessNotice]] = [:]
    private var statusOverrides: [String: [CliEngine: CliHarnessStatus]] = [:]
    private var versionOverrides: [String: [CliEngine: VersionOverride]] = [:]

    func isInstalling(deviceId: String, engine: CliEngine) -> Bool {
        installing[deviceId]?.contains(engine) == true
    }

    func isUpgrading(deviceId: String, engine: CliEngine) -> Bool {
        upgrading[deviceId]?.contains(engine) == true
    }

    func notice(deviceId: String, engine: CliEngine) -> DeviceManageSheet.HarnessNotice? {
        notices[deviceId]?[engine]
    }

    func applyingOverrides(to list: [CliHarnessStatus], deviceId: String) -> [CliHarnessStatus] {
        let replaced = statusOverrides[deviceId]
        let versions = versionOverrides[deviceId]
        guard replaced != nil || versions != nil else { return list }
        return list.map { item in
            let base = replaced?[item.engine] ?? item
            guard let ver = versions?[item.engine] else { return base }
            return CliHarnessStatus(
                engine: base.engine,
                installed: true,
                version: ver.version,
                canInstall: base.canInstall,
                canUpgrade: base.canUpgrade,
                updateAvailable: ver.current == true ? false : nil,
                running: base.running
            )
        }
    }

    func clearCompletedResults(deviceId: String) {
        let busy = (installing[deviceId] ?? []).union(upgrading[deviceId] ?? [])
        if let existing = notices[deviceId] {
            let kept = existing.filter { busy.contains($0.key) }
            notices[deviceId] = kept.isEmpty ? nil : kept
        }
        statusOverrides.removeValue(forKey: deviceId)
        versionOverrides.removeValue(forKey: deviceId)
    }

    func startInstall(client: CoreClient, deviceId: String, engine: CliEngine) {
        guard !isInstalling(deviceId: deviceId, engine: engine),
              !isUpgrading(deviceId: deviceId, engine: engine) else { return }
        installing[deviceId, default: []].insert(engine)
        notices[deviceId]?.removeValue(forKey: engine)
        Task { @MainActor in
            defer {
                installing[deviceId]?.remove(engine)
                if installing[deviceId]?.isEmpty == true { installing.removeValue(forKey: deviceId) }
            }
            do {
                let installed = try await client.cliInstallHarness(deviceId: deviceId, engine: engine)
                statusOverrides[deviceId, default: [:]][engine] = installed
                versionOverrides[deviceId]?.removeValue(forKey: engine)
                notices[deviceId, default: [:]][engine] = .installed
            } catch let err as CoreError {
                notices[deviceId, default: [:]][engine] = .error(message: err.message, output: nil)
            } catch {
                notices[deviceId, default: [:]][engine] = .error(message: error.localizedDescription, output: nil)
            }
        }
    }

    func startUpgrade(client: CoreClient, deviceId: String, engine: CliEngine) {
        guard !isInstalling(deviceId: deviceId, engine: engine),
              !isUpgrading(deviceId: deviceId, engine: engine) else { return }
        upgrading[deviceId, default: []].insert(engine)
        notices[deviceId]?.removeValue(forKey: engine)
        Task { @MainActor in
            defer {
                upgrading[deviceId]?.remove(engine)
                if upgrading[deviceId]?.isEmpty == true { upgrading.removeValue(forKey: deviceId) }
            }
            do {
                let res = try await client.cliUpgradeHarness(deviceId: deviceId, engine: engine)
                if let version = res.version {
                    versionOverrides[deviceId, default: [:]][engine] = VersionOverride(version: version, current: res.current)
                }
                if !res.ok {
                    notices[deviceId, default: [:]][engine] = .error(message: res.error ?? "升级失败", output: res.output)
                } else if res.upgraded, let previous = res.previousVersion, let version = res.version, previous != version {
                    notices[deviceId, default: [:]][engine] = .upgraded(version: version)
                } else if res.current != true {
                    notices[deviceId, default: [:]][engine] = .unchanged
                }
            } catch let err as CoreError {
                notices[deviceId, default: [:]][engine] = .error(message: err.message, output: nil)
            } catch {
                notices[deviceId, default: [:]][engine] = .error(message: error.localizedDescription, output: nil)
            }
        }
    }
}
