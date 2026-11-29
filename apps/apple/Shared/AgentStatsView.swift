import SwiftUI
import NexClientKit

/// Native macOS & iOS unified statistics dashboard (`NexAgent × TokenDance`).
/// Consumes Core BFF `/api/cli-agents/stats/{overview,models,skills,quotas}` and
/// tracks the selected `NexAgentSkin` live via `@AppStorage`.
struct AgentStatsView: View {
    let client: CoreClient
    let devices: [CliDevice]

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
        .task(id: taskKey) { await loadActiveTab() }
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
                            .foregroundStyle(active ? p.accent : p.muted)
                            .padding(.horizontal, 10)
                            .padding(.top, 8)
                            Rectangle()
                                .fill(active ? p.accent : .clear)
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
                    highlight: p.tps
                )
                kpiCard(
                    p,
                    title: "缓存命中率",
                    icon: "cylinder.split.1x2.fill",
                    value: formatRate(summary.cacheHitRate),
                    unit: nil,
                    sub: "读 \(formatTokens(summary.cacheReadTokens)) · 写 \(formatTokens(summary.cacheWriteTokens))",
                    highlight: p.cache,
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
                heatmapSection(p, days: data.calendar, streak: summary.currentStreakDays, activeDays: summary.activeDays)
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
                            .fill(highlight ?? p.accent)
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

    private func heatmapSection(_ p: NexAgentPalette, days: [CliStatsCalendarDay], streak: Int, activeDays: Int) -> some View {
        let recent = days.count > 98 ? Array(days.suffix(98)) : days
        let columns = stride(from: 0, to: recent.count, by: 7).map { idx in
            Array(recent[idx..<min(idx + 7, recent.count)])
        }
        return sectionCard(p, title: "活跃热力图", badge: "连续 \(streak) 天 · 活跃 \(activeDays) 天") {
            if columns.isEmpty {
                Text("暂无日历数据").font(.system(size: 12)).foregroundStyle(p.muted)
            } else {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(alignment: .top, spacing: 3) {
                        ForEach(Array(columns.enumerated()), id: \.offset) { _, week in
                            VStack(spacing: 3) {
                                ForEach(week) { day in
                                    RoundedRectangle(cornerRadius: 2.5, style: .continuous)
                                        .fill(heatColor(p, level: day.level))
                                        .frame(width: 11, height: 11)
                                        .help("\(day.date) · \(formatTokens(day.totalTokens)) tokens")
                                }
                            }
                        }
                    }
                    .padding(.vertical, 2)
                }
            }
        }
    }

    private func heatColor(_ p: NexAgentPalette, level: Int) -> Color {
        switch level {
        case 1: p.accent.opacity(0.28)
        case 2: p.accent.opacity(0.50)
        case 3: p.accent.opacity(0.75)
        case 4...: p.accent
        default: p.inset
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
            HStack(alignment: .bottom, spacing: 4) {
                ForEach(buckets) { bucket in
                    let ratio = bucket.totalTokens > 0 ? max(0.06, Double(bucket.totalTokens) / Double(maxTokens)) : 0.03
                    let isPeak = distribution?.peakHour == bucket.hour && bucket.totalTokens > 0
                    let tpsText = formatTps(bucket.outputTps)
                    VStack(spacing: 4) {
                        Spacer(minLength: 0)
                        RoundedRectangle(cornerRadius: 2.5, style: .continuous)
                            .fill(isPeak ? p.accent : p.accent.opacity(0.48))
                            .frame(height: max(3, CGFloat(ratio) * 76))
                        Text(bucket.hour % 6 == 0 ? String(format: "%02d", bucket.hour) : " ")
                            .font(.system(size: 9))
                            .monospacedDigit()
                            .foregroundStyle(p.muted)
                    }
                    .frame(maxWidth: .infinity)
                    .help(String(format: "%02d:00 · %@ tokens%@", bucket.hour, formatTokens(bucket.totalTokens), tpsText == "--" ? "" : " · \(tpsText) tok/s"))
                }
            }
            .frame(height: 98)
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
        case .tps: p.tps
        case .cache: p.cache
        case .byModel, .byHarness: p.accent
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
                metricBar(p, label: "TPS \(formatTps(item.outputTps))", ratio: tpsRatio, color: p.tps)
                metricBar(p, label: "缓存 \(formatRate(item.cacheHitRate))", ratio: cacheRatio, color: p.cache)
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
        case "ok": p.tps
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
                                        Capsule().fill(p.accent).frame(width: max(0.04, ratio) * proxy.size.width)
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
                .foregroundStyle(p.accent)
                .frame(width: 18, height: 18)
                .background(p.soft, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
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
