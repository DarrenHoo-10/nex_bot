import SwiftUI
import NexClientKit

/// Native macOS & iOS unified statistics dashboard (`NexAgent × TokenDance`).
/// Consumes Core BFF `/api/cli-agents/stats/{overview,models,skills,quotas,activity}` and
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
        case activity = "活动明细"
        var id: String { rawValue }
        var icon: String {
            switch self {
            case .overview: "waveform.path.ecg"
            case .models: "cpu"
            case .quotas: "gauge.with.dots.needle.67percent"
            case .skills: "sparkles"
            case .activity: "list.bullet.rectangle"
            }
        }
    }

    private enum StatsRange: String, CaseIterable, Identifiable {
        case today = "today"
        case d7 = "7d"
        case d30 = "30d"
        case d90 = "90d"
        case all = "all"
        var id: String { rawValue }
        var label: String {
            switch self {
            case .today: "今日"
            case .d7: "7 天"
            case .d30: "30 天"
            case .d90: "90 天"
            case .all: "全部"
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
    @State private var selectedAgent = ""
    @State private var selectedModel = ""
    @State private var trendView: TrendView = .byModel
    @State private var selectedTrendIdx: Int? = nil
    @State private var refreshTick = 0

    @State private var overview: CliStatsOverviewResponse?
    @State private var modelsData: CliStatsModelsResponse?
    @State private var quotasData: CliStatsQuotasResponse?
    @State private var skillsData: CliStatsSkillsResponse?
    @State private var activityData: CliStatsActivityResponse?
    @State private var activityItems: [CliStatsActivityItem] = []
    @State private var loadingMoreActivity = false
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

    private var availableAgents: [String] { overview?.availableAgents ?? [] }
    private var availableModels: [String] { overview?.availableModels ?? [] }
    private var hasFilters: Bool { !selectedDevice.isEmpty || !selectedAgent.isEmpty || !selectedModel.isEmpty }

    private var activeConfigured: Bool? {
        switch tab {
        case .overview: overview?.configured
        case .models: modelsData?.configured
        case .quotas: quotasData?.configured
        case .skills: skillsData?.configured
        case .activity: activityData?.configured
        }
    }

    private var activeError: String {
        if !errorText.isEmpty { return errorText }
        switch tab {
        case .overview: return overview?.error ?? ""
        case .models: return modelsData?.error ?? ""
        case .quotas: return quotasData?.error ?? ""
        case .skills: return skillsData?.error ?? ""
        case .activity: return activityData?.error ?? ""
        }
    }

    private var taskKey: String {
        "\(tab.rawValue)|\(range.rawValue)|\(selectedDevice)|\(selectedAgent)|\(selectedModel)|\(trendView == .byHarness ? "h" : "m")|\(refreshTick)"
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
                        case .activity: activityContent(p)
                        }
                    }
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 16)
                .frame(maxWidth: 1120, alignment: .leading)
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

    // MARK: - Header & Filters

    private func header(_ p: NexAgentPalette) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                Text("用量统计")
                    .font(.system(size: 17, weight: .bold))
                    .foregroundStyle(p.ink)
                Spacer(minLength: 8)
                if tab != .quotas { rangePicker(p) }
                refreshButton(p)
            }
            if (!deviceOptions.isEmpty && tab != .activity) || (!availableAgents.isEmpty && tab != .quotas) || (!availableModels.isEmpty && (tab == .overview || tab == .models || tab == .activity)) || hasFilters {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        if !deviceOptions.isEmpty && tab != .activity { deviceMenu(p) }
                        if !availableAgents.isEmpty && tab != .quotas { agentMenu(p) }
                        if !availableModels.isEmpty && (tab == .overview || tab == .models || tab == .activity) { modelMenu(p) }
                        if hasFilters {
                            Button {
                                selectedDevice = ""
                                selectedAgent = ""
                                selectedModel = ""
                            } label: {
                                HStack(spacing: 4) {
                                    Image(systemName: "xmark").font(.system(size: 9.5, weight: .bold))
                                    Text("重置").font(.system(size: 11.5, weight: .medium))
                                }
                                .foregroundStyle(Color(hex: 0xE11D48))
                                .padding(.horizontal, 9)
                                .frame(height: 26)
                                .background(Color(hex: 0xF43F5E).opacity(0.11), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(Color(hex: 0xF43F5E).opacity(0.28)))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 12)
        .overlay(alignment: .bottom) { Rectangle().fill(p.border).frame(height: 1) }
    }

    private func rangePicker(_ p: NexAgentPalette) -> some View {
        HStack(spacing: 2) {
            ForEach(StatsRange.allCases) { item in
                let isSel = range == item
                Button { range = item } label: {
                    Text(item.label)
                        .font(.system(size: 11.5, weight: isSel ? .semibold : .medium))
                        .foregroundStyle(isSel ? p.ink : p.muted)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 5)
                        .background(isSel ? p.surface : .clear, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                .buttonStyle(.plain)
            }
        }
        .padding(3)
        .background(p.inset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(p.border))
    }

    private func filterMenuChip(_ p: NexAgentPalette, icon: String, label: String, active: Bool) -> some View {
        HStack(spacing: 5) {
            Image(systemName: icon).font(.system(size: 10.5)).foregroundStyle(active ? statsAccent : p.muted)
            Text(label).font(.system(size: 11.5, weight: active ? .semibold : .regular)).lineLimit(1)
            Image(systemName: "chevron.down").font(.system(size: 8.5, weight: .semibold)).foregroundStyle(p.muted)
        }
        .foregroundStyle(p.ink)
        .padding(.horizontal, 9)
        .frame(height: 26)
        .background(active ? statsAccent.opacity(0.10) : p.surface, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(active ? statsAccent.opacity(0.4) : p.border))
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
                Button(deviceLabel(dev)) { selectedDevice = dev.deviceId ?? dev.installationId }
            }
        } label: {
            filterMenuChip(p, icon: "desktopcomputer", label: currentLabel, active: !selectedDevice.isEmpty)
        }
        #if os(macOS)
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        #endif
    }

    private func agentMenu(_ p: NexAgentPalette) -> some View {
        Menu {
            Button("全部 Agent") { selectedAgent = "" }
            ForEach(availableAgents, id: \.self) { id in
                Button(id) { selectedAgent = id }
            }
        } label: {
            filterMenuChip(p, icon: "cpu", label: selectedAgent.isEmpty ? "全部 Agent" : selectedAgent, active: !selectedAgent.isEmpty)
        }
        #if os(macOS)
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        #endif
    }

    private func modelMenu(_ p: NexAgentPalette) -> some View {
        Menu {
            Button("全部模型") { selectedModel = "" }
            ForEach(availableModels, id: \.self) { id in
                Button(id) { selectedModel = id }
            }
        } label: {
            filterMenuChip(p, icon: "cube", label: selectedModel.isEmpty ? "全部模型" : selectedModel, active: !selectedModel.isEmpty)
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
                    let isSel = tab == item
                    Button { tab = item } label: {
                        VStack(spacing: 6) {
                            HStack(spacing: 5) {
                                Image(systemName: item.icon).font(.system(size: 12))
                                Text(item.rawValue).font(.system(size: 12.5, weight: isSel ? .semibold : .medium))
                            }
                            .foregroundStyle(isSel ? statsAccent : p.muted)
                            .padding(.horizontal, 10)
                            .padding(.top, 8)
                            Rectangle()
                                .fill(isSel ? statsAccent : .clear)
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
        if let data = overview, let summary = data.summary {
            let cachePct = ratePercent(summary.cacheHitRate)
            let tpsKnown = summary.outputTps.knownCount ?? 0
            let savings = formatCost(summary.estimatedSavings)
            let inputCtx = summary.inputContextTokens ?? summary.inputTokens
            let genLines = summary.generatedCodeLines ?? summary.codeAddedLines

            contextStrip(p, data: data, summary: summary)

            LazyVGrid(columns: [GridItem(.adaptive(minimum: 165), spacing: 10)], spacing: 10) {
                kpiCard(
                    p,
                    title: "输出速度 (TPS)",
                    badge: summary.outputTps.p50 != nil ? "中位数" : nil,
                    icon: "bolt.fill",
                    value: formatTps(summary.outputTps),
                    unit: "tok/s",
                    sub: tpsKnown > 0 ? "流式采样 \(tpsKnown) 次 · 输出 \(formatTokens(summary.outputTokens))" : "输出 \(formatTokens(summary.outputTokens))",
                    highlight: Color(hex: 0x8B5CF6),
                    tpsDist: hasTpsDistribution(summary.outputTps) ? summary.outputTps : nil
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
                    sub: "输入上下文 \(formatTokens(inputCtx)) · 输出 \(formatTokens(summary.outputTokens))",
                    iconColor: Color(hex: 0x6366F1)
                )
                kpiCard(
                    p,
                    title: "会话与消息",
                    icon: "clock",
                    value: "\(summary.sessionCount > 0 ? summary.sessionCount : (summary.messageCount ?? 0))",
                    unit: summary.sessionCount > 0 ? "会话" : "消息",
                    sub: "\(summary.messageCount.map { "\($0) 消息" } ?? "\(summary.modelRequestCount) 请求")\(summary.userMessageCount.map { $0 > 0 ? " (\($0) 用户)" : "" } ?? "") · \(formatDuration(summary.activeTimeMs))",
                    iconColor: Color(hex: 0xEC4899)
                )
                kpiCard(
                    p,
                    title: "估算费用",
                    icon: "dollarsign.circle",
                    value: formatCost(summary.estimatedCosts),
                    unit: nil,
                    sub: savings != "--" ? "缓存省 \(savings)" : "推理 \(formatTokens(summary.reasoningTokens))",
                    iconColor: Color(hex: 0xF59E0B)
                )
                kpiCard(
                    p,
                    title: "代码产出",
                    icon: "chevron.left.forwardslash.chevron.right",
                    value: "+\(formatTokens(genLines))",
                    unit: "行",
                    sub: "-\(formatTokens(summary.codeRemovedLines))\(summary.codeFileTouchCount > 0 ? " · \(summary.codeFileTouchCount) 文件" : "")",
                    iconColor: Color(hex: 0xA855F7)
                )
                kpiCard(
                    p,
                    title: "单行代码 Token",
                    icon: "doc.text.magnifyingglass",
                    value: formatDecimal(summary.tokensPerCodeLine),
                    unit: nil,
                    sub: genLines > 0 ? "基于 \(formatTokens(genLines)) 行生成代码" : "暂无代码行采样",
                    iconColor: Color(hex: 0xF43F5E)
                )
                kpiCard(
                    p,
                    title: "工具与 Skill",
                    icon: "wrench.and.screwdriver",
                    value: "\(summary.toolCallCount + summary.skillUseCount)",
                    unit: "次",
                    sub: "\(summary.toolCallCount) 工具 · \(summary.skillUseCount) Skill",
                    iconColor: Color(hex: 0x0EA5E9)
                )
            }

            AgentTrajectoryCard(
                points: data.trendPoints ?? [],
                period: data.period,
                summary: summary,
                granularity: data.trendGranularity
            )

            AgentDonutCard(
                agents: data.agents ?? [],
                selectedAgent: selectedAgent,
                onSelect: { selectedAgent = selectedAgent == $0 ? "" : $0 }
            )

            AgentModelShareCard(
                models: data.models ?? [],
                selectedModel: selectedModel,
                onSelect: { selectedModel = selectedModel == $0 ? "" : $0 }
            )

            hourlySection(p, distribution: data.hourlyDistribution)

            AgentTokenCalendarView(days: data.calendar, streak: summary.currentStreakDays, activeDays: summary.activeDays)

            if let skills = data.topSkills, !skills.isEmpty {
                topSkillsSection(p, skills: skills)
            }

            deviceSyncSection(p, sync: data.sync, devices: data.devices)
        } else {
            emptyCard(p, title: loading ? "正在加载统计…" : "暂无统计数据", subtitle: nil)
        }
    }

    private func contextStrip(_ p: NexAgentPalette, data: CliStatsOverviewResponse, summary: CliStatsSummary) -> some View {
        let rankText = data.ranking?.rank.map { "#\($0)" } ?? "暂未上榜"
        let delta = data.ranking?.delta
        let syncLabel = data.sync?.lastCommittedAt != nil ? "已同步至 TokenDance" : "等待首次同步"
        let watermark = shortWatermark(data.sync?.watermarkAt ?? data.range?.to)

        return ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 14) {
                HStack(spacing: 5) {
                    Image(systemName: "trophy.fill").font(.system(size: 11)).foregroundStyle(Color(hex: 0xF59E0B))
                    Text("社区排名").foregroundStyle(p.muted)
                    Text(rankText).fontWeight(.semibold).foregroundStyle(p.ink)
                    if let delta, delta != 0 {
                        deltaChip(delta > 0 ? Double(delta) : Double(delta), isPercent: false)
                    }
                }
                HStack(spacing: 5) {
                    Image(systemName: "flame.fill").font(.system(size: 11)).foregroundStyle(Color(hex: 0xF43F5E))
                    Text("连续活跃").foregroundStyle(p.muted)
                    Text("\(summary.currentStreakDays) 天").fontWeight(.semibold).foregroundStyle(p.ink)
                    if summary.longestStreakDays > 0 {
                        Text("(最长 \(summary.longestStreakDays) 天)").foregroundStyle(p.muted)
                    }
                }
                HStack(spacing: 5) {
                    Image(systemName: "checkmark.shield.fill").font(.system(size: 11)).foregroundStyle(Color(hex: 0x0EA5E9))
                    Text(syncLabel).foregroundStyle(p.muted)
                }
                if !watermark.isEmpty {
                    Text("\(watermark) · UTC+8")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(p.muted)
                }
            }
            .font(.system(size: 11.5))
            .monospacedDigit()
            .padding(.horizontal, 13)
            .padding(.vertical, 9)
        }
        .background(
            LinearGradient(
                colors: [Color(hex: 0x6366F1).opacity(0.08), Color(hex: 0x0EA5E9).opacity(0.06), Color(hex: 0xF43F5E).opacity(0.05)],
                startPoint: .leading,
                endPoint: .trailing
            ),
            in: RoundedRectangle(cornerRadius: 12, style: .continuous)
        )
        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).strokeBorder(p.border))
    }

    private func topSkillsSection(_ p: NexAgentPalette, skills: [CliStatsSkillItem]) -> some View {
        sectionCard(p, title: "Skill 排行", trailing: {
            Button { tab = .skills } label: {
                HStack(spacing: 3) {
                    Text("全部")
                    Image(systemName: "chevron.right").font(.system(size: 9.5, weight: .semibold))
                }
                .font(.system(size: 11.5, weight: .medium))
                .foregroundStyle(statsAccent)
                .padding(.horizontal, 8).padding(.vertical, 3)
                .background(statsAccent.opacity(0.10), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            }
            .buttonStyle(.plain)
        }) {
            VStack(spacing: 7) {
                ForEach(Array(skills.prefix(4).enumerated()), id: \.offset) { idx, item in
                    HStack(spacing: 10) {
                        Text(String(format: "%02d", idx + 1))
                            .font(.system(size: 11, weight: .bold, design: .monospaced))
                            .foregroundStyle(Color(hex: 0x6366F1))
                            .frame(width: 24, height: 24)
                            .background(Color(hex: 0x6366F1).opacity(0.14), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                        VStack(alignment: .leading, spacing: 2) {
                            Text(item.name).font(.system(size: 12.5, weight: .semibold)).foregroundStyle(p.ink).lineLimit(1)
                            HStack(spacing: 6) {
                                Text(item.activeDays.map { "使用 \($0) 天" } ?? "近期活跃")
                                    .font(.system(size: 10.5)).foregroundStyle(p.muted)
                                if let delta = item.previousDeltaPct, delta != 0 {
                                    deltaChip(delta, isPercent: true)
                                }
                            }
                        }
                        Spacer()
                        HStack(alignment: .firstTextBaseline, spacing: 2) {
                            Text("\(item.useCount)").font(.system(size: 13, weight: .bold, design: .monospaced)).foregroundStyle(p.ink)
                            Text("次").font(.system(size: 10.5)).foregroundStyle(p.muted)
                        }
                    }
                    .padding(.horizontal, 10).padding(.vertical, 8)
                    .background(p.inset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                }
            }
        }
    }

    private func deviceSyncSection(_ p: NexAgentPalette, sync: CliStatsSyncInfo?, devices: [CliStatsDeviceOption]) -> some View {
        let status = sync?.status ?? (sync?.lastCommittedAt != nil ? "healthy" : "unknown")
        let statusText = status == "healthy" ? "同步正常" : status == "warning" ? "同步告警" : "等待同步"
        let statusColor: Color = status == "healthy" ? Color(hex: 0x0EA5E9) : status == "warning" ? Color(hex: 0xF59E0B) : p.muted
        let onlineCount = devices.filter { $0.online == true }.count

        return sectionCard(p, title: "设备与同步", trailing: {
            Text(statusText)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(statusColor)
                .padding(.horizontal, 9).padding(.vertical, 3)
                .background(statusColor.opacity(0.14), in: Capsule())
        }) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    syncFactBox(p, label: "最近提交", value: relativeTime(sync?.lastCommittedAt))
                    syncFactBox(p, label: "待同步记录", value: sync?.pendingLocalCount.map { "\($0)" } ?? "—")
                    syncFactBox(p, label: "已连接设备", value: onlineCount > 0 ? "\(devices.count) (\(onlineCount) 在线)" : "\(devices.count)")
                }
                if !devices.isEmpty {
                    VStack(spacing: 6) {
                        ForEach(devices.prefix(5)) { dev in
                            let owner = dev.collectorOwner == "nexbot" ? "NexBot 内置采集" : dev.collectorOwner == "tokendance" ? "TokenDance 桌面端" : nil
                            let meta = [dev.osType.isEmpty ? nil : dev.osType, dev.architecture, dev.collectorVersion.map { "v\($0)" }, owner].compactMap { $0 }.joined(separator: " · ")
                            let ok = dev.online != false && dev.installationStatus != "disabled" && dev.installationStatus != "revoked"
                            HStack(spacing: 9) {
                                Image(systemName: "desktopcomputer")
                                    .font(.system(size: 13))
                                    .foregroundStyle(Color(hex: 0x6366F1))
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(dev.deviceName?.isEmpty == false ? dev.deviceName! : "\(dev.osType) (\(dev.installationId.prefix(6)))")
                                        .font(.system(size: 12, weight: .semibold))
                                        .foregroundStyle(p.ink)
                                        .lineLimit(1)
                                    Text(meta.isEmpty ? "采集设备" : meta)
                                        .font(.system(size: 10.5))
                                        .foregroundStyle(p.muted)
                                        .lineLimit(1)
                                }
                                Spacer()
                                Text(relativeTime(dev.lastSeenAt))
                                    .font(.system(size: 10.5, design: .monospaced))
                                    .foregroundStyle(p.muted)
                                Circle()
                                    .fill(ok ? Color(hex: 0x0EA5E9) : Color(hex: 0xF59E0B))
                                    .frame(width: 7, height: 7)
                            }
                            .padding(.horizontal, 10).padding(.vertical, 7)
                            .background(p.inset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        }
                    }
                }
            }
        }
    }

    private func syncFactBox(_ p: NexAgentPalette, label: String, value: String) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(label).font(.system(size: 10.5)).foregroundStyle(p.muted)
            Text(value)
                .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                .foregroundStyle(p.ink)
                .lineLimit(1)
                .minimumScaleFactor(0.8)
        }
        .padding(.horizontal, 10).padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(p.inset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    private func deltaChip(_ value: Double, isPercent: Bool) -> some View {
        let up = value > 0
        let color = up ? Color(hex: 0x6366F1) : Color(hex: 0xE11D48)
        let text = isPercent ? String(format: "%.0f%%", abs(value)) : "\(Int(abs(value)))"
        return HStack(spacing: 1) {
            Image(systemName: up ? "arrow.up.right" : "arrow.down.right").font(.system(size: 8.5, weight: .bold))
            Text(text).font(.system(size: 10, weight: .semibold, design: .monospaced))
        }
        .foregroundStyle(color)
        .padding(.horizontal, 5).padding(.vertical, 1)
        .background(color.opacity(0.14), in: Capsule())
    }

    private func kpiCard(
        _ p: NexAgentPalette,
        title: String,
        badge: String? = nil,
        icon: String,
        value: String,
        unit: String?,
        sub: String,
        highlight: Color? = nil,
        iconColor: Color? = nil,
        progress: Double? = nil,
        tpsDist: CliStatsMetricDouble? = nil
    ) -> some View {
        VStack(alignment: .leading, spacing: 7) {
            HStack(spacing: 5) {
                Text(title).font(.system(size: 11.5, weight: .medium)).foregroundStyle(p.muted)
                if let badge {
                    Text(badge)
                        .font(.system(size: 9.5, weight: .semibold))
                        .foregroundStyle(highlight ?? statsAccent)
                        .padding(.horizontal, 5)
                        .padding(.vertical, 1.5)
                        .background((highlight ?? statsAccent).opacity(0.14), in: Capsule())
                }
                Spacer()
                Image(systemName: icon).font(.system(size: 12)).foregroundStyle(highlight ?? iconColor ?? p.muted)
            }
            HStack(alignment: .firstTextBaseline, spacing: 3) {
                Text(value)
                    .font(.system(size: 21, weight: .bold, design: .monospaced))
                    .monospacedDigit()
                    .foregroundStyle(p.ink)
                    .lineLimit(1)
                    .minimumScaleFactor(0.75)
                if let unit {
                    Text(unit).font(.system(size: 11.5, weight: .medium)).foregroundStyle(p.muted)
                }
            }
            if let tpsDist {
                HStack(spacing: 6) {
                    tpsDistCell(p, label: "均值", value: formatTpsNumber(tpsDist.mean ?? tpsDist.value), accent: nil)
                    tpsDistCell(p, label: "中位", value: formatTpsNumber(tpsDist.p50 ?? tpsDist.value), accent: highlight ?? statsAccent)
                    tpsDistCell(p, label: "P99", value: formatTpsNumber(tpsDist.p99), accent: nil)
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 5)
                .background(p.inset.opacity(0.75), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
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
                    Text("00:00"); Spacer(); Text("06:00"); Spacer(); Text("12:00"); Spacer(); Text("18:00"); Spacer(); Text("23:00")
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
                        let isSel = trendView == item
                        Button {
                            trendView = item
                            selectedTrendIdx = nil
                        } label: {
                            Text(item.label)
                                .font(.system(size: 11, weight: isSel ? .semibold : .medium))
                                .foregroundStyle(isSel ? p.ink : p.muted)
                                .padding(.horizontal, 8).padding(.vertical, 4)
                                .background(isSel ? p.surface : .clear, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(2)
                .background(p.inset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }) {
                trendChart(p, points: data.trendPoints)
            }

            AgentModelShareCard(
                models: data.models,
                selectedModel: selectedModel,
                onSelect: { selectedModel = selectedModel == $0 ? "" : $0 }
            )

            sectionCard(p, title: "模型效率明细", badge: "\(data.models.count) 个模型") {
                if data.models.isEmpty {
                    Text("暂无模型记录").font(.system(size: 12)).foregroundStyle(p.muted)
                } else {
                    let maxTps = max(1.0, data.models.compactMap { primaryTpsValue($0.outputTps) }.max() ?? 1.0)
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
                                    if let p99 = agent.outputTps.p99, p99.isFinite, p99 > 0 {
                                        Text("TPS \(formatTps(agent.outputTps)) · P99 \(formatTpsNumber(p99))")
                                    } else {
                                        Text("TPS \(formatTps(agent.outputTps))")
                                    }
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
            case .tps: primaryTpsValue(pt.outputTps) ?? 0
            case .cache: ratePercent(pt.cacheHitRate)
            case .byModel, .byHarness: Double(pt.totalTokens)
            }
        }
        let p99Values: [Double?] = trendView == .tps
            ? points.map { pt in
                guard let v = pt.outputTps.p99, v.isFinite, v > 0 else { return nil }
                return v
            }
            : Array(repeating: nil, count: points.count)
        let maxP99 = p99Values.compactMap { $0 }.max() ?? 0
        let maxVal = trendView == .cache ? 100.0 : max(1.0, max(values.max() ?? 1.0, maxP99) * 1.1)
        let lineColor: Color = switch trendView {
        case .tps: Color(hex: 0x8B5CF6)
        case .cache: Color(hex: 0x0EA5E9)
        case .byModel, .byHarness: Color(hex: 0x6366F1)
        }
        let activeIdx: Int? = selectedTrendIdx.flatMap { idx in
            points.isEmpty ? nil : min(max(0, idx), points.count - 1)
        }

        return Group {
            if points.isEmpty {
                Text("暂无趋势数据").font(.system(size: 12)).foregroundStyle(p.muted)
            } else {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        if let idx = activeIdx {
                            let pt = points[idx]
                            let valText: String = switch trendView {
                            case .tps:
                                if hasTpsDistribution(pt.outputTps) {
                                    "中位 \(formatTps(pt.outputTps)) · 均 \(formatTpsNumber(pt.outputTps.mean)) · P99 \(formatTpsNumber(pt.outputTps.p99)) tok/s"
                                } else {
                                    "\(formatTps(pt.outputTps)) tok/s"
                                }
                            case .cache: formatRate(pt.cacheHitRate)
                            case .byModel, .byHarness: "\(formatTokens(pt.totalTokens)) Token"
                            }
                            Text(shortBucket(pt.bucket))
                                .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                                .foregroundStyle(p.ink)
                            Text(valText)
                                .font(.system(size: 12, weight: .bold, design: .monospaced))
                                .foregroundStyle(lineColor)
                                .lineLimit(1)
                        }
                        Spacer()
                        Text(trendView == .tps && maxP99 > 0 ? "实线 中位 · 虚线 P99" : "拖动或悬停查看各点")
                            .font(.system(size: 10.5))
                            .foregroundStyle(p.muted)
                    }

                    if trendView == .tps || trendView == .cache {
                        GeometryReader { geo in
                            let w = max(1, geo.size.width)
                            let h = max(1, geo.size.height)
                            let coords: [CGPoint] = values.enumerated().map { idx, val in
                                let x = points.count == 1 ? w / 2 : (CGFloat(idx) / CGFloat(points.count - 1)) * w
                                let y = h - CGFloat(max(0, min(1, val / maxVal))) * (h - 14) - 4
                                return CGPoint(x: x, y: y)
                            }
                            let p99Pairs: [(idx: Int, p50: CGPoint, p99: CGPoint)] = trendView == .tps
                                ? p99Values.enumerated().compactMap { idx, raw in
                                    guard let raw, idx < coords.count else { return nil }
                                    let x = coords[idx].x
                                    let y = h - CGFloat(max(0, min(1, raw / maxVal))) * (h - 14) - 4
                                    return (idx: idx, p50: coords[idx], p99: CGPoint(x: x, y: y))
                                }
                                : []
                            ZStack {
                                if p99Pairs.count > 1 {
                                    Path { path in
                                        for (i, entry) in p99Pairs.enumerated() {
                                            if i == 0 { path.move(to: entry.p99) }
                                            else {
                                                let prev = p99Pairs[i - 1].p99
                                                let mid = (prev.x + entry.p99.x) / 2
                                                path.addCurve(to: entry.p99, control1: CGPoint(x: mid, y: prev.y), control2: CGPoint(x: mid, y: entry.p99.y))
                                            }
                                        }
                                        for entry in p99Pairs.reversed() {
                                            path.addLine(to: entry.p50)
                                        }
                                        path.closeSubpath()
                                    }
                                    .fill(lineColor.opacity(0.11))
                                }

                                Path { path in
                                    for (i, pt) in coords.enumerated() {
                                        if i == 0 { path.move(to: pt) }
                                        else {
                                            let prev = coords[i - 1]
                                            let mid = (prev.x + pt.x) / 2
                                            path.addCurve(to: pt, control1: CGPoint(x: mid, y: prev.y), control2: CGPoint(x: mid, y: pt.y))
                                        }
                                    }
                                    if let last = coords.last, let first = coords.first {
                                        path.addLine(to: CGPoint(x: last.x, y: h))
                                        path.addLine(to: CGPoint(x: first.x, y: h))
                                        path.closeSubpath()
                                    }
                                }
                                .fill(LinearGradient(colors: [lineColor.opacity(0.32), lineColor.opacity(0.02)], startPoint: .top, endPoint: .bottom))

                                if p99Pairs.count > 1 {
                                    Path { path in
                                        for (i, entry) in p99Pairs.enumerated() {
                                            if i == 0 { path.move(to: entry.p99) }
                                            else {
                                                let prev = p99Pairs[i - 1].p99
                                                let mid = (prev.x + entry.p99.x) / 2
                                                path.addCurve(to: entry.p99, control1: CGPoint(x: mid, y: prev.y), control2: CGPoint(x: mid, y: entry.p99.y))
                                            }
                                        }
                                    }
                                    .stroke(lineColor.opacity(0.55), style: StrokeStyle(lineWidth: 1.4, lineCap: .round, dash: [3.5, 3.5]))
                                }

                                Path { path in
                                    for (i, pt) in coords.enumerated() {
                                        if i == 0 { path.move(to: pt) }
                                        else {
                                            let prev = coords[i - 1]
                                            let mid = (prev.x + pt.x) / 2
                                            path.addCurve(to: pt, control1: CGPoint(x: mid, y: prev.y), control2: CGPoint(x: mid, y: pt.y))
                                        }
                                    }
                                }
                                .stroke(lineColor, style: StrokeStyle(lineWidth: 2.2, lineCap: .round))

                                if let idx = activeIdx, idx < coords.count {
                                    let c = coords[idx]
                                    let p99Pt = p99Pairs.first(where: { $0.idx == idx })?.p99
                                    let topY = min(c.y, p99Pt?.y ?? c.y)
                                    Path { path in
                                        path.move(to: CGPoint(x: c.x, y: topY))
                                        path.addLine(to: CGPoint(x: c.x, y: h))
                                    }
                                    .stroke(lineColor.opacity(0.6), style: StrokeStyle(lineWidth: 1, dash: [3, 3]))
                                    if let p99Pt {
                                        Circle()
                                            .fill(p.surface)
                                            .overlay(Circle().stroke(lineColor, lineWidth: 1.8))
                                            .frame(width: 7, height: 7)
                                            .position(p99Pt)
                                    }
                                    Circle()
                                        .fill(lineColor)
                                        .overlay(Circle().stroke(p.surface, lineWidth: 2))
                                        .frame(width: 9, height: 9)
                                        .position(c)
                                }
                            }
                            .contentShape(Rectangle())
                            .onContinuousHover { phase in
                                switch phase {
                                case .active(let location):
                                    let frac = max(0, min(1, location.x / w))
                                    selectedTrendIdx = Int(round(frac * CGFloat(max(0, points.count - 1))))
                                case .ended:
                                    selectedTrendIdx = nil
                                }
                            }
                            .gesture(
                                DragGesture(minimumDistance: 0)
                                    .onChanged { g in
                                        let frac = max(0, min(1, g.location.x / w))
                                        selectedTrendIdx = Int(round(frac * CGFloat(max(0, points.count - 1))))
                                    }
                                    .onEnded { _ in
                                        selectedTrendIdx = nil
                                    }
                            )
                        }
                        .frame(height: 132)
                        .overlay(alignment: .bottom) { Rectangle().fill(p.border).frame(height: 1) }
                    } else {
                        HStack(alignment: .bottom, spacing: 3) {
                            ForEach(Array(points.enumerated()), id: \.offset) { idx, pt in
                                let val = values[idx]
                                let ratio = val > 0 ? max(0.05, min(1.0, val / maxVal)) : 0.02
                                let isSel = activeIdx == idx
                                RoundedRectangle(cornerRadius: 3, style: .continuous)
                                    .fill(
                                        LinearGradient(
                                            colors: isSel ? [Color(hex: 0xD946EF), Color(hex: 0x6366F1)] : [Color(hex: 0x818CF8), Color(hex: 0x4F46E5)],
                                            startPoint: .top,
                                            endPoint: .bottom
                                        )
                                    )
                                    .opacity(val > 0 ? (activeIdx == nil || isSel ? 0.95 : 0.55) : 0.18)
                                    .frame(maxWidth: .infinity)
                                    .frame(height: max(3, CGFloat(ratio) * 124))
                                    .onTapGesture { selectedTrendIdx = idx }
                                    .help("\(pt.bucket) · \(formatTokens(pt.totalTokens)) tokens")
                            }
                        }
                        .frame(height: 128, alignment: .bottom)
                        .overlay(alignment: .bottom) { Rectangle().fill(p.border).frame(height: 1) }
                    }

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
        let tpsRatio = min(1.0, max(0, (primaryTpsValue(item.outputTps) ?? 0) / maxTps))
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
            HStack(spacing: 12) {
                metricBar(p, label: "TPS \(formatTps(item.outputTps))", ratio: tpsRatio, color: Color(hex: 0x8B5CF6))
                if hasTpsDistribution(item.outputTps) {
                    Text("均 \(formatTpsNumber(item.outputTps.mean)) / P99 \(formatTpsNumber(item.outputTps.p99))")
                        .font(.system(size: 10.5, design: .monospaced))
                        .monospacedDigit()
                        .foregroundStyle(p.muted)
                        .lineLimit(1)
                }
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
                                        badgePill(p, text: quotaStatusLabel(agent.status))
                                    }
                                    ForEach(agent.windows) { win in
                                        quotaWindowRow(p, window: win, showProvider: agent.harnessId == "antigravity")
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

    private func quotaStatusLabel(_ status: String) -> String {
        switch status {
        case "ready", "ok": "正常"
        case "stale": "数据较旧"
        case "expired": "已过期"
        case "unavailable", "no_quota": "暂无额度"
        case "auth_required": "需要登录"
        case "unlimited": "不限额度"
        default: status
        }
    }

    private func quotaWindowRow(_ p: NexAgentPalette, window: CliStatsQuotaWindow, showProvider: Bool) -> some View {
        let pct = max(0, min(100, window.usedPercent))
        let provider = showProvider ? window.provider.flatMap { $0 == "Google" || $0.isEmpty ? nil : " · " + $0 } ?? "" : ""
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
                Text(quotaWindowLabel(window.label, minutes: window.windowMinutes) + provider)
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
                        ForEach(Array(data.items.enumerated()), id: \.offset) { idx, item in
                            let ratio = Double(item.useCount) / Double(maxCount)
                            let sr = formatRate(item.successRate)
                            let dur = item.avgDurationMs.value.map { formatDuration(Int($0)) }
                            HStack(spacing: 10) {
                                Text(String(format: "%02d", idx + 1))
                                    .font(.system(size: 11, weight: .bold, design: .monospaced))
                                    .foregroundStyle(Color(hex: 0x6366F1))
                                    .frame(width: 24, height: 24)
                                    .background(Color(hex: 0x6366F1).opacity(0.14), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(item.name)
                                        .font(.system(size: 12.5, weight: .semibold))
                                        .foregroundStyle(p.ink)
                                        .lineLimit(1)
                                    if let days = item.activeDays, days > 0 {
                                        Text("使用 \(days) 天").font(.system(size: 10.5)).foregroundStyle(p.muted)
                                    }
                                }
                                .frame(minWidth: 90, maxWidth: .infinity, alignment: .leading)
                                GeometryReader { proxy in
                                    ZStack(alignment: .leading) {
                                        Capsule().fill(p.surface)
                                        Capsule()
                                            .fill(LinearGradient(colors: [Color(hex: 0x6366F1), Color(hex: 0xEC4899)], startPoint: .leading, endPoint: .trailing))
                                            .frame(width: max(0.04, ratio) * proxy.size.width)
                                    }
                                }
                                .frame(width: 78, height: 6)
                                HStack(spacing: 5) {
                                    Text("\(item.useCount) 次\(sr == "--" ? "" : " · \(sr)")\(dur.map { " · \($0)" } ?? "")")
                                        .font(.system(size: 11, design: .monospaced))
                                        .monospacedDigit()
                                        .foregroundStyle(p.muted)
                                        .lineLimit(1)
                                    if let delta = item.previousDeltaPct, delta != 0 {
                                        deltaChip(delta, isPercent: true)
                                    }
                                }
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

    // MARK: - Activity Tab

    @ViewBuilder
    private func activityContent(_ p: NexAgentPalette) -> some View {
        if let data = activityData {
            if data.supported == false {
                emptyCard(p, title: "TokenDance 服务端尚未开启内部活动明细接口", subtitle: "升级 TokenDance 服务端启用 /api/internal/nex/activity 后将自动展示逐条调用记录")
            } else if activityItems.isEmpty {
                emptyCard(p, title: loading ? "正在加载活动明细…" : "本周期暂无活动明细记录", subtitle: nil)
            } else {
                sectionCard(p, title: "最近活动明细", badge: "\(activityItems.count) 条记录") {
                    VStack(spacing: 7) {
                        ForEach(Array(activityItems.enumerated()), id: \.offset) { _, row in
                            HStack(spacing: 10) {
                                harnessBadge(p, harnessId: row.agentId)
                                VStack(alignment: .leading, spacing: 2) {
                                    HStack(spacing: 6) {
                                        Text(row.agentId)
                                            .font(.system(size: 12.5, weight: .semibold))
                                            .foregroundStyle(p.ink)
                                        if let model = row.modelId, !model.isEmpty {
                                            Text(model)
                                                .font(.system(size: 11.5))
                                                .foregroundStyle(p.muted)
                                                .lineLimit(1)
                                        }
                                    }
                                    HStack(spacing: 8) {
                                        Text(row.date).font(.system(size: 10.5, design: .monospaced))
                                        if let msgs = row.messageCount, msgs > 0 { Text("\(msgs) 消息") }
                                        if let dur = row.activeDurationMs, dur > 0 { Text(formatDuration(dur)) }
                                        if row.generatedCodeLines > 0 { Text("+\(formatTokens(row.generatedCodeLines)) 行") }
                                    }
                                    .font(.system(size: 10.5))
                                    .foregroundStyle(p.muted)
                                }
                                Spacer()
                                Text("\(formatTokens(row.totalTokens)) tok")
                                    .font(.system(size: 12, weight: .bold, design: .monospaced))
                                    .foregroundStyle(p.ink)
                            }
                            .padding(.horizontal, 11).padding(.vertical, 8)
                            .background(p.inset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        }

                        if let cursor = data.nextCursor, !cursor.isEmpty {
                            Button {
                                Task { await loadMoreActivity(cursor: cursor) }
                            } label: {
                                Text(loadingMoreActivity ? "加载中…" : "加载更多记录")
                                    .font(.system(size: 12, weight: .semibold))
                                    .foregroundStyle(statsAccent)
                                    .padding(.horizontal, 14).padding(.vertical, 7)
                                    .background(statsAccent.opacity(0.10), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            }
                            .buttonStyle(.plain)
                            .disabled(loadingMoreActivity)
                            .padding(.top, 4)
                        }
                    }
                }
            }
        } else {
            emptyCard(p, title: loading ? "正在加载活动明细…" : "暂无活动明细", subtitle: nil)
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
        let agent = selectedAgent.isEmpty ? nil : selectedAgent
        let model = selectedModel.isEmpty ? nil : selectedModel

        do {
            switch tab {
            case .overview:
                overview = try await client.cliStatsOverview(range: range.rawValue, deviceId: devId, installationId: instId, agent: agent, model: model)
            case .models:
                let mode = trendView == .byHarness ? "by_harness" : "by_model"
                modelsData = try await client.cliStatsModels(range: range.rawValue, deviceId: devId, installationId: instId, agent: agent, model: model, mode: mode)
            case .quotas:
                quotasData = try await client.cliStatsQuotas(deviceId: devId, installationId: instId)
            case .skills:
                skillsData = try await client.cliStatsSkills(range: range.rawValue, deviceId: devId, installationId: instId, agent: agent)
            case .activity:
                let res = try await client.cliStatsActivity(range: range.rawValue, agent: agent, model: model, limit: 50)
                activityData = res
                activityItems = res.items
            }
        } catch {
            if !Task.isCancelled {
                errorText = CliErrorText.text(for: error)
            }
        }
    }

    private func loadMoreActivity(cursor: String) async {
        guard !loadingMoreActivity else { return }
        loadingMoreActivity = true
        defer { loadingMoreActivity = false }
        do {
            let next = try await client.cliStatsActivity(
                range: range.rawValue,
                agent: selectedAgent.isEmpty ? nil : selectedAgent,
                model: selectedModel.isEmpty ? nil : selectedModel,
                cursor: cursor,
                limit: 50
            )
            activityData = next
            activityItems.append(contentsOf: next.items)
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

    private func tpsDistCell(_ p: NexAgentPalette, label: String, value: String, accent: Color?) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(label)
                .font(.system(size: 9.5))
                .foregroundStyle(p.muted)
            Text(value)
                .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(accent ?? p.ink)
                .lineLimit(1)
                .minimumScaleFactor(0.8)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private func primaryTpsValue(_ m: CliStatsMetricDouble) -> Double? {
        let raw = m.p50 ?? m.value
        guard let raw, raw.isFinite, raw > 0 else { return nil }
        return raw
    }

    private func hasTpsDistribution(_ m: CliStatsMetricDouble) -> Bool {
        (m.p50.map { $0.isFinite && $0 > 0 } ?? false) || (m.p99.map { $0.isFinite && $0 > 0 } ?? false)
    }

    private func formatTpsNumber(_ v: Double?) -> String {
        guard let v, v.isFinite, v > 0 else { return "--" }
        return v >= 100 ? String(format: "%.0f", v) : String(format: "%.1f", v)
    }

    private func formatTps(_ m: CliStatsMetricDouble) -> String {
        formatTpsNumber(primaryTpsValue(m))
    }

    private func formatDecimal(_ m: CliStatsMetricDouble?) -> String {
        guard let v = m?.value, v.isFinite else { return "--" }
        return v >= 100 ? "\(Int(v.rounded()))" : String(format: "%.1f", v)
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

    private func relativeTime(_ iso: String?) -> String {
        guard let iso, !iso.isEmpty else { return "—" }
        let f1 = ISO8601DateFormatter()
        f1.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let f2 = ISO8601DateFormatter()
        guard let date = f1.date(from: iso) ?? f2.date(from: iso) else { return "—" }
        let mins = Int(Date().timeIntervalSince(date) / 60)
        if mins < 1 { return "刚刚" }
        if mins < 60 { return "\(mins) 分钟前" }
        let hrs = mins / 60
        if hrs < 24 { return "\(hrs) 小时前" }
        return "\(hrs / 24) 天前"
    }

    private func shortWatermark(_ iso: String?) -> String {
        guard let iso, iso.count >= 10 else { return "" }
        let parts = iso.prefix(10).split(separator: "-")
        guard parts.count == 3 else { return "" }
        return "\(parts[1]).\(parts[2])"
    }

    private func quotaWindowLabel(_ label: String, minutes: Int) -> String {
        let lower = label.lowercased()
        if lower == "five_hour" || lower == "5h" || minutes == 300 { return "5 小时窗口" }
        if lower == "weekly" || lower == "7d" || minutes == 10080 { return "每周窗口" }
        if lower == "daily" || lower == "24h" || minutes == 1440 { return "每日窗口" }
        return label.isEmpty ? "\(minutes)m" : label
    }

    private func shortBucket(_ bucket: String) -> String {
        if bucket.count >= 16, bucket.contains(":") { return String(bucket.dropFirst(5).prefix(11)).replacingOccurrences(of: "-", with: ".") }
        if bucket.count >= 10 { return String(bucket.dropFirst(5).prefix(5)).replacingOccurrences(of: "-", with: ".") }
        return bucket
    }
}

// MARK: - Shared Non-Green Multi-Hue Spectrum

private enum StatsMultiHue {
    static let palette: [Color] = [
        Color(hex: 0x6366F1), // Indigo
        Color(hex: 0x0EA5E9), // Sky
        Color(hex: 0xA855F7), // Violet
        Color(hex: 0xF43F5E), // Rose
        Color(hex: 0xF59E0B), // Amber
        Color(hex: 0xEC4899), // Pink
        Color(hex: 0x3B82F6), // Cobalt
        Color(hex: 0xF97316), // Tangerine
    ]

    static func harnessColor(_ key: String, index: Int) -> Color {
        switch key.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "claude", "claude-code": return Color(hex: 0xF97316)
        case "codex": return Color(hex: 0x6366F1)
        case "agy", "antigravity": return Color(hex: 0xA855F7)
        case "cursor": return Color(hex: 0x0EA5E9)
        case "zcode": return Color(hex: 0xEC4899)
        case "gemini": return Color(hex: 0x3B82F6)
        case "windsurf": return Color(hex: 0xD946EF)
        default: return palette[index % palette.count]
        }
    }

    static func compactTokens(_ n: Int) -> String {
        if n <= 0 { return "0" }
        let d = Double(n)
        if d >= 1e9 { return String(format: "%.2fB", d / 1e9) }
        if d >= 1e6 { return String(format: d >= 1e7 ? "%.1fM" : "%.2fM", d / 1e6) }
        if d >= 1e3 { return String(format: "%.1fK", d / 1e3) }
        return "\(n)"
    }
}

// MARK: - 1 & 2. Token Trajectory Smooth Bezier Area + Structure Breakdown

private struct AgentTrajectoryCard: View {
    let points: [CliStatsTrendPoint]
    let period: String
    let summary: CliStatsSummary
    let granularity: String?

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.prism.rawValue
    @State private var mode: Int = 0 // 0 = total spline, 1 = structure stacked
    @State private var activeIdx: Int? = nil

    private var palette: NexAgentPalette {
        (NexAgentSkin(rawValue: nexAgentSkinRaw) ?? .prism).palette
    }

    private struct Segment: Identifiable {
        let id: String
        let label: String
        let value: Int
        let color: Color
    }

    private var structureSegments: [Segment] {
        let rawIn = summary.inputContextTokens ?? summary.inputTokens
        let cacheRead = max(0, summary.cacheReadTokens)
        let freshInput = rawIn >= cacheRead ? rawIn - cacheRead : rawIn
        return [
            Segment(id: "cacheRead", label: "缓存读取", value: cacheRead, color: Color(hex: 0x0EA5E9)),
            Segment(id: "cacheWrite", label: "缓存写入", value: max(0, summary.cacheWriteTokens), color: Color(hex: 0x6366F1)),
            Segment(id: "freshInput", label: "新输入", value: max(0, freshInput), color: Color(hex: 0xA855F7)),
            Segment(id: "output", label: "输出", value: max(0, summary.outputTokens), color: Color(hex: 0xF43F5E)),
            Segment(id: "reasoning", label: "推理", value: max(0, summary.reasoningTokens), color: Color(hex: 0xF59E0B)),
        ].filter { $0.value > 0 }
    }

    private func shortBucket(_ b: String) -> String {
        if b.count >= 16, b.contains(":") { return String(b.dropFirst(5).prefix(11)).replacingOccurrences(of: "-", with: ".") }
        if b.count >= 10 { return String(b.dropFirst(5).prefix(5)).replacingOccurrences(of: "-", with: ".") }
        return b
    }

    var body: some View {
        let p = palette
        let maxTotal = max(1.0, Double(points.map(\.totalTokens).max() ?? 1) * 1.08)
        let currentIdx: Int? = activeIdx.flatMap { idx in
            points.isEmpty ? nil : min(max(0, idx), points.count - 1)
        }
        let granLabel = granularity == "hour" || period == "today" ? "按小时" : granularity == "month" ? "按月" : "按天"
        let segSum = max(1, structureSegments.reduce(0) { $0 + $1.value })

        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 4) {
                    Text("Token 创作轨迹")
                        .font(.system(size: 13.5, weight: .semibold))
                        .foregroundStyle(p.ink)
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text(StatsMultiHue.compactTokens(summary.totalTokens))
                            .font(.system(size: 26, weight: .bold, design: .monospaced))
                            .foregroundStyle(p.ink)
                        Text("Token")
                            .font(.system(size: 12))
                            .foregroundStyle(p.muted)
                        Text(granLabel)
                            .font(.system(size: 10.5))
                            .foregroundStyle(p.muted)
                            .padding(.horizontal, 7).padding(.vertical, 2)
                            .background(p.inset, in: Capsule())
                    }
                }
                Spacer()
                HStack(spacing: 2) {
                    ForEach([(0, "总用量曲线"), (1, "结构堆叠")], id: \.0) { id, label in
                        Button { mode = id } label: {
                            Text(label)
                                .font(.system(size: 11, weight: mode == id ? .semibold : .medium))
                                .foregroundStyle(mode == id ? p.ink : p.muted)
                                .padding(.horizontal, 8).padding(.vertical, 4)
                                .background(mode == id ? p.surface : .clear, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(2)
                .background(p.inset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            }

            if points.isEmpty {
                Text("当前周期暂无轨迹数据")
                    .font(.system(size: 12))
                    .foregroundStyle(p.muted)
                    .frame(maxWidth: .infinity, minHeight: 140)
            } else {
                GeometryReader { geo in
                    let w = max(1, geo.size.width)
                    let h = max(1, geo.size.height)
                    let topPad: CGFloat = 46
                    let bottomPad: CGFloat = 6
                    let plotH = max(1, h - topPad - bottomPad)
                    let coords: [CGPoint] = points.enumerated().map { idx, pt in
                        let x = points.count == 1 ? w / 2 : 8 + (CGFloat(idx) / CGFloat(points.count - 1)) * (w - 16)
                        let y = (h - bottomPad) - CGFloat(Double(pt.totalTokens) / maxTotal) * plotH
                        return CGPoint(x: x, y: y)
                    }

                    ZStack {
                        // Dashed vertical guides
                        ForEach(0..<4, id: \.self) { i in
                            let gx = 8 + (CGFloat(i) / 3.0) * (w - 16)
                            Path { path in
                                path.move(to: CGPoint(x: gx, y: 24))
                                path.addLine(to: CGPoint(x: gx, y: h - bottomPad))
                            }
                            .stroke(p.border.opacity(0.65), style: StrokeStyle(lineWidth: 1, dash: [3, 5]))
                        }

                        if mode == 0 {
                            Path { path in
                                for (i, pt) in coords.enumerated() {
                                    if i == 0 { path.move(to: pt) }
                                    else {
                                        let prev = coords[i - 1]
                                        let mid = (prev.x + pt.x) / 2
                                        path.addCurve(to: pt, control1: CGPoint(x: mid, y: prev.y), control2: CGPoint(x: mid, y: pt.y))
                                    }
                                }
                                if let last = coords.last, let first = coords.first {
                                    path.addLine(to: CGPoint(x: last.x, y: h - bottomPad))
                                    path.addLine(to: CGPoint(x: first.x, y: h - bottomPad))
                                    path.closeSubpath()
                                }
                            }
                            .fill(
                                LinearGradient(
                                    colors: [Color(hex: 0x6366F1).opacity(0.42), Color(hex: 0xA855F7).opacity(0.16), Color(hex: 0x0EA5E9).opacity(0.02)],
                                    startPoint: .top,
                                    endPoint: .bottom
                                )
                            )

                            Path { path in
                                for (i, pt) in coords.enumerated() {
                                    if i == 0 { path.move(to: pt) }
                                    else {
                                        let prev = coords[i - 1]
                                        let mid = (prev.x + pt.x) / 2
                                        path.addCurve(to: pt, control1: CGPoint(x: mid, y: prev.y), control2: CGPoint(x: mid, y: pt.y))
                                    }
                                }
                            }
                            .stroke(
                                LinearGradient(colors: [Color(hex: 0x0EA5E9), Color(hex: 0x6366F1), Color(hex: 0xD946EF)], startPoint: .leading, endPoint: .trailing),
                                style: StrokeStyle(lineWidth: 2.4, lineCap: .round)
                            )
                        } else {
                            HStack(alignment: .bottom, spacing: 3) {
                                ForEach(Array(points.enumerated()), id: \.offset) { idx, pt in
                                    let cacheR = max(0, pt.cacheReadTokens)
                                    let cacheW = max(0, pt.cacheWriteTokens ?? 0)
                                    let fresh = pt.inputTokens >= cacheR ? pt.inputTokens - cacheR : pt.inputTokens
                                    let out = max(0, pt.outputTokens)
                                    let reas = max(0, pt.reasoningTokens ?? 0)
                                    let totalH = max(2, CGFloat(Double(pt.totalTokens) / maxTotal) * plotH)
                                    let parts = [
                                        (cacheR, Color(hex: 0x0EA5E9)),
                                        (cacheW, Color(hex: 0x6366F1)),
                                        (fresh, Color(hex: 0xA855F7)),
                                        (out, Color(hex: 0xF43F5E)),
                                        (reas, Color(hex: 0xF59E0B)),
                                    ]
                                    let sumP = max(1, parts.reduce(0) { $0 + $1.0 })
                                    VStack(spacing: 0) {
                                        ForEach(Array(parts.reversed().enumerated()), id: \.offset) { _, seg in
                                            if seg.0 > 0 {
                                                Rectangle().fill(seg.1).frame(height: max(1, totalH * CGFloat(seg.0) / CGFloat(sumP)))
                                            }
                                        }
                                    }
                                    .frame(maxWidth: .infinity)
                                    .clipShape(RoundedRectangle(cornerRadius: 2, style: .continuous))
                                    .opacity(currentIdx == nil || currentIdx == idx ? 1 : 0.45)
                                }
                            }
                            .padding(.horizontal, 8)
                            .padding(.top, topPad)
                            .padding(.bottom, bottomPad)
                            .frame(maxHeight: .infinity, alignment: .bottom)
                        }

                        if let idx = currentIdx, idx < coords.count {
                            let c = coords[idx]
                            let pt = points[idx]
                            Path { path in
                                path.move(to: CGPoint(x: c.x, y: c.y))
                                path.addLine(to: CGPoint(x: c.x, y: h - bottomPad))
                            }
                            .stroke(Color(hex: 0x6366F1).opacity(0.75), style: StrokeStyle(lineWidth: 1.2, dash: [3, 4]))

                            Circle()
                                .fill(Color(hex: 0x4F46E5))
                                .overlay(Circle().stroke(p.surface, lineWidth: 2.5))
                                .frame(width: 10, height: 10)
                                .position(c)

                            VStack(spacing: 1) {
                                Text(StatsMultiHue.compactTokens(pt.totalTokens))
                                    .font(.system(size: 12, weight: .bold, design: .monospaced))
                                    .foregroundStyle(Color(hex: 0xA5B4FC))
                                Text(shortBucket(pt.bucket))
                                    .font(.system(size: 9.5, design: .monospaced))
                                    .foregroundStyle(.white.opacity(0.9))
                            }
                            .padding(.horizontal, 9).padding(.vertical, 5)
                            .background(Color(hex: 0x181C30).opacity(0.95), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                            .position(x: max(48, min(w - 48, c.x)), y: max(20, c.y - 28))
                        }
                    }
                    .overlay(alignment: .bottom) { Rectangle().fill(p.border).frame(height: 1) }
                    .contentShape(Rectangle())
                    .onContinuousHover { phase in
                        switch phase {
                        case .active(let location):
                            let frac = max(0, min(1, (location.x - 8) / max(1, w - 16)))
                            activeIdx = Int(round(frac * CGFloat(max(0, points.count - 1))))
                        case .ended:
                            activeIdx = nil
                        }
                    }
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .onChanged { g in
                                let frac = max(0, min(1, (g.location.x - 8) / max(1, w - 16)))
                                activeIdx = Int(round(frac * CGFloat(max(0, points.count - 1))))
                            }
                            .onEnded { _ in
                                activeIdx = nil
                            }
                    )
                }
                .frame(height: 185)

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

            if !structureSegments.isEmpty {
                VStack(alignment: .leading, spacing: 8) {
                    GeometryReader { proxy in
                        HStack(spacing: 2) {
                            ForEach(structureSegments) { seg in
                                RoundedRectangle(cornerRadius: 3)
                                    .fill(seg.color)
                                    .frame(width: max(4, (CGFloat(seg.value) / CGFloat(segSum)) * proxy.size.width - 2))
                            }
                        }
                    }
                    .frame(height: 8)

                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 12) {
                            ForEach(structureSegments) { seg in
                                HStack(spacing: 4) {
                                    RoundedRectangle(cornerRadius: 2).fill(seg.color).frame(width: 8, height: 8)
                                    Text(seg.label).foregroundStyle(p.muted)
                                    Text(StatsMultiHue.compactTokens(seg.value)).fontWeight(.semibold).foregroundStyle(p.ink)
                                    Text(String(format: "%.1f%%", Double(seg.value) / Double(segSum) * 100)).foregroundStyle(p.muted)
                                }
                                .font(.system(size: 11))
                                .monospacedDigit()
                            }
                        }
                    }
                }
                .padding(.top, 4)
                .overlay(alignment: .top) { Rectangle().fill(p.border).frame(height: 1) }
            }

            HStack {
                HStack(spacing: 5) {
                    Circle()
                        .fill(LinearGradient(colors: [Color(hex: 0x0EA5E9), Color(hex: 0x6366F1), Color(hex: 0xD946EF)], startPoint: .topLeading, endPoint: .bottomTrailing))
                        .frame(width: 8, height: 8)
                    Text("已同步 Token").font(.system(size: 11)).foregroundStyle(p.muted)
                }
                Spacer()
                if summary.currentStreakDays > 0 {
                    HStack(spacing: 4) {
                        Image(systemName: "flame.fill").font(.system(size: 10.5))
                        Text("连续活跃 \(summary.currentStreakDays) 天\(summary.longestStreakDays > summary.currentStreakDays ? " · 最长 \(summary.longestStreakDays) 天" : "")")
                            .font(.system(size: 11, weight: .semibold))
                    }
                    .foregroundStyle(Color(hex: 0xE11D48))
                }
            }
            .padding(.top, 4)
            .overlay(alignment: .top) { Rectangle().fill(p.border).frame(height: 1) }
        }
        .padding(16)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 15, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).strokeBorder(p.border))
    }
}

// MARK: - 3. Agent Donut Chart

private struct AgentDonutCard: View {
    let agents: [CliStatsBreakdownItem]
    let selectedAgent: String
    let onSelect: (String) -> Void

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.prism.rawValue
    private var palette: NexAgentPalette {
        (NexAgentSkin(rawValue: nexAgentSkinRaw) ?? .prism).palette
    }

    private struct DonutSlice {
        let item: CliStatsBreakdownItem
        let start: Double
        let end: Double
        let pct: Double
        let color: Color
    }

    private func buildSlices() -> (slices: [DonutSlice], total: Int) {
        let active = agents.filter { $0.totalTokens > 0 }
        let total = max(1, active.reduce(0) { $0 + $1.totalTokens })
        var cursor: Double = 0
        let list = active.enumerated().map { idx, item -> DonutSlice in
            let frac = Double(item.totalTokens) / Double(total)
            let s = cursor
            cursor += frac
            let gap = active.count > 1 ? 0.008 : 0
            let e = max(s, cursor - gap)
            return DonutSlice(item: item, start: s, end: e, pct: frac * 100, color: StatsMultiHue.harnessColor(item.key, index: idx))
        }
        return (list, total)
    }

    var body: some View {
        let p = palette
        let built = buildSlices()
        let slices = built.slices
        let total = built.total

        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text("Agent 构成").font(.system(size: 13.5, weight: .semibold)).foregroundStyle(p.ink)
                Spacer()
                Text("\(slices.count) 个来源")
                    .font(.system(size: 11)).foregroundStyle(p.muted)
                    .padding(.horizontal, 8).padding(.vertical, 3)
                    .background(p.inset, in: Capsule())
            }

            if slices.isEmpty {
                Text("暂无 Agent 用量数据").font(.system(size: 12)).foregroundStyle(p.muted)
            } else {
                HStack(spacing: 18) {
                    ZStack {
                        ForEach(Array(slices.enumerated()), id: \.offset) { _, sl in
                            Circle()
                                .trim(from: sl.start, to: sl.end)
                                .stroke(sl.color, style: StrokeStyle(lineWidth: 18, lineCap: .butt))
                                .rotationEffect(.degrees(-90))
                        }
                        VStack(spacing: 2) {
                            Text("总 Tokens").font(.system(size: 9.5)).foregroundStyle(p.muted)
                            Text(StatsMultiHue.compactTokens(total))
                                .font(.system(size: 14, weight: .bold, design: .monospaced))
                                .foregroundStyle(p.ink)
                        }
                    }
                    .frame(width: 114, height: 114)
                    .padding(8)

                    VStack(spacing: 6) {
                        ForEach(Array(slices.prefix(5).enumerated()), id: \.offset) { _, sl in
                            let isSel = selectedAgent == sl.item.key
                            Button { onSelect(sl.item.key) } label: {
                                HStack(spacing: 7) {
                                    Circle().fill(sl.color).frame(width: 8, height: 8)
                                    Text(sl.item.name)
                                        .font(.system(size: 12, weight: isSel ? .semibold : .medium))
                                        .foregroundStyle(p.ink)
                                        .lineLimit(1)
                                    Spacer()
                                    Text(String(format: "%.0f%%", sl.pct))
                                        .font(.system(size: 11, design: .monospaced))
                                        .foregroundStyle(p.muted)
                                    Text(StatsMultiHue.compactTokens(sl.item.totalTokens))
                                        .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                                        .foregroundStyle(p.ink)
                                }
                                .padding(.horizontal, 8).padding(.vertical, 5)
                                .background(isSel ? Color(hex: 0x6366F1).opacity(0.14) : p.inset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(isSel ? Color(hex: 0x6366F1).opacity(0.45) : .clear))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
        }
        .padding(16)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 15, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).strokeBorder(p.border))
    }
}

// MARK: - 4. Model Share Stacked Bar + Deduplicated Ranking

private struct AgentModelShareCard: View {
    let models: [CliStatsBreakdownItem]
    let selectedModel: String
    let onSelect: (String) -> Void

    @AppStorage(NexAgentSkin.storageKey) private var nexAgentSkinRaw = NexAgentSkin.prism.rawValue
    private var palette: NexAgentPalette {
        (NexAgentSkin(rawValue: nexAgentSkinRaw) ?? .prism).palette
    }

    private struct ShareRow: Identifiable {
        let id: String
        let rawKey: String
        let label: String
        let tokens: Int
        let pct: Double
        let color: Color
        let isOther: Bool
    }

    private func foldKey(_ modelId: String) -> String {
        let lower = modelId.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
        if let range = lower.range(of: "/models/") {
            return String(lower[range.upperBound...])
        }
        return lower
    }

    private var rows: (list: [ShareRow], count: Int) {
        var merged: [String: (rawKey: String, label: String, tokens: Int, top: Int)] = [:]
        for item in models where item.totalTokens > 0 {
            let k = foldKey(item.key)
            let label = item.key.lowercased().contains("/models/") ? k : (item.name.isEmpty ? item.key : item.name)
            if var cur = merged[k] {
                cur.tokens += item.totalTokens
                if item.totalTokens > cur.top {
                    cur.top = item.totalTokens
                    cur.rawKey = item.key
                    cur.label = label
                }
                merged[k] = cur
            } else {
                merged[k] = (item.key, label, item.totalTokens, item.totalTokens)
            }
        }
        let sorted = merged.sorted { $0.value.tokens > $1.value.tokens }
        let grandTotal = max(1, sorted.reduce(0) { $0 + $1.value.tokens })
        let limit = sorted.count > 7 ? 6 : 7
        var out: [ShareRow] = sorted.prefix(limit).enumerated().map { idx, entry in
            ShareRow(
                id: entry.key,
                rawKey: entry.value.rawKey,
                label: entry.value.label,
                tokens: entry.value.tokens,
                pct: Double(entry.value.tokens) / Double(grandTotal) * 100,
                color: StatsMultiHue.palette[idx % StatsMultiHue.palette.count],
                isOther: false
            )
        }
        let rest = sorted.dropFirst(limit)
        if !rest.isEmpty {
            let restTok = rest.reduce(0) { $0 + $1.value.tokens }
            out.append(
                ShareRow(
                    id: "__other__",
                    rawKey: "",
                    label: "其他 (\(rest.count))",
                    tokens: restTok,
                    pct: Double(restTok) / Double(grandTotal) * 100,
                    color: Color(hex: 0x94A3B8),
                    isOther: true
                )
            )
        }
        return (out, sorted.count)
    }

    var body: some View {
        let p = palette
        let built = rows
        let sumTok = max(1, built.list.reduce(0) { $0 + $1.tokens })

        VStack(alignment: .leading, spacing: 11) {
            HStack {
                Text("模型占比").font(.system(size: 13.5, weight: .semibold)).foregroundStyle(p.ink)
                Spacer()
                Text("\(built.count) 个模型")
                    .font(.system(size: 11)).foregroundStyle(p.muted)
                    .padding(.horizontal, 8).padding(.vertical, 3)
                    .background(p.inset, in: Capsule())
            }

            if built.list.isEmpty {
                Text("当前周期暂无模型记录").font(.system(size: 12)).foregroundStyle(p.muted)
            } else {
                GeometryReader { proxy in
                    HStack(spacing: 2) {
                        ForEach(built.list) { row in
                            RoundedRectangle(cornerRadius: 4)
                                .fill(row.color)
                                .frame(width: max(4, (CGFloat(row.tokens) / CGFloat(sumTok)) * proxy.size.width - 2))
                        }
                    }
                }
                .frame(height: 10)

                VStack(spacing: 5) {
                    ForEach(built.list) { row in
                        let isSel = !selectedModel.isEmpty && row.rawKey == selectedModel
                        Button {
                            if !row.isOther { onSelect(row.rawKey) }
                        } label: {
                            HStack(spacing: 8) {
                                RoundedRectangle(cornerRadius: 2.5).fill(row.color).frame(width: 9, height: 9)
                                Text(row.label)
                                    .font(.system(size: 12, weight: isSel ? .semibold : .medium))
                                    .foregroundStyle(p.ink)
                                    .lineLimit(1)
                                Spacer()
                                Text(row.pct > 0 && row.pct < 0.1 ? "<0.1%" : String(format: "%.1f%%", row.pct))
                                    .font(.system(size: 11, design: .monospaced))
                                    .foregroundStyle(p.muted)
                                Text("\(StatsMultiHue.compactTokens(row.tokens)) Token")
                                    .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                                    .foregroundStyle(p.ink)
                            }
                            .padding(.horizontal, 8).padding(.vertical, 5)
                            .background(isSel ? Color(hex: 0x6366F1).opacity(0.14) : .clear, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(isSel ? Color(hex: 0x6366F1).opacity(0.45) : .clear))
                        }
                        .buttonStyle(.plain)
                        .disabled(row.isOther)
                    }
                }
            }
        }
        .padding(16)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 15, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).strokeBorder(p.border))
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
    @State private var hoveredDate: String?

    private struct HeatmapTone {
        let fill: AnyShapeStyle
        let text: Color
        let border: Color
    }

    private var skin: NexAgentSkin {
        NexAgentSkin(rawValue: nexAgentSkinRaw) ?? .prism
    }

    private var palette: NexAgentPalette {
        skin.palette
    }

    private var sortedDays: [CliStatsCalendarDay] {
        days.filter { $0.date.count == 10 }.sorted { $0.date < $1.date }
    }

    private static let shanghaiTZ = TimeZone(identifier: "Asia/Shanghai") ?? .current
    private static let weekdayNames = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"]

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
        let weekday = cal.component(.weekday, from: start)
        let leading = (weekday + 5) % 7
        return (y, m, leading, range.count)
    }

    private func parseYmd(_ date: String) -> (year: Int, month: Int, day: Int, weekday: String)? {
        let parts = date.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3 else { return nil }
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = Self.shanghaiTZ
        var comps = DateComponents()
        comps.year = parts[0]; comps.month = parts[1]; comps.day = parts[2]
        guard let d = cal.date(from: comps) else { return nil }
        let wdIndex = (cal.component(.weekday, from: d) - 1 + 7) % 7
        return (parts[0], parts[1], parts[2], Self.weekdayNames[wdIndex])
    }

    private func formatFullDate(_ date: String, today: String) -> String {
        guard let parts = parseYmd(date) else { return date }
        let base = "\(parts.year)年\(parts.month)月\(parts.day)日 \(parts.weekday)"
        return date == today ? "\(base) · 今天" : base
    }

    private func formatShortDate(_ date: String?, today: String) -> String {
        guard let date else { return "暂无记录" }
        if date == today { return "今天" }
        guard let parts = parseYmd(date) else { return date }
        return "\(parts.month)月\(parts.day)日 \(parts.weekday)"
    }

    private func formatCompact(_ n: Int) -> String {
        guard n > 0 else { return "" }
        let d = Double(n)
        if d >= 1e9 { return String(format: d >= 1e10 ? "%.1fB" : "%.2fB", d / 1e9).replacingOccurrences(of: ".00B", with: "B").replacingOccurrences(of: ".0B", with: "B") }
        if d >= 1e6 { return "\(Int((d / 1e6).rounded()))M" }
        if d >= 1e3 { return "\(Int((d / 1e3).rounded()))K" }
        return "\(n)"
    }

    private func computedLevel(for rec: CliStatsCalendarDay?, positives: [Int]) -> Int {
        guard let rec, rec.totalTokens > 0, !positives.isEmpty else { return 0 }
        let n = positives.count
        let minVal = positives[0]
        let maxVal = positives[n - 1]
        if maxVal <= minVal {
            return max(1, min(4, rec.level > 0 ? rec.level : 2))
        }
        if n < 4 {
            let ratio = Double(rec.totalTokens) / Double(maxVal)
            if ratio >= 0.8 { return 4 }
            if ratio >= 0.5 { return 3 }
            if ratio >= 0.25 { return 2 }
            return 1
        }
        let q1 = positives[Int(Double(n - 1) * 0.25)]
        let q2 = positives[Int(Double(n - 1) * 0.55)]
        let q3 = positives[Int(Double(n - 1) * 0.82)]
        if rec.totalTokens > q3 { return 4 }
        if rec.totalTokens > q2 { return 3 }
        if rec.totalTokens > q1 { return 2 }
        return 1
    }

    private func tone(for level: Int) -> HeatmapTone {
        let dark = colorScheme == .dark
        switch skin {
        case .prism:
            if dark {
                return switch level {
                case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x7C6FFF).opacity(0.15)), text: Color(hex: 0xC4BFFF), border: Color(hex: 0x8C7FFF).opacity(0.16))
                case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x7C6FFF).opacity(0.29)), text: Color(hex: 0xDCD9FF), border: Color(hex: 0x8C7FFF).opacity(0.25))
                case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x7364F5).opacity(0.49)), text: Color(hex: 0xF4F3FF), border: Color(hex: 0xB2AAFF).opacity(0.30))
                case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x7464F5), Color(hex: 0x5649EB)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0xD4D0FF).opacity(0.36))
                default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xB2BEF5).opacity(0.07)), text: palette.muted, border: Color(hex: 0xB2BEF5).opacity(0.06))
                }
            }
            return switch level {
            case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xECEEFF)), text: Color(hex: 0x4338CA), border: Color(hex: 0x5B4EF0).opacity(0.10))
            case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xD4D8FF)), text: Color(hex: 0x31289C), border: Color(hex: 0x5B4EF0).opacity(0.15))
            case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xA4ABFB)), text: Color(hex: 0x1E1869), border: Color(hex: 0x5B4EF0).opacity(0.20))
            case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x5649EB), Color(hex: 0x4338CA)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0x4338CA).opacity(0.26))
            default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF3F4FA)), text: palette.muted, border: Color(hex: 0x202848).opacity(0.045))
            }
        case .studio:
            if dark {
                return switch level {
                case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x2AB58A).opacity(0.14)), text: Color(hex: 0x86E4C4), border: Color(hex: 0x2AB58A).opacity(0.16))
                case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x2AB58A).opacity(0.28)), text: Color(hex: 0xBCF3DF), border: Color(hex: 0x2AB58A).opacity(0.25))
                case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x1D9E78).opacity(0.48)), text: Color(hex: 0xECFDF5), border: Color(hex: 0x6EE7B7).opacity(0.30))
                case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x219D76), Color(hex: 0x107659)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0xA7F3D0).opacity(0.36))
                default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xD4F0E5).opacity(0.06)), text: palette.muted, border: Color(hex: 0xD4F0E5).opacity(0.06))
                }
            }
            return switch level {
            case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xE4F4EC)), text: Color(hex: 0x0D624B), border: Color(hex: 0x0E7A5F).opacity(0.10))
            case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xBCE5D4)), text: Color(hex: 0x084C3A), border: Color(hex: 0x0E7A5F).opacity(0.15))
            case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x76C8AA)), text: Color(hex: 0x063529), border: Color(hex: 0x0E7A5F).opacity(0.20))
            case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x0F7E60), Color(hex: 0x0A5F49)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0x0A5F49).opacity(0.26))
            default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF1F6F3)), text: palette.muted, border: Color(hex: 0x0F2A21).opacity(0.045))
            }
        case .amber:
            if dark {
                return switch level {
                case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xE59D3C).opacity(0.14)), text: Color(hex: 0xF6CB82), border: Color(hex: 0xE59D3C).opacity(0.16))
                case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xE59D3C).opacity(0.28)), text: Color(hex: 0xFCE2B4), border: Color(hex: 0xE59D3C).opacity(0.25))
                case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xD48727).opacity(0.48)), text: Color(hex: 0xFFFBEB), border: Color(hex: 0xF6C97D).opacity(0.30))
                case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0xCF8120), Color(hex: 0xA85E10)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0xFDE68A).opacity(0.36))
                default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF0D6B2).opacity(0.07)), text: palette.muted, border: Color(hex: 0xF0D6B2).opacity(0.06))
                }
            }
            return switch level {
            case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xFBF0DC)), text: Color(hex: 0x8C440B), border: Color(hex: 0xB45D14).opacity(0.11))
            case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF5D5A4)), text: Color(hex: 0x6E3306), border: Color(hex: 0xB45D14).opacity(0.16))
            case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xE6AE5C)), text: Color(hex: 0x471F03), border: Color(hex: 0xB45D14).opacity(0.22))
            case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0xBC6215), Color(hex: 0x96490B)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0x96490B).opacity(0.28))
            default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF5EFE4)), text: palette.muted, border: Color(hex: 0x382A18).opacity(0.05))
            }
        case .cobalt:
            if dark {
                return switch level {
                case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x3B82F6).opacity(0.15)), text: Color(hex: 0x93C5FD), border: Color(hex: 0x60A5FA).opacity(0.16))
                case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x3B82F6).opacity(0.29)), text: Color(hex: 0xCDE2FE), border: Color(hex: 0x60A5FA).opacity(0.24))
                case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x3B82F6).opacity(0.48)), text: Color(hex: 0xF0F6FF), border: Color(hex: 0x93C5FD).opacity(0.30))
                case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x417AF5), Color(hex: 0x2563EB)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0xBFDBFE).opacity(0.36))
                default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x94AFE0).opacity(0.07)), text: palette.muted, border: Color(hex: 0x94AFE0).opacity(0.06))
                }
            }
            return switch level {
            case 1: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xE8F1FF)), text: Color(hex: 0x2956B8), border: Color(hex: 0x2563EB).opacity(0.10))
            case 2: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xC7DDFE)), text: Color(hex: 0x19419E), border: Color(hex: 0x2563EB).opacity(0.14))
            case 3: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0x8CB7FD)), text: Color(hex: 0x0F2D75), border: Color(hex: 0x2563EB).opacity(0.18))
            case 4...: HeatmapTone(fill: AnyShapeStyle(LinearGradient(colors: [Color(hex: 0x2E68EE), Color(hex: 0x1D4ED8)], startPoint: .topLeading, endPoint: .bottomTrailing)), text: .white, border: Color(hex: 0x1D4ED8).opacity(0.25))
            default: HeatmapTone(fill: AnyShapeStyle(Color(hex: 0xF3F6FB)), text: palette.muted, border: Color(hex: 0x0F172A).opacity(0.04))
            }
        }
    }

    @ViewBuilder
    private func tooltipPill(date: String, record: CliStatsCalendarDay?, today: String, align: HorizontalAlignment) -> some View {
        let fullDate = formatFullDate(date, today: today)
        let usageText: String = {
            guard let record else { return "暂无记录" }
            return record.totalTokens > 0 ? "\(record.totalTokens.formatted()) Token" : "0 Token"
        }()
        let dark = colorScheme == .dark
        VStack(alignment: align, spacing: 1) {
            Text(fullDate)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(Color(hex: 0xF8FAFC))
            Text(usageText)
                .font(.system(size: 10.5, weight: .medium, design: .monospaced))
                .monospacedDigit()
                .foregroundStyle(Color(hex: 0xE2E8F0).opacity(0.82))
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .background(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .fill(dark ? Color(hex: 0x181E30).opacity(0.96) : Color(hex: 0x0F172A).opacity(0.94))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 9, style: .continuous)
                .strokeBorder(Color.white.opacity(dark ? 0.14 : 0.08), lineWidth: 1)
        )
        .shadow(color: Color.black.opacity(dark ? 0.45 : 0.22), radius: 10, y: 4)
        .fixedSize()
    }

    @ViewBuilder
    private func dayCell(
        date: String,
        colIdx: Int,
        rec: CliStatsCalendarDay?,
        positives: [Int],
        activeSelected: String?,
        today: String,
        palette p: NexAgentPalette
    ) -> some View {
        let level = computedLevel(for: rec, positives: positives)
        let cellTone = tone(for: level)
        let tokens = rec?.totalTokens ?? 0
        let label = formatCompact(tokens)
        let isSel = activeSelected == date
        let isHovered = hoveredDate == date
        let isToday = date == today
        let tipAlign: Alignment = colIdx == 0 ? .topLeading : (colIdx == 6 ? .topTrailing : .top)
        let textAlign: HorizontalAlignment = colIdx == 0 ? .leading : (colIdx == 6 ? .trailing : .center)
        let shape = RoundedRectangle(cornerRadius: compact ? 8 : 9, style: .continuous)
        let usageSummary = rec != nil ? (label.isEmpty ? "0 Token" : "\(label) Token") : "暂无记录"
        let fullDate = formatFullDate(date, today: today)

        Button {
            guard rec != nil else { return }
            selectedDate = selectedDate == date ? nil : date
        } label: {
            ZStack {
                if !label.isEmpty {
                    Text(label)
                        .font(.system(size: compact ? 10.5 : 11, weight: .semibold, design: .monospaced))
                        .monospacedDigit()
                        .lineLimit(1)
                        .minimumScaleFactor(0.75)
                        .padding(.horizontal, 2)
                }
            }
            .foregroundStyle(cellTone.text)
            .frame(maxWidth: .infinity)
            .frame(height: compact ? 32 : 38)
            .background(cellTone.fill, in: shape)
            .overlay(
                shape.strokeBorder(
                    isSel || (isHovered && rec != nil) ? p.accent : cellTone.border,
                    lineWidth: isSel ? 1.5 : 1
                )
            )
            .overlay(alignment: .topTrailing) {
                if isToday {
                    Circle()
                        .fill(level == 4 ? Color.white.opacity(0.92) : p.accent.opacity(0.85))
                        .frame(width: 4.5, height: 4.5)
                        .padding(4)
                }
            }
            .opacity(rec == nil ? 0.44 : 1)
            .contentShape(shape)
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(fullDate) · \(usageSummary)")
        .onHover { hovering in
            if hovering {
                hoveredDate = date
            } else if hoveredDate == date {
                hoveredDate = nil
            }
        }
        .overlay(alignment: tipAlign) {
            if isHovered {
                tooltipPill(date: date, record: rec, today: today, align: textAlign)
                    .offset(y: -(compact ? 46 : 48))
                    .allowsHitTesting(false)
            }
        }
        .zIndex(isHovered ? 20 : 0)
    }

    var body: some View {
        let p = palette
        let dark = colorScheme == .dark
        let today = todayString
        let month = currentMonth
        let meta = monthMeta(month)
        let byDate = Dictionary(sortedDays.map { ($0.date, $0) }, uniquingKeysWith: { _, b in b })
        let positives = sortedDays.map(\.totalTokens).filter { $0 > 0 }.sorted()
        let monthRecords = sortedDays.filter { $0.date.hasPrefix(month) }
        let litDays = monthRecords.filter { $0.totalTokens > 0 }.count
        let monthTotal = monthRecords.reduce(0) { $0 + $1.totalTokens }
        let latestMonth = sortedDays.last?.date.prefix(7).description ?? String(today.prefix(7))
        let firstMonth = sortedDays.first?.date.prefix(7).description ?? month
        let canPrev = month > firstMonth
        let canNext = month < latestMonth
        let activeSelected = (selectedDate != nil && selectedDate!.hasPrefix(month) && byDate[selectedDate!] != nil) ? selectedDate : nil
        let summaryDate = activeSelected ?? (monthRecords.last(where: { $0.totalTokens > 0 })?.date ?? monthRecords.last?.date)
        let selectedTokens = summaryDate.flatMap { byDate[$0]?.totalTokens } ?? 0
        let weekdays = ["一", "二", "三", "四", "五", "六", "日"]
        let cols = Array(repeating: GridItem(.flexible(), spacing: 6), count: 7)

        VStack(alignment: .leading, spacing: compact ? 9 : 10) {
            HStack {
                HStack(spacing: 6) {
                    Image(systemName: "calendar")
                        .font(.system(size: 13, weight: .semibold))
                        .foregroundStyle(p.accent)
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
                    .foregroundStyle(dark ? Color(hex: 0xFCD34D) : Color(hex: 0xB45309))
                    .padding(.horizontal, 8).padding(.vertical, 3)
                    .background(Color(hex: 0xF59E0B).opacity(dark ? 0.16 : 0.11), in: Capsule())
                    .overlay(Capsule().strokeBorder(Color(hex: 0xD97706).opacity(dark ? 0.28 : 0.20), lineWidth: 1))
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
                    Button { chosenMonth = shiftMonth(month, by: -1); selectedDate = nil; hoveredDate = nil } label: {
                        Image(systemName: "chevron.left").font(.system(size: 11, weight: .semibold))
                            .frame(width: 24, height: 24)
                            .background(p.inset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    }
                    .buttonStyle(.plain).foregroundStyle(canPrev ? p.ink : p.muted.opacity(0.4))
                    .disabled(!canPrev)

                    Button { chosenMonth = shiftMonth(month, by: 1); selectedDate = nil; hoveredDate = nil } label: {
                        Image(systemName: "chevron.right").font(.system(size: 11, weight: .semibold))
                            .frame(width: 24, height: 24)
                            .background(p.inset, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                    }
                    .buttonStyle(.plain).foregroundStyle(canNext ? p.ink : p.muted.opacity(0.4))
                    .disabled(!canNext)
                }
            }

            LazyVGrid(columns: cols, spacing: 6) {
                ForEach(weekdays, id: \.self) { w in
                    Text(w).font(.system(size: 11, weight: .medium)).foregroundStyle(p.muted)
                }
            }

            LazyVGrid(columns: cols, spacing: 6) {
                ForEach(0..<meta.leading, id: \.self) { _ in Color.clear.frame(height: compact ? 32 : 38) }
                ForEach(1...meta.count, id: \.self) { dayNum in
                    let date = String(format: "%@-%02d", month, dayNum)
                    let colIdx = (meta.leading + dayNum - 1) % 7
                    dayCell(
                        date: date,
                        colIdx: colIdx,
                        rec: byDate[date],
                        positives: positives,
                        activeSelected: activeSelected,
                        today: today,
                        palette: p
                    )
                }
            }

            HStack {
                HStack(spacing: 4) {
                    Text("少").font(.system(size: 10.5)).foregroundStyle(p.muted)
                    ForEach(0..<5, id: \.self) { lv in
                        let t = tone(for: lv)
                        RoundedRectangle(cornerRadius: 3, style: .continuous)
                            .fill(t.fill)
                            .overlay(RoundedRectangle(cornerRadius: 3, style: .continuous).strokeBorder(t.border, lineWidth: 0.75))
                            .frame(width: 11, height: 11)
                    }
                    Text("多").font(.system(size: 10.5)).foregroundStyle(p.muted)
                }
                Spacer()
                HStack(spacing: 5) {
                    Text(formatShortDate(summaryDate, today: today))
                        .foregroundStyle(p.muted)
                    Text(selectedTokens > 0 ? "\(formatCompact(selectedTokens)) Token" : "0 Token")
                        .fontWeight(.semibold).foregroundStyle(p.ink)
                    Text("· 本月 \(monthTotal > 0 ? formatCompact(monthTotal) : "—")")
                        .foregroundStyle(p.muted)
                }
                .font(.system(size: 11).monospacedDigit())
            }
            .padding(.top, 5)
            .overlay(alignment: .top) { Rectangle().fill(p.border).frame(height: 1) }
        }
        .padding(compact ? 14 : 16)
        .background(p.surface, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).strokeBorder(p.border))
    }
}
