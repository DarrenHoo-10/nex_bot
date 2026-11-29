import SwiftUI
import NexClientKit

/// Native macOS & iOS unified statistics dashboard (`NexAgent × TokenDance`).
/// Consumes Core BFF `/api/cli-agents/stats/{overview,models,skills,quotas}` and
/// tracks the selected `NexAgentSkin` live via `@AppStorage`.
struct AgentStatsView: View {
    let client: CoreClient
    let devices: [CliDevice]
    var active: Bool = true

    private enum StatsTab: String, CaseIterable, Identifiable {
        case overview = "总览"
        case models = "模型与效率"
        case quotas = "配额监控"
        case skills = "Skill"
        var id: String { rawValue }
        var icon: String {
            switch self {
            case .overview: "waveform.path.ecg"
            case .models: "cpu"
            case .quotas: "gauge.with.dots.needle.67percent"
            case .skills: "sparkles"
            }
        }
    }

    private enum StatsRange: String, CaseIterable, Identifiable {
        case today = "today"
        case d7 = "7d"
        case d30 = "30d"
        case d90 = "90d"
        var id: String { rawValue }
        var label: String {
            switch self {
            case .today: "今日"
            case .d7: "7 天"
            case .d30: "30 天"
            case .d90: "90 天"
            }
        }
    }

    private enum TrendView: String, CaseIterable, Identifiable {
        case byModel = "by_model"
        case byHarness = "by_harness"
        case tps = "tps"
        case cache = "cache"
        var id: String { rawValue }
        var label: String {
            switch self {
            case .byModel: "按模型"
            case .byHarness: "按 Agent"
            case .tps: "TPS"
            case .cache: "缓存"
            }
        }
    }

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.prism.rawValue
    @State private var tab: StatsTab = .overview
    @State private var range: StatsRange = .d30
    @State private var selectedDevice = ""
    @State private var trendView: TrendView = .byModel
    @State private var refreshTick = 0

    @State private var overview: CliStatsOverviewResponse?
    @State private var modelsData: CliStatsModelsResponse?
    @State private var quotasData: CliStatsQuotasResponse?
    @State private var skillsData: CliStatsSkillsResponse?
    @State private var loading = false
    @State private var errorText = ""

    private var palette: NexAgentPalette {
        (NexAgentSkin(rawValue: nexAgentSkinRaw) ?? .prism).palette
    }
    private var statsAccent: Color { Color(hex: 0x6366F1) }

    private var deviceOptions: [CliStatsDeviceOption] {
        if let list = overview?.devices, !list.isEmpty { return list }
        return devices.map {
            CliStatsDeviceOption(
                installationId: $0.id,
                deviceId: $0.id,
                deviceName: $0.name,
                osType: "",
                online: $0.online,
                collectorOwner: nil,
                lastSeenAt: nil
            )
        }
    }

    private var activeConfigured: Bool? {
        switch tab {
        case .overview: overview?.configured
        case .models: modelsData?.configured
        case .quotas: quotasData?.configured
        case .skills: skillsData?.configured
        }
    }

    private var activeError: String {
        if !errorText.isEmpty { return errorText }
        switch tab {
        case .overview: return overview?.error ?? ""
        case .models: return modelsData?.error ?? ""
        case .quotas: return quotasData?.error ?? ""
        case .skills: return skillsData?.error ?? ""
        }
    }

    private var taskKey: String {
        "\(tab.rawValue)|\(range.rawValue)|\(selectedDevice)|\(trendView == .byHarness ? "h" : "m")|\(refreshTick)"
    }

    var body: some View {
        let p = palette
        VStack(spacing: 0) {
            header(p)
            tabBar(p)
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    if activeConfigured == false {
                        emptyCard(p, title: "统计服务未连接", subtitle: "Core 尚未配置 TokenDance 统计通道")
                    } else if !activeError.isEmpty {
                        errorCard(p, message: activeError)
                    } else {
                        switch tab {
                        case .overview: overviewContent(p)
                        case .models: modelsContent(p)
                        case .quotas: quotasContent(p)
                        case .skills: skillsContent(p)
                        }
                    }
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 16)
                .frame(maxWidth: 1040, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
        }
        .background(p.canvas)
        .navigationTitle("用量统计")
        .task(id: "\(active)|\(taskKey)") {
            guard active else { return }
            await loadActiveTab()
        }
    }

    // MARK: - Header & Tabs

    private func header(_ p: NexAgentPalette) -> some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: 10) {
                Text("用量统计")
                    .font(.system(size: 17, weight: .bold))
                    .foregroundStyle(p.ink)
                Spacer(minLength: 8)
                headerControls(p)
            }
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Text("用量统计")
                        .font(.system(size: 17, weight: .bold))
                        .foregroundStyle(p.ink)
                    Spacer()
                    refreshButton(p)
                }
                HStack(spacing: 8) {
                    if tab != .quotas { rangePicker(p) }
                    if !deviceOptions.isEmpty { deviceMenu(p) }
                }
            }
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 12)
        .overlay(alignment: .bottom) { Rectangle().fill(p.border).frame(height: 1) }
    }

    private func headerControls(_ p: NexAgentPalette) -> some View {
        HStack(spacing: 8) {
            if tab != .quotas { rangePicker(p) }
            if !deviceOptions.isEmpty { deviceMenu(p) }
            refreshButton(p)
        }
    }

    private func rangePicker(_ p: NexAgentPalette) -> some View {
        HStack(spacing: 2) {
            ForEach(StatsRange.allCases) { item in
                let active = range == item
                Button {
                    range = item
                } label: {
                    Text(item.label)
                        .font(.system(size: 11.5, weight: active ? .semibold : .medium))
                        .foregroundStyle(active ? p.ink : p.muted)
                        .padding(.horizontal, 9)
                        .padding(.vertical, 5)
                        .background(active ? p.surface : .clear, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                .buttonStyle(.plain)
            }
        }
        .padding(3)
        .background(p.inset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(p.border))
    }

    private func deviceMenu(_ p: NexAgentPalette) -> some View {
        let currentLabel: String = {
            if selectedDevice.isEmpty { return "全部设备" }
            if let match = deviceOptions.first(where: { $0.deviceId == selectedDevice || $0.installationId == selectedDevice }) {
                return deviceLabel(match)
            }
            return "全部设备"
        }()
        return Menu {
            Button("全部设备") { selectedDevice = "" }
            ForEach(deviceOptions) { dev in
                Button(deviceLabel(dev)) {
                    selectedDevice = dev.deviceId ?? dev.installationId
                }
            }
        } label: {
            HStack(spacing: 5) {
                Image(systemName: "desktopcomputer").font(.system(size: 11))
                Text(currentLabel).font(.system(size: 12)).lineLimit(1)
                Image(systemName: "chevron.down").font(.system(size: 9, weight: .semibold))
            }
            .foregroundStyle(p.ink)
            .padding(.horizontal, 10)
            .frame(height: 28)
            .background(p.surface, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(p.border))
        }
        #if os(macOS)
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        #endif
    }

    private func refreshButton(_ p: NexAgentPalette) -> some View {
        Button { refreshTick += 1 } label: {
            Group {
                if loading {
                    ProgressView().controlSize(.small)
                } else {
                    Image(systemName: "arrow.clockwise").font(.system(size: 12.5))
                }
            }
            .foregroundStyle(p.muted)
            .frame(width: 28, height: 28)
            .background(p.surface, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(p.border))
        }
        .buttonStyle(.plain)
        .disabled(loading)
        .help("刷新")
    }

    private func tabBar(_ p: NexAgentPalette) -> some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(StatsTab.allCases) { item in
                    let active = tab == item
                    Button { tab = item } label: {
                        VStack(spacing: 6) {
                            HStack(spacing: 5) {
                                Image(systemName: item.icon).font(.system(size: 12))
                                Text(item.rawValue).font(.system(size: 12.5, weight: active ? .semibold : .medium))
                            }
                            .foregroundStyle(active ? statsAccent : p.muted)
                            .padding(.horizontal, 10)
                            .padding(.top, 8)
                            Rectangle()
                                .fill(active ? statsAccent : .clear)
                                .frame(height: 2)
                                .clipShape(Capsule())
                        }
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 18)
        }
        .overlay(alignment: .bottom) { Rectangle().fill(p.border).frame(height: 1) }
    }

    // MARK: - Overview Tab

    @ViewBuilder
    private func overviewContent(_ p: NexAgentPalette) -> some View {
        if let summary = overview?.summary {
            let cachePct = ratePercent(summary.cacheHitRate)
            let tpsKnown = summary.outputTps.knownCount ?? 0
            let savings = formatCost(summary.estimatedSavings)
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 165), spacing: 10)], spacing: 10) {
                kpiCard(
                    p,
                    title: "输出速度 (TPS)",
                    icon: "bolt.fill",
                    value: formatTps(summary.outputTps),
                    unit: "tok/s",
                    sub: tpsKnown > 0 ? "采样 \(tpsKnown) 次 · 输出 \(formatTokens(summary.outputTokens))" : "输出 \(formatTokens(summary.outputTokens))",
                    highlight: Color(hex: 0x8B5CF6)
                )
                kpiCard(
                    p,
                    title: "缓存命中率",
                    icon: "cylinder.split.1x2.fill",
                    value: formatRate(summary.cacheHitRate),
                    unit: nil,
                    sub: "读 \(formatTokens(summary.cacheReadTokens)) · 写 \(formatTokens(summary.cacheWriteTokens))",
                    highlight: Color(hex: 0x0EA5E9),
                    progress: cachePct / 100.0
                )
                kpiCard(
                    p,
                    title: "总 Tokens",
                    icon: "square.stack.3d.up",
                    value: formatTokens(summary.totalTokens),
                    unit: nil,
                    sub: "输入 \(formatTokens(summary.inputTokens)) · 输出 \(formatTokens(summary.outputTokens))"
                )
                kpiCard(
                    p,
                    title: "会话 / 请求",
                    icon: "clock",
                    value: "\(summary.sessionCount)",
                    unit: "会话",
                    sub: "\(summary.childSessionCount > 0 ? "子会话 \(summary.childSessionCount) · " : "")\(summary.modelRequestCount) 请求 · \(formatDuration(summary.activeTimeMs))"
                )
                kpiCard(
                    p,
                    title: "估算费用",
                    icon: "dollarsign.circle",
                    value: formatCost(summary.estimatedCosts),
                    unit: nil,
                    sub: savings != "--" ? "缓存省 \(savings)" : "推理 \(formatTokens(summary.reasoningTokens))"
                )
                kpiCard(
                    p,
                    title: "代码与工具",
                    icon: "chevron.left.forwardslash.chevron.right",
                    value: "+\(formatTokens(summary.codeAddedLines))",
                    unit: "行",
                    sub: "-\(formatTokens(summary.codeRemovedLines)) · \(summary.toolCallCount) 工具 · \(summary.skillUseCount) Skill"
                )
            }

            if let data = overview {
                AgentTokenCalendarView(days: data.calendar, streak: summary.currentStreakDays, activeDays: summary.activeDays)
                hourlySection(p, distribution: data.hourlyDistribution)
            }
        } else {
            emptyCard(p, title: loading ? "正在加载统计…" : "暂无统计数据", subtitle: nil)
        }
    }

    private func kpiCard(
        _ p: NexAgentPalette,
        title: String,
        icon: String,
        value: String,
        unit: String?,
        sub: String,
        highlight: Color? = nil,
        progress: Double? = nil
    ) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack {
                Text(title).font(.system(size: 11.5, weight: .medium)).foregroundStyle(p.muted)
                Spacer()
                Image(systemName: icon).font(.system(size: 12)).foregroundStyle(highlight ?? p.muted)
            }
            HStack(alignment: .firstTextBaseline, spacing: 3) {
                Text(value)
                    .font(.system(size: 22, weight: .bold, design: .monospaced))
                    .monospacedDigit()
                    .foregroundStyle(p.ink)
                    .lineLimit(1)
                    .minimumScaleFactor(0.75)
                if let unit {
                    Text(unit).font(.system(size: 11.5, weight: .medium)).foregroundStyle(p.muted)
                }
            }
            if let progress {
                GeometryReader { proxy in
                    ZStack(alignment: .leading) {
                        Capsule().fill(p.inset)
                        Capsule()
                            .fill(highlight ?? statsAccent)
                            .frame(width: max(0, min(1, progress)) * proxy.size.width)
                    }
                }
                .frame(height: 5)
            }
            Text(sub)
                .font(.system(size: 11))
                .monospacedDigit()
                .foregroundStyle(p.muted)
                .lineLimit(1)
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background {
            if let highlight {
                LinearGradient(
                    colors: [highlight.opacity(0.11), p.surface],
                    startPoint: .topLeading,
                    endPoint: .bottomTrailing
                )
            } else {
                p.surface
            }
        }
        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(highlight?.opacity(0.35) ?? p.border)
        )
    }

    private func hourlyGradient(hour: Int, isPeak: Bool) -> LinearGradient {
        if isPeak {
            return LinearGradient(colors: [Color(hex: 0xFB7185), Color(hex: 0xF43F5E), Color(hex: 0xF97316)], startPoint: .top, endPoint: .bottom)
        }
        switch hour {
        case 0..<6:
            return LinearGradient(colors: [Color(hex: 0x818CF8), Color(hex: 0x4F46E5)], startPoint: .top, endPoint: .bottom)
        case 6..<12:
            return LinearGradient(colors: [Color(hex: 0x38BDF8), Color(hex: 0x0284C7)], startPoint: .top, endPoint: .bottom)
        case 12..<18:
            return LinearGradient(colors: [Color(hex: 0xC084FC), Color(hex: 0x7C3AED)], startPoint: .top, endPoint: .bottom)
        default:
            return LinearGradient(colors: [Color(hex: 0xFBBF24), Color(hex: 0xEA580C)], startPoint: .top, endPoint: .bottom)
        }
    }

    private func hourlySection(_ p: NexAgentPalette, distribution: CliStatsHourlyDistribution?) -> some View {
        let byHour = Dictionary((distribution?.buckets ?? []).map { ($0.hour, $0) }, uniquingKeysWith: { a, _ in a })
        let buckets = (0..<24).map { h in
            byHour[h] ?? CliStatsHourlyBucket(hour: h, totalTokens: 0, outputTokens: 0, requestCount: 0, outputTps: CliStatsMetricDouble())
        }
        let maxTokens = max(1, buckets.map(\.totalTokens).max() ?? 1)
        let peakBadge = distribution?.peakHour.map { String(format: "高峰 %02d:00", $0) } ?? "暂无高峰"

        return sectionCard(p, title: "24 小时分布", badge: peakBadge) {
            VStack(spacing: 8) {
                ZStack(alignment: .bottom) {
                    VStack {
                        ForEach(0..<3, id: \.self) { _ in
                            Divider().overlay(p.border.opacity(0.6))
                            Spacer()
                        }
                    }
                    HStack(alignment: .bottom, spacing: 4) {
                        ForEach(buckets) { bucket in
                            let ratio = bucket.totalTokens > 0 ? max(0.05, Double(bucket.totalTokens) / Double(maxTokens)) : 0.0
                            let isPeak = distribution?.peakHour == bucket.hour && bucket.totalTokens > 0
                            let tpsText = formatTps(bucket.outputTps)
                            Group {
                                if bucket.totalTokens > 0 {
                                    RoundedRectangle(cornerRadius: 3, style: .continuous)
                                        .fill(hourlyGradient(hour: bucket.hour, isPeak: isPeak))
                                        .frame(height: max(4, CGFloat(ratio) * 116))
                                } else {
                                    RoundedRectangle(cornerRadius: 2, style: .continuous)
                                        .fill(p.inset)
                                        .frame(height: 3)
                                }
                            }
                            .frame(maxWidth: .infinity)
                            .help(String(format: "%02d:00 · %@ tokens%@", bucket.hour, formatTokens(bucket.totalTokens), tpsText == "--" ? "" : " · \(tpsText) tok/s"))
                        }
                    }
                    .frame(height: 120, alignment: .bottom)
                }
                .overlay(alignment: .bottom) { Rectangle().fill(p.border).frame(height: 1) }

                HStack {
                    Text("00:00")
                    Spacer()
                    Text("06:00")
                    Spacer()
                    Text("12:00")
                    Spacer()
                    Text("18:00")
                    Spacer()
                    Text("23:00")
                }
                .font(.system(size: 10, design: .monospaced))
                .foregroundStyle(p.muted)

                HStack(spacing: 12) {
                    legendDot(Color(hex: 0x6366F1), "深夜", p)
                    legendDot(Color(hex: 0x0EA5E9), "上午", p)
                    legendDot(Color(hex: 0xA855F7), "下午", p)
                    legendDot(Color(hex: 0xF59E0B), "晚间", p)
                    legendDot(Color(hex: 0xF43F5E), "高峰", p)
                    Spacer()
                }
            }
        }
    }

    private func legendDot(_ color: Color, _ label: String, _ p: NexAgentPalette) -> some View {
        HStack(spacing: 4) {
            RoundedRectangle(cornerRadius: 2).fill(color).frame(width: 8, height: 8)
            Text(label).font(.system(size: 10.5)).foregroundStyle(p.muted)
        }
    }

    // MARK: - Models & Efficiency Tab

    @ViewBuilder
    private func modelsContent(_ p: NexAgentPalette) -> some View {
        if let data = modelsData {
            sectionCard(p, title: "趋势分析", trailing: {
                HStack(spacing: 2) {
                    ForEach(TrendView.allCases) { item in
                        let active = trendView == item
                        Button { trendView = item } label: {
                            Text(item.label)
                                .font(.system(size: 11, weight: active ? .semibold : .medium))
                                .foregroundStyle(active ? p.ink : p.muted)
                                .padding(.horizontal, 8).padding(.vertical, 4)
                                .background(active ? p.surface : .clear, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(2)
                .background(p.inset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }) {
                trendChart(p, points: data.trendPoints)
            }

            sectionCard(p, title: "模型效率明细", badge: "\(data.models.count) 个模型") {
                if data.models.isEmpty {
                    Text("暂无模型记录").font(.system(size: 12)).foregroundStyle(p.muted)
                } else {
                    let maxTps = max(1.0, data.models.compactMap(\.outputTps.value).max() ?? 1.0)
                    VStack(spacing: 8) {
                        ForEach(data.models) { item in
                            modelEfficiencyRow(p, item: item, maxTps: maxTps)
                        }
                    }
                }
            }

            sectionCard(p, title: "Agent 分布", badge: "\(data.agents.count) 个 Harness") {
                if data.agents.isEmpty {
                    Text("暂无 Agent 记录").font(.system(size: 12)).foregroundStyle(p.muted)
                } else {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 220), spacing: 10)], spacing: 10) {
                        ForEach(data.agents) { agent in
                            VStack(alignment: .leading, spacing: 8) {
                                HStack(spacing: 8) {
                                    harnessBadge(p, harnessId: agent.key)
                                    Text(agent.name)
                                        .font(.system(size: 13, weight: .semibold))
                                        .foregroundStyle(p.ink)
                                        .lineLimit(1)
                                    Spacer()
                                    Text(formatShare(agent.share))
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(p.muted)
                                }
                                HStack(spacing: 10) {
                                    Text("\(formatTokens(agent.totalTokens)) tok")
                                    Text("TPS \(formatTps(agent.outputTps))")
                                    Text("缓存 \(formatRate(agent.cacheHitRate))")
                                }
                                .font(.system(size: 11, design: .monospaced))
                                .monospacedDigit()
                                .foregroundStyle(p.muted)
                                .lineLimit(1)
                            }
                            .padding(12)
                            .background(p.inset, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 11, style: .continuous).strokeBorder(p.border))
                        }
                    }
                }
            }
        } else {
            emptyCard(p, title: loading ? "正在加载模型统计…" : "暂无模型统计数据", subtitle: nil)
        }
    }

    private func trendChart(_ p: NexAgentPalette, points: [CliStatsTrendPoint]) -> some View {
        let values: [Double] = points.map { pt in
            switch trendView {
            case .tps: pt.outputTps.value ?? 0
            case .cache: ratePercent(pt.cacheHitRate)
            case .byModel, .byHarness: Double(pt.totalTokens)
            }
        }
        let maxVal = trendView == .cache ? 100.0 : max(1.0, values.max() ?? 1.0)
        let barColor: Color = switch trendView {
        case .tps: Color(hex: 0x8B5CF6)
        case .cache: Color(hex: 0x0EA5E9)
        case .byModel, .byHarness: Color(hex: 0x6366F1)
        }

        return Group {
            if points.isEmpty {
                Text("暂无趋势数据").font(.system(size: 12)).foregroundStyle(p.muted)
            } else {
                VStack(spacing: 6) {
                    HStack(alignment: .bottom, spacing: 3) {
                        ForEach(Array(points.enumerated()), id: \.element.id) { idx, pt in
                            let val = values[idx]
                            let ratio = val > 0 ? max(0.05, min(1.0, val / maxVal)) : 0.02
                            let tip: String = switch trendView {
                            case .tps: "\(pt.bucket) · \(formatTps(pt.outputTps)) tok/s"
                            case .cache: "\(pt.bucket) · \(formatRate(pt.cacheHitRate))"
                            case .byModel, .byHarness: "\(pt.bucket) · \(formatTokens(pt.totalTokens)) tokens"
                            }
                            RoundedRectangle(cornerRadius: 3, style: .continuous)
                                .fill(barColor.opacity(val > 0 ? 0.85 : 0.18))
                                .frame(maxWidth: .infinity)
                                .frame(height: max(3, CGFloat(ratio) * 116))
                                .help(tip)
                        }
                    }
                    .frame(height: 120, alignment: .bottom)

                    HStack {
                        Text(shortBucket(points.first?.bucket ?? ""))
                        Spacer()
                        if points.count > 2 {
                            Text(shortBucket(points[points.count / 2].bucket))
                            Spacer()
                        }
                        Text(shortBucket(points.last?.bucket ?? ""))
                    }
                    .font(.system(size: 10, design: .monospaced))
                    .foregroundStyle(p.muted)
                }
            }
        }
    }

    private func modelEfficiencyRow(_ p: NexAgentPalette, item: CliStatsBreakdownItem, maxTps: Double) -> some View {
        let tpsRatio = min(1.0, max(0, (item.outputTps.value ?? 0) / maxTps))
        let cacheRatio = ratePercent(item.cacheHitRate) / 100.0
        return VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Text(item.name)
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(p.ink)
                    .lineLimit(1)
                Spacer()
                Text("\(formatTokens(item.totalTokens)) · \(formatShare(item.share))")
                    .font(.system(size: 11.5, design: .monospaced))
                    .monospacedDigit()
                    .foregroundStyle(p.muted)
                let cost = formatCost(item.estimatedCosts)
                if cost != "--" {
                    Text(cost)
                        .font(.system(size: 11.5, weight: .medium, design: .monospaced))
                        .foregroundStyle(p.ink)
                }
            }
            HStack(spacing: 14) {
                metricBar(p, label: "TPS \(formatTps(item.outputTps))", ratio: tpsRatio, color: Color(hex: 0x8B5CF6))
                metricBar(p, label: "缓存 \(formatRate(item.cacheHitRate))", ratio: cacheRatio, color: Color(hex: 0x0EA5E9))
                Text("\(item.requestCount) 次")
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(p.muted)
            }
        }
        .padding(10)
        .background(p.inset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private func metricBar(_ p: NexAgentPalette, label: String, ratio: Double, color: Color) -> some View {
        HStack(spacing: 6) {
            Text(label)
                .font(.system(size: 11, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(p.muted)
            ZStack(alignment: .leading) {
                Capsule().fill(p.surface).frame(width: 44, height: 5)
                Capsule().fill(color).frame(width: max(0, min(1, ratio)) * 44, height: 5)
            }
        }
    }

    // MARK: - Quotas Tab

    @ViewBuilder
    private func quotasContent(_ p: NexAgentPalette) -> some View {
        if let data = quotasData {
            if data.devices.isEmpty {
                emptyCard(p, title: "暂无配额快照", subtitle: "设备上报 Claude Code / Codex / Antigravity 配额后将自动显示")
            } else {
                ForEach(data.devices) { group in
                    let title = group.deviceName ?? "\(group.osType) (\(String(group.installationId.prefix(6))))"
                    let statusTag = group.online == true ? "\(group.osType) · 在线" : group.online == false ? "\(group.osType) · 离线" : group.osType
                    sectionCard(p, title: title, badge: statusTag) {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 260), spacing: 10)], spacing: 10) {
                            ForEach(group.agents) { agent in
                                VStack(alignment: .leading, spacing: 10) {
                                    HStack(spacing: 8) {
                                        harnessBadge(p, harnessId: agent.harnessId)
                                        Text(agent.harnessId)
                                            .font(.system(size: 13, weight: .semibold))
                                            .foregroundStyle(p.ink)
                                        Spacer()
                                        if let plan = agent.plan, !plan.isEmpty {
                                            badgePill(p, text: plan)
                                        }
                                        badgePill(p, text: agent.status == "ok" ? "正常" : agent.status)
                                    }
                                    ForEach(agent.windows) { win in
                                        quotaWindowRow(p, window: win)
                                    }
                                }
                                .padding(12)
                                .background(p.inset, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(p.border))
                            }
                        }
                    }
                }
            }
        } else {
            emptyCard(p, title: loading ? "正在加载配额…" : "暂无配额数据", subtitle: nil)
        }
    }

    private func quotaWindowRow(_ p: NexAgentPalette, window: CliStatsQuotaWindow) -> some View {
        let pct = max(0, min(100, window.usedPercent))
        let color: Color = switch window.pace {
        case "exhaust": p.danger
        case "tight": p.warn
        case "ok": Color(hex: 0x6366F1)
        default: p.muted
        }
        let paceText: String = switch window.pace {
        case "exhaust": "即将耗尽"
        case "tight": "偏紧"
        case "ok": "正常"
        default: "低速"
        }
        let burnText = window.burnRatePerHour.flatMap { $0 > 0 ? String(format: " · %.1f%%/h", $0) : nil } ?? ""
        let rightText: String = {
            if window.pace == "exhaust", let ex = formatQuotaTime(window.projectedExhaustAt) {
                return "预计 \(ex) 耗尽"
            }
            if let rs = formatQuotaTime(window.resetsAt) {
                return "\(rs) 重置"
            }
            return ""
        }()

        return VStack(alignment: .leading, spacing: 5) {
            HStack {
                Text(quotaWindowLabel(window.label, minutes: window.windowMinutes))
                    .font(.system(size: 12))
                    .foregroundStyle(p.ink)
                Spacer()
                Text(String(format: "%.0f%%", pct))
                    .font(.system(size: 12, weight: .semibold, design: .monospaced))
                    .monospacedDigit()
                    .foregroundStyle(p.ink)
            }
            GeometryReader { proxy in
                ZStack(alignment: .leading) {
                    Capsule().fill(p.surface)
                    Capsule().fill(color).frame(width: (pct / 100.0) * proxy.size.width)
                }
            }
            .frame(height: 6)
            HStack {
                Text("\(paceText)\(burnText)")
                Spacer()
                if !rightText.isEmpty { Text(rightText) }
            }
            .font(.system(size: 10.5))
            .monospacedDigit()
            .foregroundStyle(p.muted)
        }
    }

    // MARK: - Skills Tab

    @ViewBuilder
    private func skillsContent(_ p: NexAgentPalette) -> some View {
        if let data = skillsData {
            if data.items.isEmpty {
                emptyCard(p, title: "暂无 Skill 调用记录", subtitle: nil)
            } else {
                let maxCount = max(1, data.items.map(\.useCount).max() ?? 1)
                sectionCard(p, title: "Skill 使用排行", badge: "\(data.items.count) 项") {
                    VStack(spacing: 8) {
                        ForEach(data.items) { item in
                            let ratio = Double(item.useCount) / Double(maxCount)
                            let sr = formatRate(item.successRate)
                            let dur = item.avgDurationMs.value.map { formatDuration(Int($0)) }
                            HStack(spacing: 10) {
                                Text(item.name)
                                    .font(.system(size: 12.5, weight: .medium))
                                    .foregroundStyle(p.ink)
                                    .lineLimit(1)
                                    .frame(minWidth: 90, maxWidth: .infinity, alignment: .leading)
                                GeometryReader { proxy in
                                    ZStack(alignment: .leading) {
                                        Capsule().fill(p.surface)
                                        Capsule()
                                            .fill(LinearGradient(colors: [Color(hex: 0x6366F1), Color(hex: 0xEC4899)], startPoint: .leading, endPoint: .trailing))
                                            .frame(width: max(0.04, ratio) * proxy.size.width)
                                    }
                                }
                                .frame(width: 84, height: 6)
                                Text("\(item.useCount) 次\(sr == "--" ? "" : " · \(sr)")\(dur.map { " · \($0)" } ?? "")")
                                    .font(.system(size: 11, design: .monospaced))
                                    .monospacedDigit()
                                    .foregroundStyle(p.muted)
                                    .lineLimit(1)
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 9)
                            .background(p.inset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        }
                    }
                }
            }
        } else {
            emptyCard(p, title: loading ? "正在加载 Skill 统计…" : "暂无 Skill 统计", subtitle: nil)
        }
    }

    // MARK: - Helpers & Loading

    private func loadActiveTab() async {
        loading = true
        errorText = ""
        defer { loading = false }

        let matched = deviceOptions.first { $0.deviceId == selectedDevice || $0.installationId == selectedDevice }
        let devId = matched?.deviceId
        let instId = devId == nil ? (matched?.installationId ?? (selectedDevice.isEmpty ? nil : selectedDevice)) : nil

        do {
            switch tab {
            case .overview:
                overview = try await client.cliStatsOverview(range: range.rawValue, deviceId: devId, installationId: instId)
            case .models:
                let mode = trendView == .byHarness ? "by_harness" : "by_model"
                modelsData = try await client.cliStatsModels(range: range.rawValue, deviceId: devId, installationId: instId, mode: mode)
            case .quotas:
                quotasData = try await client.cliStatsQuotas(deviceId: devId, installationId: instId)
            case .skills:
                skillsData = try await client.cliStatsSkills(range: range.rawValue, deviceId: devId, installationId: instId)
            }
        } catch {
            if !Task.isCancelled {
                errorText = CliErrorText.text(for: error)
            }
        }
    }

    private func sectionCard<Content: View>(
        _ p: NexAgentPalette,
        title: String,
        badge: String? = nil,
        @ViewBuilder content: () -> Content
    ) -> some View {
        sectionCard(p, title: title, trailing: {
            if let badge { badgePill(p, text: badge) }
        }, content: content)
    }

    private func sectionCard<Trailing: View, Content: View>(
        _ p: NexAgentPalette,
        title: String,
        @ViewBuilder trailing: () -> Trailing,
        @ViewBuilder content: () -> Content
    ) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(title).font(.system(size: 13.5, weight: .semibold)).foregroundStyle(p.ink)
                Spacer()
                trailing()
            }
            content()
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 15, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).strokeBorder(p.border))
    }

    private func badgePill(_ p: NexAgentPalette, text: String) -> some View {
        Text(text)
            .font(.system(size: 11))
            .monospacedDigit()
            .foregroundStyle(p.muted)
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .background(p.inset, in: Capsule())
            .overlay(Capsule().strokeBorder(p.border))
    }

    private func emptyCard(_ p: NexAgentPalette, title: String, subtitle: String?) -> some View {
        VStack(spacing: 8) {
            Text(title).font(.system(size: 14, weight: .semibold)).foregroundStyle(p.ink)
            if let subtitle {
                Text(subtitle).font(.system(size: 12)).foregroundStyle(p.muted)
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 44)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 15, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).strokeBorder(p.border, style: StrokeStyle(lineWidth: 1, dash: [4, 4])))
    }

    private func errorCard(_ p: NexAgentPalette, message: String) -> some View {
        VStack(spacing: 10) {
            Text(message).font(.system(size: 13.5, weight: .medium)).foregroundStyle(p.danger)
            Button("重试") { refreshTick += 1 }
                .font(.system(size: 12.5, weight: .semibold))
                .padding(.horizontal, 14).padding(.vertical, 6)
                .background(p.inset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .buttonStyle(.plain)
                .foregroundStyle(p.ink)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 38)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 15, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).strokeBorder(p.border))
    }

    @ViewBuilder
    private func harnessBadge(_ p: NexAgentPalette, harnessId: String) -> some View {
        let lower = harnessId.lowercased()
        if lower == "claude" || lower == "claude-code" {
            AgentEngineIcon(engine: .claude, tone: .idle, size: 18)
        } else if lower == "codex" {
            AgentEngineIcon(engine: .codex, tone: .idle, size: 18)
        } else if lower == "agy" || lower == "antigravity" {
            AgentEngineIcon(engine: .agy, tone: .idle, size: 18)
        } else if lower == "zcode" {
            AgentEngineIcon(engine: .zcode, tone: .idle, size: 18)
        } else {
            Text(String(harnessId.prefix(1)).uppercased())
                .font(.system(size: 10, weight: .bold))
                .foregroundStyle(statsAccent)
                .frame(width: 18, height: 18)
                .background(statsAccent.opacity(0.14), in: RoundedRectangle(cornerRadius: 5, style: .continuous))
        }
    }

    private func deviceLabel(_ dev: CliStatsDeviceOption) -> String {
        let name = dev.deviceName?.trimmingCharacters(in: .whitespacesAndNewlines)
        let base = (name?.isEmpty == false ? name! : "\(dev.osType) (\(dev.installationId.prefix(6)))")
        return dev.online == false ? "\(base) · 离线" : base
    }

    private func formatTokens(_ n: Int) -> String {
        if n <= 0 { return "0" }
        let d = Double(n)
        if d >= 1e9 { return String(format: "%.2fB", d / 1e9) }
        if d >= 1e6 { return String(format: d >= 1e7 ? "%.1fM" : "%.2fM", d / 1e6) }
        if d >= 1e3 { return String(format: "%.1fK", d / 1e3) }
        return "\(n)"
    }

    private func formatTps(_ m: CliStatsMetricDouble) -> String {
        guard let v = m.value, v.isFinite else { return "--" }
        return v >= 100 ? String(format: "%.0f", v) : String(format: "%.1f", v)
    }

    private func ratePercent(_ m: CliStatsMetricDouble) -> Double {
        guard let v = m.value, v.isFinite else { return 0 }
        let pct = v <= 1 ? v * 100 : v
        return max(0, min(100, pct))
    }

    private func formatRate(_ m: CliStatsMetricDouble) -> String {
        guard m.value != nil else { return "--" }
        return String(format: "%.1f%%", ratePercent(m))
    }

    private func formatShare(_ share: Double) -> String {
        guard share.isFinite, share > 0 else { return "0%" }
        let pct = share <= 1 ? share * 100 : share
        return String(format: "%.1f%%", pct)
    }

    private func formatDuration(_ ms: Int) -> String {
        if ms <= 0 { return "0m" }
        if ms < 1000 { return "\(ms)ms" }
        let sec = ms / 1000
        if sec < 60 { return "\(sec)s" }
        let min = sec / 60
        if min < 60 { return "\(min)m" }
        let hr = min / 60
        let rem = min % 60
        return rem > 0 ? "\(hr)h \(rem)m" : "\(hr)h"
    }

    private func formatCost(_ costs: [CliStatsEstimatedCost]?) -> String {
        guard let costs, !costs.isEmpty else { return "--" }
        let parts = costs.compactMap { c -> String? in
            guard let v = Double(c.amount), v.isFinite else { return nil }
            let sym = c.currency == "USD" ? "$" : c.currency == "CNY" ? "¥" : "\(c.currency) "
            return String(format: "%@%.\(v >= 100 ? 0 : 2)f", sym, v)
        }
        return parts.isEmpty ? "--" : parts.joined(separator: " + ")
    }

    private func formatQuotaTime(_ raw: Double?) -> String? {
        guard let raw, raw.isFinite, raw > 0 else { return nil }
        let seconds = raw > 1e12 ? raw / 1000.0 : raw
        let date = Date(timeIntervalSince1970: seconds)
        let cal = Calendar.current
        let fmt = DateFormatter()
        fmt.dateFormat = cal.isDateInToday(date) ? "HH:mm" : "M/d HH:mm"
        return fmt.string(from: date)
    }

    private func quotaWindowLabel(_ label: String, minutes: Int) -> String {
        let lower = label.lowercased()
        if lower == "five_hour" || lower == "5h" || minutes == 300 { return "5 小时窗口" }
        if lower == "weekly" || lower == "7d" || minutes == 10080 { return "每周窗口" }
        if lower == "daily" || lower == "24h" || minutes == 1440 { return "每日窗口" }
        return label.isEmpty ? "\(minutes)m" : label
    }

    private func shortBucket(_ bucket: String) -> String {
        bucket.count >= 10 ? String(bucket.dropFirst(5).prefix(5)) : bucket
    }
}

// MARK: - TokenDance-Style Monthly Token Activity Calendar (Non-Green Prism Spectrum)

struct AgentTokenCalendarView: View {
    let days: [CliStatsCalendarDay]
    var streak: Int = 0
    var activeDays: Int? = nil
    var compact: Bool = false

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.prism.rawValue
    @Environment(\.colorScheme) private var colorScheme
    @State private var chosenMonth: String?
    @State private var selectedDate: String?

    private var palette: NexAgentPalette {
        (NexAgentSkin(rawValue: nexAgentSkinRaw) ?? .prism).palette
    }

    private var sortedDays: [CliStatsCalendarDay] {
        days.filter { $0.date.count == 10 }.sorted { $0.date < $1.date }
    }

    private static let shanghaiTZ = TimeZone(identifier: "Asia/Shanghai") ?? .current

    private var todayString: String {
        let fmt = DateFormatter()
        fmt.timeZone = Self.shanghaiTZ
        fmt.dateFormat = "yyyy-MM-dd"
        return fmt.string(from: Date())
    }

    private var currentMonth: String {
        let first = sortedDays.first?.date.prefix(7).description
        let latest = sortedDays.last?.date.prefix(7).description ?? String(todayString.prefix(7))
        if let chosen = chosenMonth, let first, chosen >= first, chosen <= latest {
            return chosen
        }
        return latest
    }

    private func shiftMonth(_ month: String, by delta: Int) -> String {
        let parts = month.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 2 else { return month }
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = Self.shanghaiTZ
        var comps = DateComponents()
        comps.year = parts[0]
        comps.month = parts[1] + delta
        comps.day = 1
        guard let date = cal.date(from: comps) else { return month }
        let out = cal.dateComponents([.year, .month], from: date)
        return String(format: "%04d-%02d", out.year ?? parts[0], out.month ?? parts[1])
    }

    private func monthMeta(_ month: String) -> (year: Int, monthNum: Int, leading: Int, count: Int) {
        let parts = month.split(separator: "-").compactMap { Int($0) }
        let y = parts.count == 2 ? parts[0] : 2026
        let m = parts.count == 2 ? parts[1] : 1
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = Self.shanghaiTZ
        var comps = DateComponents()
        comps.year = y; comps.month = m; comps.day = 1
        guard let start = cal.date(from: comps),
              let range = cal.range(of: .day, in: .month, for: start) else {
            return (y, m, 0, 30)
        }
        let weekday = cal.component(.weekday, from: start) // 1=Sun, 2=Mon...
        let leading = (weekday + 5) % 7
        return (y, m, leading, range.count)
    }

    private func formatCompact(_ n: Int) -> String {
        guard n > 0 else { return "" }
        let d = Double(n)
        if d >= 1e9 { return String(format: "%.1fB", d / 1e9).replacingOccurrences(of: ".0B", with: "B") }
        if d >= 1e6 { return String(format: "%.1fM", d / 1e6).replacingOccurrences(of: ".0M", with: "M") }
        if d >= 1e3 { return String(format: "%.0fK", d / 1e3) }
        return "\(n)"
    }

    private func cellFill(_ p: NexAgentPalette, level: Int) -> AnyShapeStyle {
        switch level {
        case 1: AnyShapeStyle(Color(hex: 0x0EA5E9).opacity(0.16))
        case 2: AnyShapeStyle(Color(hex: 0x6366F1).opacity(0.22))
        case 3: AnyShapeStyle(Color(hex: 0xA855F7).opacity(0.28))
        case 4...: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0xF43F5E).opacity(0.32), Color(hex: 0xF97316).opacity(0.28)], startPoint: .topLeading, endPoint: .bottomTrailing))
        default: AnyShapeStyle(p.inset)
        }
    }

    private func cellTextColor(_ p: NexAgentPalette, level: Int) -> Color {
        let dark = colorScheme == .dark
        switch level {
        case 1: dark ? Color(hex: 0x7DD3FC) : Color(hex: 0x0369A1)
        case 2: dark ? Color(hex: 0xA5B4FC) : Color(hex: 0x4338CA)
        case 3: dark ? Color(hex: 0xD8B4FE) : Color(hex: 0x7E22CE)
        case 4...: dark ? Color(hex: 0xFDA4AF) : Color(hex: 0xBE123C)
        default: p.muted
        }
    }

    var body: some View {
        let p = palette
        let month = currentMonth
        let meta = monthMeta(month)
        let byDate = Dictionary(sortedDays.map { ($0.date, $0) }, uniquingKeysWith: { _, b in b })
        let monthRecords = sortedDays.filter { $0.date.hasPrefix(month) }
        let litDays = monthRecords.filter { $0.totalTokens > 0 }.count
        let monthTotal = monthRecords.reduce(0) { $0 + $1.totalTokens }
        let latestMonth = sortedDays.last?.date.prefix(7).description ?? String(todayString.prefix(7))
        let firstMonth = sortedDays.first?.date.prefix(7).description ?? month
        let canPrev = month > firstMonth
        let canNext = month < latestMonth
        let resolvedSelected = (selectedDate != nil && selectedDate!.hasPrefix(month) && byDate[selectedDate!] != nil)
            ? selectedDate
            : (monthRecords.last(where: { $0.totalTokens > 0 })?.date ?? monthRecords.last?.date)
        let selectedTokens = resolvedSelected.flatMap { byDate[$0]?.totalTokens } ?? 0
        let weekdays = ["一", "二", "三", "四", "五", "六", "日"]
        let cols = Array(repeating: GridItem(.flexible(), spacing: 5), count: 7)

        VStack(alignment: .leading, spacing: compact ? 8 : 10) {
            HStack {
                HStack(spacing: 6) {
                    Image(systemName: "calendar")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(Color(hex: 0x6366F1))
                    Text("Token 活跃热力图")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(p.ink)
                }
                Spacer()
                if streak > 0 {
                    HStack(spacing: 4) {
                        Image(systemName: "flame.fill").font(.system(size: 10))
                        Text("连续 \(streak) 天").font(.system(size: 11, weight: .semibold)).monospacedDigit()
                    }
                    .foregroundStyle(Color(hex: 0xE11D48))
                    .padding(.horizontal, 8).padding(.vertical, 3)
                    .background(Color(hex: 0xF43F5E).opacity(0.14), in: Capsule())
                }
                if !compact, let activeDays, activeDays > 0 {
                    Text("累计活跃 \(activeDays) 天")
                        .font(.system(size: 11)).monospacedDigit()
                        .foregroundStyle(p.muted)
                        .padding(.horizontal, 8).padding(.vertical, 3)
                        .background(p.inset, in: Capsule())
                }
            }

            HStack {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text("\(meta.year) 年 \(meta.monthNum) 月")
                        .font(.system(size: 14, weight: .bold))
                        .foregroundStyle(p.ink)
                    Text("已点亮 \(litDays) 天")
                        .font(.system(size: 11.5))
                        .foregroundStyle(p.muted)
                }
                Spacer()
                HStack(spacing: 4) {
                    Button { chosenMonth = shiftMonth(month, by: -1); selectedDate = nil } label: {
                        Image(systemName: "chevron.left").font(.system(size: 11, weight: .semibold))
                            .frame(width: 24, height: 24)
                            .background(p.inset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    }
                    .buttonStyle(.plain).foregroundStyle(canPrev ? p.ink : p.muted.opacity(0.4))
                    .disabled(!canPrev)

                    Button { chosenMonth = shiftMonth(month, by: 1); selectedDate = nil } label: {
                        Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold))
                            .frame(width: 24, height: 24)
                            .background(p.inset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    }
                    .buttonStyle(.plain).foregroundStyle(canNext ? p.ink : p.muted.opacity(0.4))
                    .disabled(!canNext)
                }
            }

            LazyVGrid(columns: cols, spacing: 5) {
                ForEach(weekdays, id: \.self) { w in
                    Text(w).font(.system(size: 10.5, weight: .semibold)).foregroundStyle(p.muted)
                }
            }

            LazyVGrid(columns: cols, spacing: 5) {
                ForEach(0..<meta.leading, id: \.self) { _ in Color.clear.frame(height: compact ? 34 : 42) }
                ForEach(1...meta.count, id: \.self) { dayNum in
                    let date = String(format: "%@-%02d", month, dayNum)
                    let rec = byDate[date]
                    let level = max(0, min(4, rec?.level ?? 0))
                    let tokens = rec?.totalTokens ?? 0
                    let label = formatCompact(tokens)
                    let isSel = date == resolvedSelected
                    let isToday = date == todayString
                    Button {
                        selectedDate = date
                    } label: {
                        VStack(spacing: 2) {
                            Text("\(dayNum)")
                                .font(.system(size: 11, weight: .semibold).monospacedDigit())
                            if !label.isEmpty {
                                Text(label)
                                    .font(.system(size: 9, weight: .bold, design: .monospaced))
                                    .lineLimit(1)
                                    .minimumScaleFactor(0.75)
                            } else {
                                Circle().fill(p.muted.opacity(0.22)).frame(width: 4, height: 4)
                            }
                        }
                        .foregroundStyle(cellTextColor(p, level: level))
                        .frame(maxWidth: .infinity)
                        .frame(height: compact ? 34 : 42)
                        .background(cellFill(p, level: level), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .overlay(
                            RoundedRectangle(cornerRadius: 8, style: .continuous)
                                .strokeBorder(isSel ? Color(hex: 0x6366F1) : (isToday ? Color(hex: 0xF43F5E).opacity(0.55) : Color.clear), lineWidth: isSel ? 1.5 : 1)
                        )
                    }
                    .buttonStyle(.plain)
                    .disabled(rec == nil)
                    .opacity(rec == nil ? 0.45 : 1)
                    .help(rec != nil ? "\(date) · \(tokens.formatted()) tokens" : "\(date) · 暂无记录")
                }
            }

            HStack {
                HStack(spacing: 4) {
                    Text("少").font(.system(size: 10.5)).foregroundStyle(p.muted)
                    ForEach(0..<5, id: \.self) { lv in
                        RoundedRectangle(cornerRadius: 2.5).fill(cellFill(p, level: lv)).frame(width: 10, height: 10)
                    }
                    Text("多").font(.system(size: 10.5)).foregroundStyle(p.muted)
                }
                Spacer()
                HStack(spacing: 5) {
                    Text(resolvedSelected == todayString ? "今天" : (resolvedSelected ?? "—"))
                        .foregroundStyle(p.muted)
                    Text(selectedTokens > 0 ? "\(formatCompact(selectedTokens)) Token" : "0 Token")
                        .fontWeight(.semibold).foregroundStyle(p.ink)
                    Text("· 本月 \(monthTotal > 0 ? formatCompact(monthTotal) : "—")")
                        .foregroundStyle(p.muted)
                }
                .font(.system(size: 11).monospacedDigit())
            }
            .padding(.top, 4)
            .overlay(alignment: .top) { Rectangle().fill(p.border).frame(height: 1) }
        }
        .padding(compact ? 13 : 16)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 15, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).strokeBorder(p.border))
    }
}
