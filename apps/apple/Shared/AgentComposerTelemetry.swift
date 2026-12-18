import SwiftUI
import NexClientKit

/// Persistent preferences shared across NexAgent composer enhancements (aligned with Web `localStorage`).
enum NexAgentComposerPrefs {
    static let companionsKey = "nexagent.companions"
}

struct AgentQuotaWindowInfo: Identifiable, Sendable {
    var id: String { label }
    let label: String
    let remainingPercent: Double
    var remainingText: String { remainingPercent.formatted(.number.precision(.fractionLength(0...2))) + "%" }
    let windowMinutes: Int
    let resetsIn: String?
    let scope: String?
}

func agentQuotaStatusLabel(_ status: String) -> String {
    switch status {
    case "ready", "ok": "正常"
    case "stale": "历史读数"
    case "expired": "快照已过期"
    case "unavailable": "未读取到配额"
    case "network_error": "读取失败"
    case "no_quota": "无配额"
    case "auth_required": "需要登录"
    case "unlimited": "不限额度"
    default: "暂不可用"
    }
}

struct AgentQuotaAccountInfo: Identifiable, Sendable {
    let id: String
    let harness: String
    let label: String
    let accountID: String?
    let sourceDetails: String
    let sampledAt: Date?
    let onDevice: Bool
    let live: Bool
    let statusLabel: String
    let statusTone: String
    let fiveHour: AgentQuotaWindowInfo?
    let weekly: AgentQuotaWindowInfo?
    let windows: [AgentQuotaWindowInfo]

    var engine: CliEngine? {
        switch harness {
        case "antigravity": .agy
        case "claude-code": .claude
        default: CliEngine(rawValue: harness)
        }
    }

    private var alias: String {
        guard let accountID else { return "" }
        return UserDefaults.standard.string(forKey: "stats.quota.alias.\(accountID)")?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
    }

    private var code: String { accountID?.prefix(8).uppercased() ?? "" }

    var title: String {
        guard !code.isEmpty else { return label }
        return label + " · " + (alias.isEmpty ? "账号 " + code : alias)
    }

    var compactName: String {
        if !alias.isEmpty { return alias }
        if !code.isEmpty { return code }
        return sourceDetails.isEmpty ? label : sourceDetails
    }

    var details: String {
        [sourceDetails, alias.isEmpty ? "" : code].filter { !$0.isEmpty }.joined(separator: " · ")
    }

    var previewWindow: AgentQuotaWindowInfo? {
        fiveHour ?? weekly ?? (windows.count == 1 ? windows.first : nil)
    }

    var preview: String {
        guard let win = previewWindow else { return windows.isEmpty ? statusLabel : "\(windows.count) 个窗口" }
        let period = switch win.windowMinutes {
        case 300: "5h "
        case 10080: "周 "
        case 1440: "日 "
        default: "剩余 "
        }
        return period + win.remainingText
    }
}

struct AgentComposerTelemetrySnapshot: Sendable {
    let accounts: [AgentQuotaAccountInfo]
    let preferredAccountID: String?
    let quotaMessage: String?
    let canRefreshQuotas: Bool
    let displayTps: Double?
    let ttftMs: Double?
    let cacheHitRate: Double?

    var showsQuota: Bool { !accounts.isEmpty || quotaMessage != nil }

    func selectedAccount(_ selection: String?) -> AgentQuotaAccountInfo? {
        accounts.first { $0.id == selection } ?? accounts.first { $0.id == preferredAccountID }
            ?? accounts.first(where: \.live) ?? accounts.first
    }

    static func build(
        overview: CliStatsOverviewResponse?,
        quotas: CliStatsQuotasResponse?,
        quotaReadFailed: Bool = false,
        quotaDenied: Bool = false,
        isRunning: Bool,
        engine: CliEngine,
        deviceId: String,
        sessionTelemetry: CliSessionTelemetry? = nil
    ) -> AgentComposerTelemetrySnapshot {
        let failed = quotaReadFailed || quotas?.error?.isEmpty == false
        let accounts = quotaDenied ? [] : buildAccounts(quotas: quotas, deviceId: deviceId, failed: failed)
        let matching = accounts.filter { $0.harness == engineHarness(engine) }
        let preferred = matching.first { $0.live && $0.onDevice } ?? matching.first(where: \.onDevice)
            ?? matching.first(where: \.live) ?? matching.first
        let message: String?
        if quotaDenied { message = "无权查看额度" }
        else if failed { message = accounts.isEmpty ? "额度读取失败" : "刷新失败" }
        else { message = nil }

        let summary = (overview?.configured == true) ? overview?.summary : nil
        let cacheRate: Double? = summary?.cacheHitRate.value.flatMap { raw in
            guard raw.isFinite else { return nil }
            let pct = raw <= 1 ? raw * 100 : raw
            return min(100, max(0, pct))
        }
        let liveTps = isRunning && sessionTelemetry?.streaming == true ? sanitizeTps(sessionTelemetry?.liveTps) : nil
        let ttftMs = sanitizeTtft(sessionTelemetry?.ttftMs)

        return AgentComposerTelemetrySnapshot(
            accounts: accounts,
            preferredAccountID: preferred?.id,
            quotaMessage: message,
            canRefreshQuotas: !quotaDenied,
            displayTps: liveTps,
            ttftMs: ttftMs,
            cacheHitRate: cacheRate
        )
    }

    private static func sanitizeTps(_ raw: Double?) -> Double? {
        guard let raw, raw.isFinite, raw >= 0.5, raw <= 600 else { return nil }
        return (raw * 10).rounded() / 10
    }

    private static func sanitizeTtft(_ raw: Double?) -> Double? {
        guard let raw, raw.isFinite, raw >= 10, raw <= 120_000 else { return nil }
        return raw.rounded()
    }

    private static func engineHarness(_ engine: CliEngine) -> String {
        switch engine {
        case .agy: "antigravity"
        case .claude: "claude-code"
        default: engine.rawValue
        }
    }

    private static func formatCountdown(resetsAt: Double?) -> String? {
        guard let resetsAt, resetsAt.isFinite, resetsAt > 0 else { return nil }
        let targetSeconds = resetsAt > 1e12 ? resetsAt / 1000 : resetsAt
        let diffSec = max(0, Int((targetSeconds - Date().timeIntervalSince1970).rounded()))
        if diffSec < 60 { return "<1m" }
        let totalMin = diffSec / 60
        let days = totalMin / 1440
        let hours = (totalMin % 1440) / 60
        let mins = totalMin % 60
        if days > 0 { return hours > 0 ? "\(days)d\(hours)h" : "\(days)d" }
        if hours > 0 { return mins > 0 ? "\(hours)h\(mins)m" : "\(hours)h" }
        return "\(mins)m"
    }

    private static func summaryWindow(_ windows: [AgentQuotaWindowInfo], minutes: Int) -> AgentQuotaWindowInfo? {
        let matching = windows.filter { $0.windowMinutes == minutes }
        return matching.first { $0.scope == nil } ?? (matching.count == 1 ? matching.first : nil)
    }

    private static func buildAccounts(quotas: CliStatsQuotasResponse?, deviceId: String, failed: Bool) -> [AgentQuotaAccountInfo] {
        guard let quotas, quotas.configured else { return [] }
        let now = Date()
        var rows: [AgentQuotaAccountInfo] = []
        for group in quotas.harnesses {
            let label = group.id == "antigravity" ? "Gemini" : group.id == "claude-code" ? "Claude" : group.title
            for account in group.accounts {
                let agent = account.agent
                let split = group.id == "antigravity" || Set(agent.windows.compactMap(\.provider)).count > 1
                let windows: [AgentQuotaWindowInfo] = agent.windows.compactMap { win in
                    guard win.usedPercent.isFinite else { return nil }
                    if let raw = win.resetsAt, (raw > 1e12 ? raw / 1000 : raw) <= now.timeIntervalSince1970 { return nil }
                    let remaining = ((100 - min(100, max(0, win.usedPercent))) * 100).rounded() / 100
                    let period: String = switch win.windowMinutes {
                    case 300: "5h窗口"
                    case 10080: "周额度"
                    case 1440: "每日额度"
                    default: win.label
                    }
                    let scope = split && win.provider != "Google" ? win.provider : nil
                    return AgentQuotaWindowInfo(label: [period, scope].compactMap { $0 }.joined(separator: " · "),
                                                remainingPercent: remaining, windowMinutes: win.windowMinutes,
                                                resetsIn: formatCountdown(resetsAt: win.resetsAt), scope: scope)
                }
                let status = agent.displayStatus(at: now)
                let ready = status == "ready" || status == "ok"
                let measured = ready || status == "stale"
                let sampledAt = agent.sampledAt
                let readable = measured && !windows.isEmpty && (sampledAt?.timeIntervalSince1970 ?? 0) > 0
                let live = readable && ready && !failed
                let unavailable = windows.isEmpty && !agent.windows.isEmpty ? "expired" : (measured ? "unavailable" : status)
                let pace: (String, String)
                if !readable { pace = (agentQuotaStatusLabel(unavailable), "idle") }
                else if windows.contains(where: { $0.remainingPercent <= 5 }) { pace = ("紧张", "exhaust") }
                else if windows.contains(where: { $0.remainingPercent <= 25 }) { pace = ("偏紧", "tight") }
                else { pace = ("充裕", "ok") }
                let names = account.sources.map(\.name).joined(separator: "、")
                let unknown = agent.accountId == nil && !windows.isEmpty ? "待识别账号" : ""
                let details = [agent.plan ?? "", names, unknown].filter { !$0.isEmpty }.joined(separator: " · ")
                let local = account.sources.contains { $0.deviceId == deviceId || $0.installationId == deviceId }
                rows.append(.init(id: group.id + ":" + account.id, harness: group.id, label: label, accountID: agent.accountId,
                                  sourceDetails: details, sampledAt: sampledAt, onDevice: local, live: live, statusLabel: pace.0,
                                  statusTone: pace.1, fiveHour: readable ? summaryWindow(windows, minutes: 300) : nil,
                                  weekly: readable ? summaryWindow(windows, minutes: 10080) : nil, windows: readable ? windows : []))
            }
        }
        return rows
    }

    static func formatTtft(_ ms: Double?) -> String {
        guard let ms, ms.isFinite, ms > 0 else { return "--" }
        if ms < 1000 { return "\(Int(ms.rounded()))ms" }
        return String(format: "%.2fs", ms / 1000.0)
    }

    static func formatTps(_ tps: Double?) -> String {
        guard let tps, tps.isFinite, tps > 0 else { return "--" }
        return String(format: "%.0f", tps.rounded())
    }
}

// MARK: - Pixel Companions Perched on Top of the Composer

struct ChatComposerCompanions: ViewModifier {
    let state: CompanionState
    @AppStorage(NexAgentComposerPrefs.companionsKey) private var enabled = true
    @State private var celebrations = 0

    func body(content: Content) -> some View {
        VStack(alignment: .trailing, spacing: 0) {
            if enabled {
                AgentPixelCompanions(running: state == .thinking || state == .working, celebrateNonce: celebrations)
                    .padding(.trailing, 16)
                    .onChange(of: state) { _, next in
                        if next == .done { celebrations += 1 }
                    }
            }
            content
        }
    }
}

struct AgentPixelCompanions: View {
    let running: Bool
    let celebrateNonce: Int

    @State private var celebrating = false
    @State private var bobbing = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    private var animate: Bool { !reduceMotion && scenePhase == .active }

    var body: some View {
        HStack(alignment: .bottom, spacing: 5) {
            petButton(delay: 0.0) { miniImpSprite }
            petButton(delay: 0.15, showSparkle: true) { cloudCatSprite }
            petButton(delay: 0.30, showSparkle: true) { terracottaBotSprite }
            petButton(delay: 0.45, showSparkle: true) { violetBuddySprite }
        }
        .task(id: animate) {
            guard !Task.isCancelled else { return }
            if animate {
                withAnimation(.easeInOut(duration: 1.7).repeatForever(autoreverses: true)) {
                    bobbing = true
                }
            } else {
                stopBobbing()
            }
        }
        .onDisappear { stopBobbing() }
        .onChange(of: celebrateNonce) { _, _ in
            triggerCelebration()
        }
        .accessibilityHidden(true)
    }

    private func stopBobbing() {
        var transaction = Transaction()
        transaction.disablesAnimations = true
        withTransaction(transaction) { bobbing = false }
    }

    private func triggerCelebration() {
        celebrating = true
        Task { @MainActor in
            try? await Task.sleep(for: .milliseconds(1300))
            celebrating = false
        }
    }

    @ViewBuilder
    private func petButton<Content: View>(delay: Double, showSparkle: Bool = false, @ViewBuilder sprite: () -> Content) -> some View {
        Button { triggerCelebration() } label: {
            ZStack(alignment: .top) {
                sprite()
                    .offset(y: reduceMotion ? 0 : (running ? (bobbing ? -4 : 0) : (bobbing ? -1.5 : 0)))
                    .animation(
                        animate ? .easeInOut(duration: running ? 0.55 : 1.7).repeatForever(autoreverses: true).delay(delay) : nil,
                        value: bobbing
                    )
                if showSparkle && celebrating {
                    Text("+")
                        .font(.system(size: 12, weight: .heavy, design: .monospaced))
                        .foregroundStyle(Color(hex: 0xF59E0B))
                        .offset(y: -14)
                        .transition(.opacity.combined(with: .move(edge: .bottom)))
                }
            }
        }
        .buttonStyle(.plain)
    }

    private func pixelSprite(cols: Int, rows: Int, pixelSize: CGFloat, rects: [(Int, Int, Int, Int, UInt32)]) -> some View {
        Canvas { context, _ in
            for (x, y, w, h, hex) in rects {
                let r = CGRect(x: CGFloat(x) * pixelSize, y: CGFloat(y) * pixelSize, width: CGFloat(w) * pixelSize, height: CGFloat(h) * pixelSize)
                context.fill(Path(r), with: .color(Color(hex: hex)))
            }
        }
        .frame(width: CGFloat(cols) * pixelSize, height: CGFloat(rows) * pixelSize)
    }

    private var miniImpSprite: some View {
        pixelSprite(cols: 11, rows: 10, pixelSize: 1.7, rects: [
            (2, 2, 2, 2, 0x7C6CF0), (7, 2, 2, 2, 0x7C6CF0),
            (1, 4, 9, 4, 0x8B7CF6), (2, 3, 7, 1, 0xA296FF),
            (3, 5, 1, 1, 0x18162B), (7, 5, 1, 1, 0x18162B),
            (2, 8, 2, 2, 0x6858DC), (7, 8, 2, 2, 0x6858DC),
        ])
    }

    private var cloudCatSprite: some View {
        pixelSprite(cols: 16, rows: 14, pixelSize: 1.7, rects: [
            (3, 1, 2, 2, 0xDBE6FB), (11, 1, 2, 2, 0xDBE6FB),
            (2, 3, 12, 8, 0xEEF4FF), (1, 5, 1, 4, 0xC9D8F4), (14, 5, 1, 4, 0xC9D8F4),
            (2, 10, 12, 1, 0xC9D8F4),
            (5, 6, 1, 2, 0x1D243B), (10, 6, 1, 2, 0x1D243B),
            (3, 11, 2, 2, 0xB7C8EE), (11, 11, 2, 2, 0xB7C8EE),
        ])
    }

    private var terracottaBotSprite: some View {
        pixelSprite(cols: 16, rows: 14, pixelSize: 1.7, rects: [
            (2, 2, 12, 9, 0xD97745), (3, 2, 10, 1, 0xEA8F5C),
            (1, 5, 1, 3, 0xC66535), (14, 5, 1, 3, 0xC66535),
            (5, 5, 1, 2, 0x1D1410), (10, 5, 1, 2, 0x1D1410),
            (3, 11, 2, 2, 0xB85A2C), (6, 11, 1, 2, 0xB85A2C),
            (9, 11, 1, 2, 0xB85A2C), (11, 11, 2, 2, 0xB85A2C),
        ])
    }

    private var violetBuddySprite: some View {
        pixelSprite(cols: 16, rows: 14, pixelSize: 1.7, rects: [
            (2, 1, 2, 2, 0x7C63E6), (12, 1, 2, 2, 0x7C63E6),
            (2, 3, 12, 8, 0x8B73F5), (3, 3, 10, 1, 0xA794FF),
            (1, 6, 1, 3, 0x735CD6), (14, 6, 1, 3, 0x735CD6),
            (5, 6, 1, 2, 0x16112E), (10, 6, 1, 2, 0x16112E),
            (4, 11, 8, 2, 0x2FB585), (3, 11, 1, 2, 0x6B52CC), (12, 11, 1, 2, 0x6B52CC),
        ])
    }
}

// MARK: - Inline Composer Telemetry Strip + Liquid Test Tube Popover

struct AgentTelemetryControl: View {
    let usage: CliContextUsage?
    let modelName: String?
    let telemetry: AgentComposerTelemetrySnapshot?
    let onPulse: () -> Void
    let refreshQuotas: @MainActor () async -> Void
    var contextTitle = "上下文窗口"
    var onCompact: (() -> Void)? = nil
    var compactDisabled = false
    /// Set on iOS: the composer draws the panel itself as Web's floating card above the box (no arrow), so this
    /// control only toggles it. Without it the panel is a popover (macOS).
    var panel: Binding<Bool>? = nil

    @State private var open = false
    @State private var selectedAccountID: String?

    private var isOpen: Bool { panel?.wrappedValue ?? open }
    private func toggle() {
        if let panel {
            withAnimation(.easeOut(duration: 0.16)) { panel.wrappedValue.toggle() }
        } else {
            open.toggle()
        }
    }

    private var ringColor: Color {
        switch CliContext.level(usage) {
        case .full: Theme.nexAgentDanger
        case .high: Theme.nexAgentWarn
        default: Theme.nexAgentAccent
        }
    }

    var body: some View {
        HStack(spacing: 4) {
            #if os(macOS)
            if let telemetry, telemetry.showsQuota {
                let account = telemetry.selectedAccount(selectedAccountID)
                let sameTool = telemetry.accounts.filter { $0.harness == account?.harness }
                let localMatch = account?.onDevice == true && account?.id == telemetry.preferredAccountID && sameTool.filter(\.onDevice).count == 1
                let chosen = account != nil && (account?.id == selectedAccountID || localMatch)
                telemetryPill {
                    if let account, chosen {
                        if sameTool.count > 1, let engine = account.engine {
                            AgentEngineIcon(engine: engine, tone: .idle, size: 15, showStatusDot: false)
                        }
                        Text(sameTool.count > 1 ? account.compactName : account.label)
                            .foregroundStyle(Theme.nexAgentMuted).frame(maxWidth: sameTool.count > 1 ? 82 : nil)
                        Text(account.preview).fontWeight(.semibold)
                            .foregroundStyle(account.previewWindow.map { quotaColor(remaining: $0.remainingPercent) } ?? Theme.nexAgentMuted)
                    } else {
                        Text(telemetry.accounts.isEmpty ? telemetry.quotaMessage ?? "" : "额度 · \(telemetry.accounts.count) 个账号")
                            .foregroundStyle(Theme.nexAgentMuted)
                    }
                    Image(systemName: "chevron.down").font(.caption2).foregroundStyle(Theme.nexAgentMuted)
                }
                .lineLimit(1)
                .help(chosen ? [account?.title, account?.details].compactMap { $0 }.joined(separator: " · ") : "查看账号额度")
            }
            if let tps = telemetry?.displayTps {
                telemetryPill {
                    Text(AgentComposerTelemetrySnapshot.formatTps(tps)).fontWeight(.semibold).foregroundStyle(Theme.nexAgentInk)
                    Text("tok/s").foregroundStyle(Theme.nexAgentMuted)
                }
                .help("TPS \(AgentComposerTelemetrySnapshot.formatTps(tps)) tok/s · TTFT \(AgentComposerTelemetrySnapshot.formatTtft(telemetry?.ttftMs))")
            }
            if let cache = telemetry?.cacheHitRate {
                telemetryPill {
                    Text("缓存").foregroundStyle(Theme.nexAgentMuted)
                    Text(String(format: "%.1f%%", cache)).fontWeight(.semibold).foregroundStyle(Theme.nexAgentInk)
                }
                .help(String(format: "提示词缓存命中率 %.1f%%", cache))
            }
            #endif

            Button {
                onPulse()
                toggle()
            } label: {
                ComposerContextIndicator(fraction: CliContext.share(usage), tint: ringColor, open: isOpen)
            }
            .chatPress(.icon)
            .help(CliContext.summary(usage))
            .accessibilityLabel(CliContext.summary(usage))
        }
        // The control sits in the composer at the bottom of the screen: open upwards, like Web's panel above the box.
        // With the arrow on top the panel went below the button, where there is no room, and landed on the composer.
        .popover(isPresented: Binding(get: { panel == nil && open }, set: { open = $0 }), arrowEdge: .bottom) {
            AgentTelemetryPopover(usage: usage, modelName: modelName, telemetry: telemetry,
                                  selectedAccountID: $selectedAccountID, refreshQuotas: refreshQuotas,
                                  contextTitle: contextTitle, onCompact: onCompact, compactDisabled: compactDisabled)
                #if os(iOS)
                .presentationCompactAdaptation(.popover)
                #endif
        }
    }

    private func telemetryPill<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        Button {
            onPulse()
            toggle()
        } label: {
            HStack(spacing: 3, content: content)
                .font(Theme.font(11.5).monospacedDigit())
                .padding(.horizontal, 7).padding(.vertical, 4)
                .background(isOpen ? Theme.nexAgentSoft : Theme.nexAgentInset.opacity(0.65), in: RoundedRectangle(cornerRadius: 8))
        }
        .buttonStyle(.plain)
    }

    private func quotaColor(remaining: Double) -> Color {
        if remaining <= 5 { return Theme.nexAgentDanger }
        if remaining <= 25 { return Theme.nexAgentWarn }
        return Theme.nexAgentInk
    }
}

struct AgentTelemetryPopover: View {
    let usage: CliContextUsage?
    let modelName: String?
    let telemetry: AgentComposerTelemetrySnapshot?
    @Binding var selectedAccountID: String?
    let refreshQuotas: @MainActor () async -> Void
    var contextTitle = "上下文窗口"
    var onCompact: (() -> Void)? = nil
    var compactDisabled = false
    /// The card form (iOS) closes through this; `dismiss` there would pop the session page.
    var onClose: (() -> Void)? = nil
    @Environment(\.dismiss) private var dismiss

    @State private var hoveredWindowId: String?
    @State private var expandedWindows: Set<String> = []
    @State private var refreshingQuotas = false

    private var share: Double? { CliContext.share(usage) }
    private var pct: Int { share.map { Int(($0 * 100).rounded()) } ?? 0 }

    private var liquidGradient: LinearGradient {
        switch CliContext.level(usage) {
        case .full:
            LinearGradient(colors: [Color(hex: 0xFB7185), Color(hex: 0xDC2626), Color(hex: 0x881337)], startPoint: .top, endPoint: .bottom)
        case .high:
            LinearGradient(colors: [Color(hex: 0xFBBF24), Color(hex: 0xD97706), Color(hex: 0x9A3412)], startPoint: .top, endPoint: .bottom)
        default:
            LinearGradient(colors: [Theme.nexAgentAccent2, Theme.nexAgentAccent, Theme.brandInk], startPoint: .top, endPoint: .bottom)
        }
    }

    private var barGradient: LinearGradient {
        switch CliContext.level(usage) {
        case .full:
            LinearGradient(colors: [Color(hex: 0xF87171), Color(hex: 0xDC2626)], startPoint: .leading, endPoint: .trailing)
        default:
            LinearGradient(colors: [Theme.nexAgentAccent, Theme.nexAgentAccent2], startPoint: .leading, endPoint: .trailing)
        }
    }

    private var ticks: [(Double, String)] {
        if let window = usage?.window, window >= 8000 {
            return [
                (0.75, formatTick(Int(Double(window) * 0.75))),
                (0.50, formatTick(Int(Double(window) * 0.50))),
                (0.25, formatTick(Int(Double(window) * 0.25))),
            ]
        }
        return [(0.75, "75%"), (0.50, "50%"), (0.25, "25%")]
    }

    private func formatTick(_ tokens: Int) -> String {
        if tokens >= 1_000_000 {
            let m = Double(tokens) / 1_000_000.0
            return m.truncatingRemainder(dividingBy: 1) == 0 ? "\(Int(m))M" : String(format: "%.1fM", m)
        }
        return "\(tokens / 1000)k"
    }

    private var hasMetricRows: Bool {
        (modelName?.isEmpty == false)
            || telemetry?.displayTps != nil
            || telemetry?.ttftMs != nil
            || telemetry?.cacheHitRate != nil
    }

    var body: some View {
        ViewThatFits(in: .vertical) {
            popoverContent.fixedSize(horizontal: false, vertical: true)
            // Short on room (keyboard up, a phone in landscape): scroll instead of shrinking the numbers.
            ScrollView { popoverContent.fixedSize(horizontal: false, vertical: true) }
        }
        .frame(idealWidth: 448, maxWidth: 448)
        .background(Theme.nexAgentSurface)
    }

    private var popoverContent: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .top, spacing: 14) {
                liquidTubeColumn.frame(width: 108)
                VStack(alignment: .leading, spacing: 8) {
                    contextColumn
                    quotaSection
                }
                .frame(minWidth: 238, maxWidth: .infinity)
            }
            VStack(alignment: .leading, spacing: 10) {
                HStack(alignment: .top, spacing: 8) {
                    liquidTubeColumn.frame(width: 94)
                    contextColumn
                }
                quotaSection
            }
        }
        .padding(14)
    }

    private var liquidTubeColumn: some View {
        let fillRatio = share.map { max(0.08, min(1.0, $0)) } ?? 0.06
        let speed = telemetry?.displayTps
        return VStack(spacing: 8) {
            HStack {
                Text("CTX").font(Theme.font(10, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
                Spacer()
                Text(share == nil ? "--" : "\(pct)%").font(Theme.font(12, weight: .semibold).monospacedDigit()).foregroundStyle(Theme.nexAgentInk)
            }
            ZStack(alignment: .trailing) {
                HStack(spacing: 4) {
                    ZStack(alignment: .bottom) {
                        Capsule()
                            .fill(Theme.nexAgentSurface.opacity(0.65))
                        GeometryReader { geo in
                            VStack {
                                Spacer(minLength: 0)
                                ZStack(alignment: .top) {
                                    RoundedRectangle(cornerRadius: 16, style: .continuous)
                                        .fill(liquidGradient)
                                    Capsule()
                                        .fill(Color.white.opacity(0.38))
                                        .frame(height: 5)
                                        .padding(.horizontal, 4)
                                        .padding(.top, 2)
                                }
                                .frame(height: geo.size.height * fillRatio)
                            }
                            .padding(2.5)
                        }
                        Capsule()
                            .fill(
                                LinearGradient(
                                    colors: [Color.white.opacity(0.45), Color.white.opacity(0.05)],
                                    startPoint: .top, endPoint: .bottom
                                )
                            )
                            .frame(width: 5)
                            .padding(.vertical, 8)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.leading, 5)
                        Capsule()
                            .strokeBorder(Theme.nexAgentBorderStrong, lineWidth: 1.5)
                    }
                    .frame(width: 34, height: 148)
                    .clipShape(Capsule())

                    VStack(alignment: .leading, spacing: 0) {
                        Spacer()
                        ForEach(ticks, id: \.0) { tick in
                            Text("-\(tick.1)")
                                .font(Theme.font(9.5).monospacedDigit())
                                .foregroundStyle(Theme.nexAgentMuted)
                            Spacer()
                        }
                    }
                    .frame(height: 142)
                }
            }
            if let speed {
                Text("\(AgentComposerTelemetrySnapshot.formatTps(speed)) tok/s")
                    .font(Theme.font(11, weight: .semibold).monospacedDigit())
                    .foregroundStyle(Theme.nexAgentMuted)
            }
        }
        .padding(.vertical, 10).padding(.horizontal, 8)
        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.nexAgentBorder, lineWidth: 1))
    }

    private var contextColumn: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline) {
                Text(contextTitle)
                    .font(Theme.font(12.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                Spacer()
                if let usage {
                    Text(share != nil ? "\(pct)%" : CliContext.tokens(usage.used))
                        .font(Theme.font(13.5, weight: .semibold).monospacedDigit())
                        .foregroundStyle(Theme.nexAgentInk)
                }
            }

            if let share {
                GeometryReader { geo in
                    ZStack(alignment: .leading) {
                        Capsule().fill(Theme.nexAgentInset)
                        Capsule().fill(barGradient).frame(width: max(4, geo.size.width * min(1, share)))
                    }
                }
                .frame(height: 6)
            }
            HStack(spacing: 6) {
                if let usage {
                    let limit = share == nil ? "" : " / \(CliContext.tokens(usage.window ?? 0))"
                    Text("已用 \(CliContext.tokens(usage.used))\(limit) tokens")
                        .font(Theme.font(11.5).monospacedDigit())
                        .minimumScaleFactor(0.85)
                } else {
                    Text("暂无记录").font(.caption)
                }
                if let onCompact {
                    Spacer(minLength: 0)
                    Button {
                        if let onClose { onClose() } else { dismiss() }
                        onCompact()
                    } label: {
                        Text("压缩")
                            .font(Theme.font(12, weight: .medium))
                            .foregroundStyle(Theme.onInk)
                            .frame(width: 44, height: 24)
                            .background(Theme.ink, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                            #if os(iOS)
                            .frame(height: 44)
                            #endif
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel("压缩上下文")
                    .disabled(compactDisabled)
                }
            }
            .foregroundStyle(Theme.nexAgentMuted)

            if hasMetricRows {
                Divider().overlay(Theme.nexAgentBorder)
                VStack(spacing: 6) {
                    if let modelName, !modelName.isEmpty {
                        metricRow("当前模型", modelName)
                    }
                    if let tps = telemetry?.displayTps {
                        metricRow("TPS", "\(AgentComposerTelemetrySnapshot.formatTps(tps)) tok/s")
                    }
                    if let ttft = telemetry?.ttftMs {
                        metricRow("TTFT", AgentComposerTelemetrySnapshot.formatTtft(ttft))
                    }
                    if let cache = telemetry?.cacheHitRate {
                        metricRow("缓存", String(format: "%.1f%%", cache))
                    }
                }
            }
        }
    }

    @ViewBuilder
    private var quotaSection: some View {
        if let telemetry, telemetry.showsQuota {
            Divider().overlay(Theme.nexAgentBorder)
            quotaDetails(telemetry)
        }
    }

    private func quotaSampleTime(_ date: Date) -> some View {
        let calendar = Calendar.current
        let clock = String(format: "%02d:%02d", calendar.component(.hour, from: date), calendar.component(.minute, from: date))
        let day = calendar.isDateInToday(date) ? "" : "\(calendar.component(.month, from: date))/\(calendar.component(.day, from: date)) "
        let stamp = day + clock
        return ViewThatFits(in: .horizontal) {
            Text("采样于 " + stamp).fixedSize()
            Text(stamp).minimumScaleFactor(0.85)
        }
        .font(Theme.font(11).monospacedDigit())
        .foregroundStyle(Theme.nexAgentMuted)
        .accessibilityLabel("采样于 " + stamp)
    }

    private func quotaDetails(_ telemetry: AgentComposerTelemetrySnapshot) -> some View {
        let account = telemetry.selectedAccount(selectedAccountID)
        let accounts = telemetry.accounts
        let tone = telemetry.quotaMessage == nil ? account?.statusTone ?? "idle" : "tight"
        let color = statusColor(refreshingQuotas ? "idle" : tone)
        let status = refreshingQuotas ? "正在刷新" : (telemetry.quotaMessage ?? account?.statusLabel)
        return VStack(alignment: .leading, spacing: 7) {
            HStack(spacing: 5) {
                Text("账号额度").font(Theme.font(12, weight: .semibold)).fixedSize()
                if let label = status {
                    Text(label).font(Theme.font(10.5, weight: .medium))
                        .foregroundStyle(color)
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .background(color.opacity(0.12), in: Capsule()).fixedSize()
                }
                Spacer(minLength: 0)
                if let time = account?.sampledAt { quotaSampleTime(time) }
                if telemetry.canRefreshQuotas {
                    Button {
                        refreshingQuotas = true
                        Task { @MainActor in
                            defer { refreshingQuotas = false }
                            await refreshQuotas()
                        }
                    } label: {
                        Group {
                            if refreshingQuotas { ProgressView().controlSize(.small) }
                            else { Image(systemName: "arrow.clockwise").font(.system(size: 12)) }
                        }
                        .frame(width: 44, height: 44).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain).foregroundStyle(Theme.nexAgentMuted)
                    .disabled(refreshingQuotas)
                    .accessibilityLabel(refreshingQuotas ? "正在刷新额度" : "刷新额度")
                    .padding(.vertical, -6)
                }
            }
            .lineLimit(1)
            if let account {
                if accounts.count > 1 {
                    Menu {
                        ForEach(accounts) { item in
                            Button {
                                selectedAccountID = item.id
                            } label: {
                                if account.id == item.id {
                                    Label(item.title + " · " + item.preview, systemImage: "checkmark")
                                } else {
                                    Text(item.title + " · " + item.preview)
                                }
                                if !item.details.isEmpty { Text(item.details) }
                            }
                        }
                    } label: {
                        quotaLabel(account, selectable: true)
                    }
                    .menuIndicator(.hidden)
                    .buttonStyle(.plain)
                    .accessibilityLabel("选择额度账号，当前" + account.title)
                } else {
                    quotaLabel(account, selectable: false)
                }
                if !account.windows.isEmpty {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(account.windows) { win in quotaWindowRow(win) }
                    }
                }
            }
        }
        .onChange(of: account?.id) { _, _ in
            hoveredWindowId = nil
            expandedWindows.removeAll()
        }
    }

    private func quotaLabel(_ account: AgentQuotaAccountInfo, selectable: Bool) -> some View {
        HStack(spacing: 7) {
            if let engine = account.engine { AgentEngineIcon(engine: engine, tone: .idle, size: 20, showStatusDot: false) }
            VStack(alignment: .leading, spacing: 2) {
                Text(account.title).font(Theme.font(12, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk).lineLimit(1)
                if !account.details.isEmpty {
                    Text(account.details).font(Theme.font(11)).foregroundStyle(Theme.nexAgentMuted).lineLimit(2)
                }
            }
            Spacer(minLength: 0)
            if selectable { Image(systemName: "chevron.down").font(.caption2).foregroundStyle(Theme.nexAgentAccent) }
        }
        .padding(.horizontal, 9).padding(.vertical, 6).frame(minHeight: 46)
        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Theme.nexAgentBorder))
        .contentShape(Rectangle())
    }

    @ViewBuilder
    private func quotaWindowRow(_ win: AgentQuotaWindowInfo) -> some View {
        let hasReset = win.resetsIn != nil
        let expanded = hasReset && expandedWindows.contains(win.id)
        let showReset = hasReset && !expanded && hoveredWindowId == win.id
        let clamped = max(0, min(100, win.remainingPercent))
        let row = VStack(alignment: .leading, spacing: 5) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Text(win.label)
                    .font(Theme.font(11.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(2)
                Spacer(minLength: 8)
                Text("剩余 " + win.remainingText)
                    .font(Theme.font(11.5, weight: .medium).monospacedDigit())
                    .foregroundStyle(Theme.nexAgentInk)
                    .fixedSize()
            }
            GeometryReader { geo in
                ZStack(alignment: .leading) {
                    Capsule().fill(Theme.nexAgentInset)
                    Capsule()
                        .fill(quotaBarGradient(remaining: clamped))
                        .frame(width: geo.size.width * CGFloat(clamped) / 100.0)
                }
            }
            .frame(height: 6)
            if expanded, let resetsIn = win.resetsIn {
                Text("\(resetsIn) 后重置")
                    .font(Theme.font(11.5).monospacedDigit())
                    .foregroundStyle(Theme.nexAgentMuted)
                    .frame(maxWidth: .infinity, alignment: .trailing)
            }
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 4)
        #if os(iOS)
        .frame(minHeight: hasReset ? 44 : nil)
        #endif
        .background(
            (expanded || showReset) ? Theme.nexAgentInset.opacity(0.75) : Color.clear,
            in: RoundedRectangle(cornerRadius: 8, style: .continuous)
        )
        .padding(.horizontal, -6)
        .contentShape(Rectangle())
        .overlay(alignment: .topTrailing) {
            if showReset, let resetsIn = win.resetsIn {
                Text("\(resetsIn) 后重置")
                    .font(Theme.font(11, weight: .medium).monospacedDigit())
                    .foregroundStyle(Theme.nexAgentInk)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(
                        RoundedRectangle(cornerRadius: 8, style: .continuous)
                            .strokeBorder(Theme.nexAgentBorderStrong, lineWidth: 1)
                    )
                    .shadow(color: .black.opacity(0.12), radius: 6, y: 2)
                    .fixedSize()
                    .offset(y: -26)
                    .allowsHitTesting(false)
            }
        }
        if hasReset {
            Button {
                hoveredWindowId = nil
                if expanded { expandedWindows.remove(win.id) }
                else { expandedWindows.insert(win.id) }
            } label: { row }
            .buttonStyle(.plain)
            .accessibilityHint(expanded ? "收起重置时间" : "展开重置时间")
            .zIndex(showReset ? 10 : 0)
            .onHover { hovering in
                if hovering { hoveredWindowId = win.id }
                else if hoveredWindowId == win.id { hoveredWindowId = nil }
            }
        } else {
            row
        }
    }

    private func quotaBarGradient(remaining: Double) -> LinearGradient {
        if remaining <= 5 {
            return LinearGradient(colors: [Color(hex: 0xF87171), Color(hex: 0xDC2626)], startPoint: .leading, endPoint: .trailing)
        }
        if remaining <= 25 {
            return LinearGradient(colors: [Color(hex: 0xF59E0B), Color(hex: 0xD97706)], startPoint: .leading, endPoint: .trailing)
        }
        return LinearGradient(colors: [Theme.nexAgentAccent, Theme.nexAgentAccent2], startPoint: .leading, endPoint: .trailing)
    }

    private func metricRow(_ title: String, _ value: String) -> some View {
        HStack {
            Text(title).foregroundStyle(Theme.nexAgentMuted)
            Spacer(minLength: 8)
            Text(value)
                .fontWeight(.medium)
                .foregroundStyle(Theme.nexAgentInk)
                .multilineTextAlignment(.trailing)
        }
        .font(Theme.font(12).monospacedDigit())
    }

    private func statusColor(_ tone: String) -> Color {
        switch tone {
        case "exhaust": Theme.nexAgentDanger
        case "tight": Theme.nexAgentWarn
        case "ok": Theme.nexAgentTPS
        default: Theme.nexAgentMuted
        }
    }
}
