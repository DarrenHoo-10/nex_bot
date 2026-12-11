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

struct AgentQuotaProviderInfo: Identifiable, Sendable {
    let id: String
    let label: String
    let statusLabel: String
    let statusTone: String
    let fiveHour: AgentQuotaWindowInfo?
    let weekly: AgentQuotaWindowInfo?
    let windows: [AgentQuotaWindowInfo]
}

struct AgentComposerTelemetrySnapshot: Sendable {
    let fiveHour: AgentQuotaWindowInfo?
    let weekly: AgentQuotaWindowInfo?
    let providers: [AgentQuotaProviderInfo]
    let preferredProviderId: String?
    let displayTps: Double?
    let ttftMs: Double?
    let cacheHitRate: Double?

    var hasInlinePills: Bool { fiveHour != nil || weekly != nil || displayTps != nil || cacheHitRate != nil }

    static func build(
        overview: CliStatsOverviewResponse?,
        quotas: CliStatsQuotasResponse?,
        isRunning: Bool,
        engine: CliEngine,
        deviceId: String,
        sessionTelemetry: CliSessionTelemetry? = nil
    ) -> AgentComposerTelemetrySnapshot {
        let providers = buildProviders(quotas: quotas, deviceId: deviceId)
        let preferredKey = engineProviderKey(engine)
        let preferred = providers.first(where: { $0.id == preferredKey })

        let summary = (overview?.configured == true) ? overview?.summary : nil
        let cacheRate: Double? = summary?.cacheHitRate.value.flatMap { raw in
            guard raw.isFinite else { return nil }
            let pct = raw <= 1 ? raw * 100 : raw
            return min(100, max(0, pct))
        }
        let liveTps = isRunning && sessionTelemetry?.streaming == true ? sanitizeTps(sessionTelemetry?.liveTps) : nil
        let ttftMs = sanitizeTtft(sessionTelemetry?.ttftMs)

        return AgentComposerTelemetrySnapshot(
            fiveHour: preferred?.fiveHour,
            weekly: preferred?.weekly,
            providers: providers,
            preferredProviderId: preferred?.id,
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

    private static func engineProviderKey(_ engine: CliEngine) -> String {
        switch engine {
        case .agy: "gemini"
        case .claude: "claude"
        case .codex: "codex"
        case .zcode: "zcode"
        }
    }

    private static func normalizeProviderKey(harnessId: String, provider: String?) -> String {
        if ["agy", "antigravity"].contains(harnessId.lowercased()) { return "gemini" }
        let raw = (provider?.isEmpty == false ? provider! : harnessId).lowercased()
        if raw.contains("gemini") || raw.contains("antigravity") || raw == "agy" { return "gemini" }
        if raw.contains("claude") { return "claude" }
        if raw.contains("codex") || raw.contains("openai") || raw.contains("gpt") { return "codex" }
        if raw.contains("zcode") || raw.contains("glm") { return "zcode" }
        return raw.isEmpty ? "agent" : raw
    }

    private static func providerDisplayName(_ id: String) -> String {
        switch id {
        case "gemini": "Gemini"
        case "claude": "Claude"
        case "codex": "Codex"
        case "zcode": "ZCode"
        default: id.prefix(1).uppercased() + id.dropFirst()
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

    private static func buildProviders(quotas: CliStatsQuotasResponse?, deviceId: String) -> [AgentQuotaProviderInfo] {
        guard let quotas, quotas.configured, !quotas.devices.isEmpty else { return [] }
        let now = Date()
        var order: [String] = []
        var grouped: [String: [AgentQuotaWindowInfo]] = [:]
        for device in quotas.devices {
            for agent in device.agents {
                let status = agent.displayStatus(at: now)
                guard device.deviceId == deviceId || device.installationId == deviceId ||
                        agent.sources?.contains(where: { $0.deviceId == deviceId || $0.installationId == deviceId }) == true,
                      status == "ready" || status == "ok" else { continue }
                for win in agent.windows {
                    if let raw = win.resetsAt, (raw > 1e12 ? raw / 1000 : raw) <= now.timeIntervalSince1970 { continue }
                    let key = normalizeProviderKey(harnessId: agent.harnessId, provider: win.provider)
                    let used = min(100, max(0, win.usedPercent))
                    let remaining = ((100 - used) * 100).rounded() / 100
                    let windowLabel: String = switch win.windowMinutes {
                    case 300: "5h窗口"
                    case 10080: "周额度"
                    case 1440: "每日额度"
                    default: win.label
                    }
                    let isAgy = ["agy", "antigravity"].contains(agent.harnessId.lowercased())
                    let scope = isAgy && win.provider != "Google" ? win.provider : nil
                    let label = [windowLabel, scope].compactMap { $0 }.joined(separator: " · ")
                    let mapped = AgentQuotaWindowInfo(
                        label: label,
                        remainingPercent: remaining,
                        windowMinutes: win.windowMinutes,
                        resetsIn: formatCountdown(resetsAt: win.resetsAt),
                        scope: scope
                    )
                    if grouped[key] == nil {
                        order.append(key)
                        grouped[key] = [mapped]
                    } else if grouped[key]?.contains(where: { $0.label == label }) == false {
                        grouped[key]?.append(mapped)
                    }
                }
            }
        }
        return order.compactMap { key in
            guard let windows = grouped[key], !windows.isEmpty else { return nil }
            let fiveHour = summaryWindow(windows, minutes: 300)
            let weekly = summaryWindow(windows, minutes: 10080)
            let (statusLabel, statusTone): (String, String) = {
                if windows.contains(where: { $0.remainingPercent <= 5 }) { return ("紧张", "exhaust") }
                if windows.contains(where: { $0.remainingPercent <= 25 }) { return ("偏紧", "tight") }
                if windows.contains(where: { $0.remainingPercent > 0 }) { return ("充裕", "ok") }
                return ("空闲", "idle")
            }()
            return AgentQuotaProviderInfo(
                id: key,
                label: providerDisplayName(key),
                statusLabel: statusLabel,
                statusTone: statusTone,
                fiveHour: fiveHour,
                weekly: weekly,
                windows: windows
            )
        }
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

    var body: some View {
        HStack(alignment: .bottom, spacing: 5) {
            petButton(delay: 0.0) { miniImpSprite }
            petButton(delay: 0.15, showSparkle: true) { cloudCatSprite }
            petButton(delay: 0.30, showSparkle: true) { terracottaBotSprite }
            petButton(delay: 0.45, showSparkle: true) { violetBuddySprite }
        }
        .onAppear {
            guard !reduceMotion else { return }
            withAnimation(.easeInOut(duration: 1.7).repeatForever(autoreverses: true)) {
                bobbing = true
            }
        }
        .onChange(of: celebrateNonce) { _, _ in
            triggerCelebration()
        }
        .accessibilityHidden(true)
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
                        reduceMotion ? nil : .easeInOut(duration: running ? 0.55 : 1.7).repeatForever(autoreverses: true).delay(delay),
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

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue
    @State private var open = false

    private var ringColor: Color {
        switch CliContext.level(usage) {
        case .full: Theme.nexAgentDanger
        case .high: Theme.nexAgentWarn
        default: Theme.nexAgentAccent
        }
    }

    var body: some View {
        let _ = nexAgentSkinRaw
        HStack(spacing: 4) {
            #if os(macOS)
            if let quota = telemetry?.fiveHour ?? telemetry?.weekly {
                telemetryPill {
                    Text(quota.windowMinutes == 300 ? "5h 剩余" : "周窗口剩余").foregroundStyle(Theme.nexAgentMuted)
                    Text(quota.remainingText).fontWeight(.semibold).foregroundStyle(quotaColor(remaining: quota.remainingPercent))
                }
                .help("\(quota.label) · 剩余 \(quota.remainingText)\(quota.resetsIn.map { " · \($0) 后重置" } ?? "")")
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
                open.toggle()
            } label: {
                HStack(spacing: 4) {
                    ZStack {
                        if let share = CliContext.share(usage) {
                            Circle().stroke(Theme.nexAgentBorder, lineWidth: 2.2)
                            Circle().trim(from: 0, to: max(0.04, share))
                                .stroke(ringColor, style: StrokeStyle(lineWidth: 2.2, lineCap: .round))
                                .rotationEffect(.degrees(-90))
                        } else {
                            Circle().stroke(Theme.nexAgentMuted, style: StrokeStyle(lineWidth: 1.4, dash: [2, 2]))
                        }
                    }
                    .frame(width: 15, height: 15)
                    if let share = CliContext.share(usage) {
                        Text("\(Int((share * 100).rounded()))%")
                            .font(.system(size: 11.5, weight: .semibold).monospacedDigit())
                            .foregroundStyle(Theme.nexAgentInk)
                    }
                }
                .padding(.horizontal, 6).padding(.vertical, 4)
                .background(open ? Theme.nexAgentSoft : Color.clear, in: RoundedRectangle(cornerRadius: 8))
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(CliContext.summary(usage))
            .accessibilityLabel(CliContext.summary(usage))
        }
        .popover(isPresented: $open, arrowEdge: .top) {
            AgentTelemetryPopover(usage: usage, modelName: modelName, telemetry: telemetry)
                #if os(iOS)
                .presentationCompactAdaptation(.popover)
                #endif
        }
    }

    private func telemetryPill<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        Button {
            onPulse()
            open.toggle()
        } label: {
            HStack(spacing: 3, content: content)
                .font(.system(size: 11.5).monospacedDigit())
                .padding(.horizontal, 7).padding(.vertical, 4)
                .background(open ? Theme.nexAgentSoft : Theme.nexAgentInset.opacity(0.65), in: RoundedRectangle(cornerRadius: 8))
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

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.atelier.rawValue
    @State private var selectedProviderId = ""
    @State private var hoveredWindowId: String?

    private var share: Double? { CliContext.share(usage) }
    private var pct: Int { share.map { Int(($0 * 100).rounded()) } ?? 0 }

    private var liquidGradient: LinearGradient {
        switch CliContext.level(usage) {
        case .full:
            LinearGradient(colors: [Color(hex: 0xFB7185), Color(hex: 0xDC2626), Color(hex: 0x881337)], startPoint: .top, endPoint: .bottom)
        case .high:
            LinearGradient(colors: [Color(hex: 0xFBBF24), Color(hex: 0xD97706), Color(hex: 0x9A3412)], startPoint: .top, endPoint: .bottom)
        default:
            LinearGradient(colors: [Theme.nexAgentAccent2, Theme.nexAgentAccent, Theme.nexAgentSolid], startPoint: .top, endPoint: .bottom)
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

    private var activeProvider: AgentQuotaProviderInfo? {
        guard let list = telemetry?.providers, !list.isEmpty else { return nil }
        return list.first(where: { $0.id == selectedProviderId })
            ?? list.first(where: { $0.id == telemetry?.preferredProviderId })
            ?? list.first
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
            || telemetry?.fiveHour != nil
            || telemetry?.displayTps != nil
            || telemetry?.ttftMs != nil
            || telemetry?.cacheHitRate != nil
    }

    var body: some View {
        let _ = nexAgentSkinRaw
        ViewThatFits(in: .vertical) {
            popoverContent.fixedSize(horizontal: false, vertical: true)
            GeometryReader { available in
                let height = available.size.height
                popoverContent
                    .frame(width: available.size.width)
                    .fixedSize(horizontal: false, vertical: true)
                    .visualEffect { content, geometry in
                        content.scaleEffect(min(1, height / max(1, geometry.size.height)), anchor: .top)
                    }
            }
        }
        .frame(idealWidth: 448, maxWidth: 448)
        .background(Theme.nexAgentSurface)
        .onAppear {
            if selectedProviderId.isEmpty {
                selectedProviderId = telemetry?.preferredProviderId ?? telemetry?.providers.first?.id ?? ""
            }
        }
    }

    private var popoverContent: some View {
        ViewThatFits(in: .horizontal) {
            HStack(alignment: .top, spacing: 14) {
                liquidTubeColumn.frame(width: 108)
                detailsColumn.frame(minWidth: 238, maxWidth: .infinity)
            }
            HStack(alignment: .top, spacing: 8) {
                liquidTubeColumn.frame(width: 94)
                detailsColumn
            }
        }
        .padding(14)
    }

    private var liquidTubeColumn: some View {
        let fillRatio = share.map { max(0.08, min(1.0, $0)) } ?? 0.06
        let speed = telemetry?.displayTps
        return VStack(spacing: 8) {
            HStack {
                Text("CTX").font(.system(size: 10, weight: .bold)).foregroundStyle(Theme.nexAgentMuted)
                Spacer()
                Text(share == nil ? "--" : "\(pct)%").font(.system(size: 12, weight: .bold).monospacedDigit()).foregroundStyle(Theme.nexAgentInk)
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
                                .font(.system(size: 9.5).monospacedDigit())
                                .foregroundStyle(Theme.nexAgentMuted)
                            Spacer()
                        }
                    }
                    .frame(height: 142)
                }
            }
            if let speed {
                Text("\(AgentComposerTelemetrySnapshot.formatTps(speed)) tok/s")
                    .font(.system(size: 11, weight: .semibold).monospacedDigit())
                    .foregroundStyle(Theme.nexAgentMuted)
            }
        }
        .padding(.vertical, 10).padding(.horizontal, 8)
        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).strokeBorder(Theme.nexAgentBorder, lineWidth: 1))
    }

    private var detailsColumn: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline) {
                Text("上下文窗口")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                Spacer()
                if let usage {
                    Text(share != nil ? "\(pct)%" : CliContext.tokens(usage.used))
                        .font(.system(size: 13.5, weight: .bold).monospacedDigit())
                        .foregroundStyle(Theme.nexAgentInk)
                }
            }

            if let usage {
                if let share {
                    GeometryReader { geo in
                        ZStack(alignment: .leading) {
                            Capsule().fill(Theme.nexAgentInset)
                            Capsule().fill(barGradient).frame(width: max(4, geo.size.width * share))
                        }
                    }
                    .frame(height: 6)
                    Text("已用 \(CliContext.tokens(usage.used)) / \(CliContext.tokens(usage.window ?? 0)) tokens")
                        .font(.system(size: 11.5).monospacedDigit())
                        .foregroundStyle(Theme.nexAgentMuted)
                } else {
                    Text("已用 \(CliContext.tokens(usage.used)) tokens")
                        .font(.system(size: 11.5).monospacedDigit())
                        .foregroundStyle(Theme.nexAgentMuted)
                }
            } else {
                Text("暂无记录").font(.caption).foregroundStyle(Theme.nexAgentMuted)
            }

            if hasMetricRows {
                Divider().overlay(Theme.nexAgentBorder)
                VStack(spacing: 6) {
                    if let modelName, !modelName.isEmpty {
                        metricRow("当前模型", modelName)
                    }
                    if let five = telemetry?.fiveHour {
                        metricRow("5h 剩余" + (five.scope.map { " · " + $0 } ?? ""), "\(five.remainingText)\(five.resetsIn.map { " · \($0)" } ?? "")")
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

            if let activeProvider {
                Divider().overlay(Theme.nexAgentBorder)
                VStack(alignment: .leading, spacing: 7) {
                    HStack {
                        HStack(spacing: 6) {
                            Text(activeProvider.label).font(.system(size: 12, weight: .semibold)).foregroundStyle(Theme.nexAgentInk)
                            Text(activeProvider.statusLabel)
                                .font(.system(size: 10, weight: .semibold))
                                .foregroundStyle(statusColor(activeProvider.statusTone))
                                .padding(.horizontal, 6).padding(.vertical, 2)
                                .background(statusColor(activeProvider.statusTone).opacity(0.14), in: Capsule())
                        }
                        Spacer()
                        if let providers = telemetry?.providers, providers.count > 1 {
                            HStack(spacing: 2) {
                                ForEach(providers) { p in
                                    Button {
                                        hoveredWindowId = nil
                                        selectedProviderId = p.id
                                    } label: {
                                        Text(p.label)
                                            .font(.system(size: 10.5, weight: p.id == activeProvider.id ? .semibold : .regular))
                                            .foregroundStyle(p.id == activeProvider.id ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                                            .padding(.horizontal, 7).padding(.vertical, 2)
                                            .background(p.id == activeProvider.id ? Theme.nexAgentSurface : Color.clear, in: Capsule())
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                            .padding(2)
                            .background(Theme.nexAgentInset, in: Capsule())
                        }
                    }

                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(activeProvider.windows) { win in
                            quotaWindowRow(win)
                        }
                    }
                }
            }
        }
    }

    private func quotaWindowRow(_ win: AgentQuotaWindowInfo) -> some View {
        let hasReset = win.resetsIn != nil
        let showReset = hasReset && hoveredWindowId == win.id
        let clamped = max(0, min(100, win.remainingPercent))
        return VStack(alignment: .leading, spacing: 5) {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Text(win.label)
                    .font(.system(size: 11.5))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .lineLimit(2)
                Spacer(minLength: 8)
                Text("剩余 \(win.remainingText)")
                    .font(.system(size: 11.5, weight: .medium).monospacedDigit())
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
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 4)
        .background(
            showReset ? Theme.nexAgentInset.opacity(0.75) : Color.clear,
            in: RoundedRectangle(cornerRadius: 8, style: .continuous)
        )
        .padding(.horizontal, -6)
        .contentShape(Rectangle())
        .overlay(alignment: .topTrailing) {
            if showReset, let resetsIn = win.resetsIn {
                Text("\(resetsIn) 后重置")
                    .font(.system(size: 11, weight: .medium).monospacedDigit())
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
        .zIndex(showReset ? 10 : 0)
        .onHover { hovering in
            guard hasReset else { return }
            if hovering {
                hoveredWindowId = win.id
            } else if hoveredWindowId == win.id {
                hoveredWindowId = nil
            }
        }
        #if os(iOS)
        .onTapGesture {
            guard hasReset else { return }
            hoveredWindowId = (hoveredWindowId == win.id) ? nil : win.id
        }
        #endif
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
        .font(.system(size: 12).monospacedDigit())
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
