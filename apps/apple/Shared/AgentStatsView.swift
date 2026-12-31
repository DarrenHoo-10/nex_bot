import SwiftUI
import NexClientKit

/// Native macOS & iOS unified statistics dashboard (`NexAgent × TokenDance`).
/// Consumes Core BFF `/api/cli-agents/stats/{overview,models,skills,quotas}` and
/// uses the fixed Tone NexAgent palette (`Theme.nexAgent*`).
struct AgentStatsView: View {
    let client: CoreClient
    let devices: [CliDevice]
    var active: Bool = true
    var focusDate: String? = nil
    var focusNonce: Int = 0
    var scrollToEndNonce: Int = 0
    var onFocusConsumed: (@MainActor @Sendable (Int) -> Void)? = nil

    @State private var visit = UUID()

    var body: some View {
        ZStack {
            // Mac keeps every settings pane mounted. Recreate only the UI state on re-entry.
            if active {
                StatsDashboard(client: client, devices: devices, focusDate: focusDate, focusNonce: focusNonce,
                               scrollToEndNonce: scrollToEndNonce, onFocusConsumed: onFocusConsumed)
                    .id(client.statsCache.generation)
            }
        }
        .id(visit)
        .onDisappear { visit = UUID() }
    }
}

private extension CliStatsQuery.Tab {
    var label: String {
        switch self {
        case .overview: "总览"
        case .models: "模型与效率"
        case .quotas: "配额监控"
        case .skills: "Skill"
        }
    }

    var shortLabel: String {
        switch self {
        case .models: "模型"
        case .quotas: "配额"
        default: label
        }
    }
}

private struct StatsDashboard: View {
    let client: CoreClient
    let devices: [CliDevice]
    let focusDate: String?
    let focusNonce: Int
    let scrollToEndNonce: Int
    let onFocusConsumed: (@MainActor @Sendable (Int) -> Void)?
    private typealias Query = CliStatsQuery
    private typealias StatsTab = CliStatsQuery.Tab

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

    @Environment(\.scenePhase) private var scenePhase
    #if os(iOS)
    @Environment(\.horizontalSizeClass) private var sizeClass
    #endif
    @Environment(\.dynamicTypeSize) private var typeSize
    @State private var tab: StatsTab = .overview
    @State private var range: StatsRange = .today
    @State private var dayReference = Date()
    @State private var selectedDate: String? = nil
    @State private var appliedFocus: Int?
    @State private var selectedDevice: CliStatsDeviceOption?
    @State private var selectedAgent = ""
    @State private var selectedModel = ""
    @State private var filtersOpen = false
    @State private var trendView: TrendView = .byModel
    @State private var showStructure = false
    @State private var refreshTick = 0
    @State private var scrollTick = 0
    @State private var loadingID: UUID?
    @State private var handledRefresh = 0
    @State private var loaded: (query: Query, page: CliStatsPage?, issue: String?)?
    @State private var options: Options?
    @State private var fallbackAgents: [String] = []
    @State private var fallbackModels: [String] = []
    @State private var seriesSlots: [String: [String: Int]] = [:]
    @State private var modelPlot: (query: Query, plot: AgentStatsPlot)?

    private struct LoadKey: Equatable, Sendable {
        let query: Query
        let generation: UUID
        let enabled: Bool
        let refresh: Int
    }

    private struct Options {
        let devices: [CliStatsDeviceOption]
        let agents: [String]
        let models: [String]

        init(_ data: CliStatsOverviewResponse) {
            devices = data.devices
            agents = data.availableAgents.isEmpty ? data.agents?.map(\.key) ?? [] : data.availableAgents
            models = data.availableModels.isEmpty ? data.models?.map(\.key) ?? [] : data.availableModels
        }
    }

    private var loading: Bool { loadingID != nil }
    private var compactLayout: Bool {
        #if os(iOS)
        sizeClass == .compact
        #else
        false
        #endif
    }
    private var horizontalInset: CGFloat { compactLayout ? 14 : 18 }

    private var deviceOptions: [CliStatsDeviceOption] {
        if let list = options?.devices, !list.isEmpty { return list }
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

    private var availableAgents: [String] {
        if let list = options?.agents, !list.isEmpty { return list }
        return fallbackAgents
    }

    private var availableModels: [String] {
        if let list = options?.models, !list.isEmpty { return list }
        return fallbackModels
    }
    private var usesModel: Bool { tab == .overview || tab == .models }
    private var showDevice: Bool { !deviceOptions.isEmpty || selectedDevice != nil }
    private var showAgent: Bool { !availableAgents.isEmpty || !selectedAgent.isEmpty }
    private var showModel: Bool { usesModel && (!availableModels.isEmpty || !selectedModel.isEmpty) }
    private var canFilter: Bool { tab != .quotas && (showDevice || showAgent || showModel) }
    private var filterCount: Int { [selectedDevice != nil, !selectedAgent.isEmpty, usesModel && !selectedModel.isEmpty].filter { $0 }.count }

    private static let shanghaiTZ = TimeZone(identifier: "Asia/Shanghai") ?? .current
    private static let weekdayNames = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"]

    private var shanghaiToday: String { Query.today(dayReference) }

    private func isYmd(_ value: String?) -> Bool {
        guard let value, value.count == 10 else { return false }
        let parts = value.split(separator: "-")
        return parts.count == 3 && parts[0].count == 4 && parts[1].count == 2 && parts[2].count == 2 && parts.allSatisfy { Int($0) != nil }
    }

    private func shiftYmd(_ ymd: String, by days: Int) -> String {
        let parts = ymd.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3 else { return ymd }
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = Self.shanghaiTZ
        var comps = DateComponents()
        comps.year = parts[0]; comps.month = parts[1]; comps.day = parts[2] + days
        guard let next = cal.date(from: comps) else { return ymd }
        let out = cal.dateComponents([.year, .month, .day], from: next)
        return String(format: "%04d-%02d-%02d", out.year ?? parts[0], out.month ?? parts[1], out.day ?? parts[2])
    }

    private func formatDatePill(_ ymd: String) -> String {
        let parts = ymd.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3 else { return ymd }
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = Self.shanghaiTZ
        var comps = DateComponents()
        comps.year = parts[0]; comps.month = parts[1]; comps.day = parts[2]
        let weekday: String = {
            guard let d = cal.date(from: comps) else { return "" }
            let idx = (cal.component(.weekday, from: d) - 1 + 7) % 7
            return Self.weekdayNames[idx]
        }()
        let today = shanghaiToday
        let sameYear = today.hasPrefix(String(format: "%04d-", parts[0]))
        let base = sameYear ? "\(parts[1])月\(parts[2])日 \(weekday)" : "\(parts[0])年\(parts[1])月\(parts[2])日 \(weekday)"
        return ymd == today ? "\(base) · 今天" : base
    }

    private var query: Query {
        if tab == .quotas { return Query(tab: .quotas, reportingDay: shanghaiToday) }
        let day = appliedFocus != focusNonce && isYmd(focusDate) ? focusDate : selectedDate
        return Query(
            tab: tab, range: day == nil ? range.rawValue : "custom",
            reportingDay: shanghaiToday, date: day,
            deviceID: selectedDevice?.deviceId,
            installationID: selectedDevice?.deviceId == nil ? selectedDevice?.installationId : nil,
            agent: selectedAgent.isEmpty ? nil : selectedAgent,
            model: usesModel && !selectedModel.isEmpty ? selectedModel : nil,
            mode: tab == .models && trendView == .byHarness ? "by_harness" : "by_model"
        )
    }

    private var loadKey: LoadKey {
        LoadKey(query: query, generation: client.statsCache.generation, enabled: scenePhase == .active, refresh: refreshTick)
    }

    var body: some View {
        let key = loadKey
        let needsOptions = key.enabled && options == nil && (tab == .models || tab == .skills)
        VStack(spacing: 0) {
            #if os(macOS)
            header()
            tabBar()
            #endif
            ScrollViewReader { proxy in
                ScrollView {
                    Color.clear.frame(height: 1).id("stats-top")
                    #if os(iOS)
                    if compactLayout {
                        compactHeader()
                    } else {
                        header()
                        tabBar()
                    }
                    #endif
                    tabContent()
                    #if os(iOS)
                    Color.clear.frame(height: 1).id("stats-bottom")
                    #endif
                }
                .onChange(of: scrollTick) { _, _ in proxy.scrollTo("stats-top", anchor: .top) }
                .onChange(of: tab) { _, _ in proxy.scrollTo("stats-top", anchor: .top) }
                #if os(iOS)
                .refreshable { await load(key, force: true) }
                .onChange(of: scrollToEndNonce) { _, _ in proxy.scrollTo("stats-bottom", anchor: .bottom) }
                #endif
            }
        }
        .background(Theme.nexAgentCanvas)
        .navigationTitle("用量统计")
        .onChange(of: "\(focusDate ?? "")|\(focusNonce)", initial: true) { _, _ in
            guard let focusDate, isYmd(focusDate) else { return }
            appliedFocus = focusNonce
            selectTab(.overview)
            focusDay(focusDate)
            onFocusConsumed?(focusNonce)
        }
        // Relative ranges roll over in Shanghai even when the screen stays open.
        .task(id: scenePhase) {
            guard scenePhase == .active else { return }
            var calendar = Calendar(identifier: .gregorian)
            calendar.timeZone = Self.shanghaiTZ
            while !Task.isCancelled {
                let now = Date()
                if !calendar.isDate(dayReference, inSameDayAs: now) { dayReference = now }
                guard let midnight = calendar.dateInterval(of: .day, for: now)?.end else { return }
                do { try await Task.sleep(for: .seconds(midnight.timeIntervalSince(now) + 0.1)) } catch { return }
            }
        }
        .task(id: key) {
            guard key.enabled, key == loadKey, !Task.isCancelled else { return }
            var force = key.refresh != handledRefresh
            handledRefresh = key.refresh
            while !Task.isCancelled && key == loadKey {
                await load(key, force: force)
                force = false
                guard !Task.isCancelled, key == loadKey else { return }
                // A warm entry may expire partway through this visit. Back off a full interval on failure.
                let remaining = client.statsCache.cached(key.query)?.remaining ?? .zero
                let delay = remaining > .zero ? remaining : key.query.lifetime
                do { try await Task.sleep(for: delay) } catch { return }
            }
        }
        // Switching tabs can leave today's overview in flight. Join it for filter options.
        .task(id: needsOptions ? key : nil) {
            guard needsOptions, let data = try? await client.cachedStatsOverview(),
                  !Task.isCancelled, key == loadKey, options == nil,
                  data.configured, data.error?.isEmpty != false else { return }
            options = Options(data)
        }
        .onDisappear { loadingID = nil }
    }

    private func focusDay(_ date: String) {
        selectedDate = date
        filtersOpen = false
        scrollTick += 1
    }

    private func tabContent() -> some View {
        let q = query
        let current = loaded?.query == q ? loaded : nil
        let page = current?.page ?? client.statsCache.cached(q)?.page
        return VStack(alignment: .leading, spacing: 14) {
            if client.statsCache.accessDenied {
                errorCard(message: "登录已失效或没有访问权限")
            } else if q.reportingDay != Query.today() {
                ProgressView().frame(maxWidth: .infinity, minHeight: 120)
            } else if let page {
                if !page.status.configured {
                    emptyCard(title: "统计服务未连接", subtitle: "Core 尚未配置 TokenDance 统计通道")
                } else if let message = page.status.error, !message.isEmpty {
                    errorCard(message: message)
                } else {
                    if let issue = current?.issue {
                        HStack {
                            Text(issue).foregroundStyle(Theme.nexAgentMuted)
                            Button("重试") { refreshTick += 1 }.disabled(loading).tint(Theme.nexAgentAccent)
                        }
                        .font(.caption)
                    }
                    switch page {
                    case .overview(let data): overviewContent(data: data)
                    case .models(let data):
                        let previous = modelPlot?.query == q && current != nil ? modelPlot?.plot : nil
                        let plot = previous ?? .breakdown(data, previousSlots: seriesSlots[q.mode] ?? [:])
                        modelsContent(data: data, breakdown: plot)
                    case .skills(let data): skillsContent(data: data)
                    case .quotas(let data): quotasContent(data: data)
                    }
                }
            } else if let issue = current?.issue {
                errorCard(message: issue)
            } else {
                ProgressView().frame(maxWidth: .infinity, minHeight: 120)
            }
        }
        .padding(.horizontal, horizontalInset)
        .padding(.vertical, compactLayout ? 10 : 16)
        .frame(maxWidth: 1120, alignment: .leading)
        .frame(maxWidth: .infinity)
    }

    private func load(_ key: LoadKey, force: Bool) async {
        let q = key.query
        guard key.enabled, key == loadKey, q.reportingDay == Query.today(), !Task.isCancelled else { return }
        let cached = client.statsCache.cached(q)
        if let cached {
            display(cached.page, for: q)
            if !force, cached.remaining > .zero, !client.statsCache.isRefreshing(q) { return }
        }
        let id = UUID()
        loadingID = id
        defer { if loadingID == id { loadingID = nil } }
        let previous = loaded?.query == q ? loaded?.page : nil
        let staleNotice = "刷新失败，显示上次数据"
        do {
            let page = try await client.readStats(q, force: force)
            guard loadingID == id, key == loadKey, !Task.isCancelled else { return }
            if page.status.configured, !page.cacheable, let previous, previous.cacheable {
                loaded = (q, previous, staleNotice)
            } else {
                display(page, for: q)
            }
        } catch {
            guard loadingID == id, key == loadKey, !Task.isCancelled else { return }
            let failure = CoreError.wrap(error)
            if failure.isCancellation { return }
            if !failure.invalidatesCredential, let previous, previous.cacheable {
                loaded = (q, previous, staleNotice)
            } else {
                loaded = (q, nil, CliErrorText.text(for: error))
            }
        }
    }

    private func display(_ page: CliStatsPage, for q: Query) {
        if case .overview(let data) = page, data.configured, data.error?.isEmpty != false {
            options = Options(data)
        }
        if case .models(let data) = page, page.cacheable {
            let plot = AgentStatsPlot.breakdown(data, previousSlots: seriesSlots[q.mode] ?? [:])
            modelPlot = (q, plot)
            if !plot.slots.isEmpty { seriesSlots[q.mode] = plot.slots }
            if !data.agents.isEmpty { fallbackAgents = Set(fallbackAgents + data.agents.map(\.key)).sorted() }
            if !data.models.isEmpty { fallbackModels = Set(fallbackModels + data.models.map(\.key)).sorted() }
        }
        loaded = (q, page, nil)
    }

    // MARK: - Header & Filters

    private func header() -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 10) {
                #if os(macOS)
                heading()
                #endif
                Spacer(minLength: 8)
                if tab != .quotas { rangePicker() }
                refreshButton()
            }
            if tab != .quotas, let date = selectedDate { datePill(date: date) }
            if canFilter {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 8) {
                        if showDevice { deviceMenu() }
                        if showAgent { agentMenu() }
                        if showModel { modelMenu() }
                        if filterCount > 0 { resetButton() }
                    }
                }
            }
        }
        .padding(.horizontal, horizontalInset)
        .padding(.vertical, 12)
        .overlay(alignment: .bottom) { Rectangle().fill(Theme.nexAgentBorder).frame(height: 1) }
    }

    private func heading() -> some View {
        Text("用量统计").font(.headline).foregroundStyle(Theme.nexAgentInk).accessibilityAddTraits(.isHeader)
    }

    private func selectTab(_ next: StatsTab) {
        tab = next
        filtersOpen = false
    }

    private func resetButton() -> some View {
        Button {
            selectedDevice = nil
            selectedAgent = ""
            if usesModel { selectedModel = "" }
        } label: {
            Label("重置", systemImage: "xmark").font(.caption)
                .foregroundStyle(Theme.nexAgentMuted).padding(.horizontal, 8).frame(minHeight: compactLayout ? 40 : 26)
        }
        .buttonStyle(.plain).accessibilityLabel("清除筛选")
    }

    private func compactHeader() -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                tabBar()
                refreshButton()
            }
            if tab != .quotas {
                HStack(spacing: 8) {
                    rangePicker()
                    if canFilter {
                        Button { filtersOpen.toggle() } label: {
                            HStack(spacing: 4) {
                                Image(systemName: "slider.horizontal.3")
                                Text("筛选")
                                if filterCount > 0 { Text(String(filterCount)).monospacedDigit().bold() }
                            }
                            .font(.subheadline).foregroundStyle(Theme.nexAgentInk).fixedSize()
                            .padding(.horizontal, 9).frame(minHeight: 40)
                            .background(filtersOpen || filterCount > 0 ? Theme.nexAgentAccent.opacity(0.12) : Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 9))
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("筛选")
                        .accessibilityValue("\(filtersOpen ? "已展开" : "已折叠")，已选 \(filterCount) 项")
                    }
                }
                if let date = selectedDate {
                    datePill(date: date)
                }
                if canFilter && filtersOpen {
                    VStack(spacing: 4) {
                        if showDevice { filterRow("设备") { deviceMenu() } }
                        if showAgent { filterRow("Agent") { agentMenu() } }
                        if showModel { filterRow("模型") { modelMenu() } }
                        if filterCount > 0 { resetButton().frame(maxWidth: .infinity, alignment: .trailing) }
                    }
                    .padding(8).background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10))
                }
            }
        }
        .padding(.horizontal, horizontalInset).padding(.bottom, 6)
        .overlay(alignment: .bottom) { Rectangle().fill(Theme.nexAgentBorder).frame(height: 1) }
    }

    private func filterRow<Control: View>(_ label: String, @ViewBuilder control: () -> Control) -> some View {
        HStack(spacing: 8) {
            Text(label).font(.caption).foregroundStyle(Theme.nexAgentMuted)
            Spacer(minLength: 4)
            control()
        }
    }

    private func datePill(date: String) -> some View {
        let canNext = date < shanghaiToday
        return HStack(spacing: 4) {
            Button { selectedDate = shiftYmd(date, by: -1) } label: {
                Image(systemName: "chevron.left")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .frame(width: compactLayout ? 30 : 24, height: compactLayout ? 30 : 24)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("前一天")

            HStack(spacing: 5) {
                Image(systemName: "calendar")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentAccent)
                Text(formatDatePill(date))
                    .font(.caption.weight(.semibold))
                    .monospacedDigit()
                    .foregroundStyle(Theme.nexAgentInk)
                    .lineLimit(1)
            }
            .frame(maxWidth: compactLayout ? .infinity : nil)
            .padding(.horizontal, 4)

            Button { selectedDate = shiftYmd(date, by: 1) } label: {
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentInk)
                    .opacity(canNext ? 1 : 0.35)
                    .frame(width: compactLayout ? 30 : 24, height: compactLayout ? 30 : 24)
            }
            .buttonStyle(.plain)
            .disabled(!canNext)
            .accessibilityLabel("后一天")

            Button { selectedDate = nil } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(Theme.nexAgentMuted)
                    .frame(width: compactLayout ? 30 : 24, height: compactLayout ? 30 : 24)
            }
            .buttonStyle(.plain)
            .accessibilityLabel("退出单日视图")
        }
        .padding(.horizontal, 4)
        .padding(.vertical, 2)
        .background(Theme.nexAgentAccent.opacity(0.11), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.nexAgentAccent.opacity(0.26), lineWidth: 1))
    }

    private func rangePicker() -> some View {
        HStack(spacing: 2) {
            ForEach(StatsRange.allCases) { item in
                let isSel = selectedDate == nil && range == item
                Button {
                    selectedDate = nil
                    range = item
                } label: {
                    Text(item.label)
                        .font(Theme.font(compactLayout ? 13 : 12, weight: isSel ? .semibold : .medium))
                        .foregroundStyle(isSel ? Theme.nexAgentInk : Theme.nexAgentMuted)
                        .lineLimit(1).minimumScaleFactor(0.85)
                        .padding(.horizontal, compactLayout ? 2 : 8)
                        .frame(maxWidth: compactLayout ? .infinity : nil, minHeight: compactLayout ? 36 : nil)
                        .padding(.vertical, compactLayout ? 0 : 5)
                        .background(isSel ? Theme.nexAgentSurface : .clear, in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(isSel ? .isSelected : [])
            }
        }
        .padding(3)
        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 9, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 9, style: .continuous).strokeBorder(Theme.nexAgentBorder))
    }

    private func filterMenuChip(icon: String, label: String, active: Bool) -> some View {
        HStack(spacing: 5) {
            Image(systemName: icon).font(.system(size: 10.5)).foregroundStyle(active ? Theme.nexAgentAccent : Theme.nexAgentMuted)
            Text(label).font(.caption.weight(active ? .semibold : .regular)).lineLimit(1)
            Image(systemName: "chevron.down").font(.system(size: 8.5, weight: .semibold)).foregroundStyle(Theme.nexAgentMuted)
        }
        .foregroundStyle(Theme.nexAgentInk)
        .padding(.horizontal, 9)
        .frame(height: compactLayout ? 40 : 26)
        .background(active ? Theme.nexAgentAccent.opacity(0.10) : Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 7, style: .continuous).strokeBorder(active ? Theme.nexAgentAccent.opacity(0.4) : Theme.nexAgentBorder))
    }

    private func deviceMenu() -> some View {
        let currentLabel = selectedDevice.map { deviceLabel($0) } ?? "全部设备"
        return Menu {
            Button("全部设备") { selectedDevice = nil }
            ForEach(deviceOptions) { dev in
                Button(deviceLabel(dev)) { selectedDevice = dev }
            }
        } label: {
            filterMenuChip(icon: "desktopcomputer", label: currentLabel, active: selectedDevice != nil)
        }
        #if os(macOS)
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        #endif
    }

    private func agentMenu() -> some View {
        Menu {
            Button("全部 Agent") { selectedAgent = "" }
            ForEach(availableAgents, id: \.self) { id in
                Button(id) { selectedAgent = id }
            }
        } label: {
            filterMenuChip(icon: "cpu", label: selectedAgent.isEmpty ? "全部 Agent" : selectedAgent, active: !selectedAgent.isEmpty)
        }
        #if os(macOS)
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        #endif
    }

    private func modelMenu() -> some View {
        Menu {
            Button("全部模型") { selectedModel = "" }
            ForEach(availableModels, id: \.self) { id in
                Button(id) { selectedModel = id }
            }
        } label: {
            filterMenuChip(icon: "cube", label: selectedModel.isEmpty ? "全部模型" : selectedModel, active: !selectedModel.isEmpty)
        }
        #if os(macOS)
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        #endif
    }

    private func refreshButton() -> some View {
        Button { refreshTick += 1 } label: {
            Group {
                if loading {
                    ProgressView().controlSize(.small)
                } else {
                    Image(systemName: "arrow.clockwise").font(.system(size: 12.5))
                }
            }
            .foregroundStyle(Theme.nexAgentMuted)
            .frame(width: compactLayout ? 40 : 28, height: compactLayout ? 40 : 28)
            .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.nexAgentBorder))
        }
        .buttonStyle(.plain)
        .disabled(loading)
        .accessibilityLabel("刷新统计").help("刷新")
    }

    @ViewBuilder private func tabBar() -> some View {
        if compactLayout {
            tabButtons()
        } else {
            ScrollView(.horizontal, showsIndicators: false) {
                tabButtons().padding(.horizontal, horizontalInset)
            }
            .overlay(alignment: .bottom) { Rectangle().fill(Theme.nexAgentBorder).frame(height: 1) }
        }
    }

    private func tabButtons() -> some View {
        HStack(spacing: compactLayout ? 0 : 6) {
            ForEach(StatsTab.allCases, id: \.self) { item in
                let selected = tab == item
                Button { selectTab(item) } label: {
                    Text(compactLayout ? item.shortLabel : item.label)
                    .font(Theme.font(compactLayout ? 14 : 13, weight: selected ? .semibold : .medium)).lineLimit(1)
                    .foregroundStyle(selected ? Theme.nexAgentAccent : Theme.nexAgentMuted)
                    .padding(.horizontal, compactLayout ? 2 : 10)
                    .frame(maxWidth: compactLayout ? .infinity : nil, minHeight: compactLayout ? 44 : 34)
                    .contentShape(Rectangle())
                    .overlay(alignment: .bottom) {
                        Capsule().fill(selected ? Theme.nexAgentAccent : .clear).frame(height: 2).padding(.horizontal, 6)
                    }
                }
                .buttonStyle(.plain).accessibilityLabel(item.label).accessibilityAddTraits(selected ? .isSelected : [])
            }
        }
    }

    // MARK: - Overview Tab

    @ViewBuilder
    private func overviewContent(data: CliStatsOverviewResponse) -> some View {
        if let summary = data.summary {
            metrics(summary: summary, primary: true)
            AgentInsightCardsView(data: data, today: shanghaiToday, compact: compactLayout)
            sectionCard(title: "用量趋势", trailing: {
                Picker("用量趋势", selection: $showStructure) {
                    Text("总用量").tag(false)
                    Text("结构").tag(true)
                }
                .pickerStyle(.segmented).labelsHidden().frame(maxWidth: 150)
            }) {
                if data.trendUnavailable == true {
                    HStack {
                        Text("趋势加载失败").font(.callout).foregroundStyle(Theme.nexAgentMuted)
                        Button("重试") { refreshTick += 1 }.disabled(loading).tint(Theme.nexAgentAccent)
                    }
                    .frame(maxWidth: .infinity, minHeight: 100)
                } else {
                    AgentStatsChart(plot: .usage(data.trendPoints ?? [], structure: showStructure,
                                                 granularity: data.trendGranularity))
                        .id(showStructure)
                }
            }
            metrics(summary: summary, primary: false)
                .padding(14).background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 12))
            shareSection(items: data.agents ?? [], models: false)
            shareSection(items: data.models ?? [], models: true)
            let peak = data.hourlyDistribution?.peakHour.map { String(format: "高峰 %02d:00", $0) }
            sectionCard(title: "24 小时分布", badge: peak) {
                AgentStatsChart(plot: .hourly(data.hourlyDistribution))
            }
            AgentTokenCalendarView(
                days: data.calendar, streak: summary.currentStreakDays, longestStreak: summary.longestStreakDays,
                activeDays: summary.activeDays,
                controlledSelectedDate: selectedDate, onSelectDate: { focusDay($0) }
            )
            if let skills = data.topSkills, !skills.isEmpty {
                sectionCard(title: "Skill 排行", trailing: {
                    Button("全部") { selectTab(.skills) }.buttonStyle(.plain).foregroundStyle(Theme.nexAgentAccent)
                }) {
                    skillRows(items: Array(skills.prefix(4)))
                }
            }
            if let rank = data.ranking?.rank {
                Text("社区排名 #\(rank)").font(.caption).foregroundStyle(Theme.nexAgentMuted)
            }
            deviceSyncSection(sync: data.sync, devices: data.devices)
        } else {
            emptyCard(title: "暂无统计数据", subtitle: nil)
        }
    }

    private struct Metric {
        let label: String
        let value: String
        let detail: String
    }

    private func primaryMetrics(_ s: CliStatsSummary) -> [Metric] {
        let speed = s.outputTps
        let hasMedian = CliStatsMetricDouble.speed(speed.p50) != nil
        var speedParts: [String] = []
        if hasMedian { speedParts.append("中位数") }
        if let mean = CliStatsMetricDouble.speed(speed.mean) {
            let primaryIsMean = !hasMedian && (speed.value == nil || speed.value == mean)
            speedParts.append(primaryIsMean ? "均值" : String(format: "均值 %.1f", mean))
        }
        if let p99 = CliStatsMetricDouble.speed(speed.p99) { speedParts.append(String(format: "P99 %.1f", p99)) }
        if speedParts.isEmpty, let count = speed.knownCount, count > 0 { speedParts.append("采样 \(count) 次") }
        let speedDetail = speedParts.joined(separator: " · ")
        let savings = formatCost(s.estimatedSavings)
        let partial = s.estimatedCosts?.contains { $0.coverage == "partial" } == true
        let costDetail = [partial ? "部分计价" : nil, savings == "—" ? nil : "缓存省 \(savings)"]
            .compactMap { $0 }.joined(separator: " · ")
        return [
            Metric(label: "总 Tokens", value: formatTokens(s.totalTokens),
                   detail: "输入 \(formatTokens(s.inputContextTokens ?? s.inputTokens)) · 输出 \(formatTokens(s.outputTokens))"),
            Metric(label: "估算费用", value: formatCost(s.estimatedCosts, markPartial: false), detail: costDetail),
            Metric(label: "输出速度", value: speed.speedText == "—" ? "—" : "\(speed.speedText) tok/s", detail: speedDetail),
            Metric(label: "缓存命中率", value: s.cacheHitRate.statsRateText,
                   detail: "读 \(formatTokens(s.cacheReadTokens)) · 写 \(formatTokens(s.cacheWriteTokens))")
        ]
    }

    private func secondaryMetrics(_ s: CliStatsSummary) -> [Metric] {
        let generated = s.generatedCodeLines ?? s.codeAddedLines
        let messages = s.messageCount.map { "\($0) 消息" } ?? "\(s.modelRequestCount) 请求"
        let activity = [
            s.userMessageCount.map { "\($0) 条用户消息" },
            s.activeTimeMs > 0 ? "活跃 \(formatDuration(s.activeTimeMs))" : nil
        ].compactMap { $0 }.joined(separator: " · ")
        var items = [
            Metric(label: "会话与消息", value: "\(s.sessionCount) 会话 · \(messages)", detail: activity),
            Metric(label: "代码变更", value: "+\(formatTokens(s.codeAddedLines)) / −\(formatTokens(s.codeRemovedLines)) 行",
                   detail: "修改文件 \(s.codeFileTouchCount) 次")
        ]
        if generated > 0, s.tokensPerCodeLine?.value != nil {
            items.append(Metric(label: "单行代码 Token", value: formatDecimal(s.tokensPerCodeLine), detail: "总 Token ÷ \(generated) 行"))
        }
        items.append(Metric(label: "工具与 Skill", value: "工具 \(s.toolCallCount) 次", detail: "Skill \(s.skillUseCount) 次"))
        return items
    }

    @ViewBuilder
    private func metrics(summary: CliStatsSummary, primary: Bool) -> some View {
        let items = primary ? primaryMetrics(summary) : secondaryMetrics(summary)
        if typeSize.isAccessibilitySize {
            metricGrid(items: items, columns: 1, primary: primary)
        } else {
            ViewThatFits(in: .horizontal) {
                metricGrid(items: items, columns: 4, primary: primary).frame(minWidth: 690)
                metricGrid(items: items, columns: 2, primary: primary)
            }
        }
    }

    private func metricGrid(items: [Metric], columns: Int, primary: Bool) -> some View {
        let column = GridItem(.flexible(minimum: 0), spacing: 8, alignment: .topLeading)
        return LazyVGrid(columns: Array(repeating: column, count: columns), spacing: 10) {
            ForEach(items, id: \.label) { item in
                VStack(alignment: .leading, spacing: 5) {
                    Text(item.label).font(.footnote.weight(.medium)).foregroundStyle(Theme.nexAgentMuted)
                    Text(item.value).font(primary ? .title3.weight(.semibold) : .subheadline.weight(.medium))
                        .foregroundStyle(Theme.nexAgentInk).lineLimit(2).minimumScaleFactor(0.75)
                    if !item.detail.isEmpty {
                        Text(item.detail).font(.caption).foregroundStyle(Theme.nexAgentMuted).fixedSize(horizontal: false, vertical: true)
                    }
                }
                .monospacedDigit().accessibilityElement(children: .combine)
                .padding(primary ? 12 : 0)
                .frame(maxWidth: .infinity, minHeight: primary ? 94 : nil, alignment: .topLeading)
                .background(primary ? Theme.nexAgentSurface : .clear, in: RoundedRectangle(cornerRadius: 12))
            }
        }
    }

    private func shareSection(items: [CliStatsBreakdownItem], models: Bool) -> some View {
        let rows = items.filter { $0.totalTokens > 0 }.sorted { $0.totalTokens > $1.totalTokens }
        let total = max(1.0, rows.reduce(0.0) { $0 + Double($1.totalTokens) })
        return sectionCard(title: models ? "模型占比" : "Agent 构成") {
            if rows.isEmpty {
                Text("暂无数据").font(.caption).foregroundStyle(Theme.nexAgentMuted)
            } else {
                ForEach(rows) { row in
                    let selected = (models ? selectedModel : selectedAgent) == row.key
                    let share = Double(row.totalTokens) / total
                    Button {
                        if models { selectedModel = selected ? "" : row.key }
                        else { selectedAgent = selected ? "" : row.key }
                        scrollTick += 1
                    } label: {
                        VStack(alignment: .leading, spacing: 6) {
                            HStack(spacing: 6) {
                                if selected { Image(systemName: "checkmark").foregroundStyle(Theme.nexAgentAccent) }
                                Text(models || row.name.isEmpty ? row.key : row.name)
                                    .font(.subheadline).foregroundStyle(Theme.nexAgentInk).lineLimit(2).truncationMode(.middle)
                                Spacer(minLength: 0)
                                Text("\(formatTokens(row.totalTokens)) · \(formatShare(share))")
                                    .font(.caption).monospacedDigit().foregroundStyle(Theme.nexAgentMuted).fixedSize()
                            }
                            GeometryReader { geo in
                                Capsule().fill(Theme.nexAgentAccent).frame(width: geo.size.width * CGFloat(share))
                            }
                            .frame(height: 4).background(Theme.nexAgentInset, in: Capsule())
                        }
                        .frame(minHeight: 36).contentShape(Rectangle())
                    }
                    .buttonStyle(.plain).help(row.key).accessibilityAddTraits(selected ? .isSelected : [])
                }
            }
        }
    }

    private static func collectorErrorLabel(_ code: String?) -> String? {
        switch code {
        case "lock_held": return "采集锁被旧版 TokenDance 占用"
        case "register_conflict": return "设备注册冲突（账号不匹配）"
        case "register_unauthorized": return "采集凭据已过期，正在重试"
        case "bootstrap_failed": return "统计通道引导失败"
        case "crashed": return "采集进程异常退出"
        default: return nil
        }
    }

    private func deviceSyncSection(sync: CliStatsSyncInfo?, devices: [CliStatsDeviceOption]) -> some View {
        let hasActiveDeviceError = devices.contains { $0.online != false && Self.collectorErrorLabel($0.collectorError) != nil }
        let baseStatus = sync?.status ?? (sync?.lastCommittedAt != nil ? "healthy" : "unknown")
        let status = hasActiveDeviceError ? "warning" : baseStatus
        let statusText = status == "healthy" ? "同步正常" : status == "warning" ? "同步告警" : "等待同步"
        let statusColor = status == "warning" ? Theme.nexAgentWarn : Theme.nexAgentMuted
        let onlineCount = devices.filter { $0.online == true }.count

        return sectionCard(title: "设备与同步", trailing: {
            Text(statusText)
                .font(.caption.weight(.medium))
                .foregroundStyle(statusColor)
                .padding(.horizontal, 9).padding(.vertical, 3)
                .background(statusColor.opacity(0.14), in: Capsule())
        }) {
            VStack(alignment: .leading, spacing: 10) {
                HStack(spacing: 8) {
                    syncFactBox(label: "最近提交", value: relativeTime(sync?.lastCommittedAt))
                    syncFactBox(label: "待同步记录", value: sync?.pendingLocalCount.map { "\($0)" } ?? "—")
                    syncFactBox(label: "已连接设备", value: onlineCount > 0 ? "\(devices.count) (\(onlineCount) 在线)" : "\(devices.count)")
                }
                if !devices.isEmpty {
                    VStack(spacing: 6) {
                        ForEach(devices.prefix(5)) { dev in
                            let owner = dev.collectorOwner == "nexbot" ? "NexBot 内置采集" : dev.collectorOwner == "tokendance" ? "TokenDance 桌面端" : nil
                            let meta = [dev.osType.isEmpty ? nil : dev.osType, dev.architecture, dev.collectorVersion.map { "v\($0)" }, owner].compactMap { $0 }.joined(separator: " · ")
                            let errorText = Self.collectorErrorLabel(dev.collectorError)
                            let ok = dev.online != false && dev.installationStatus != "disabled" && dev.installationStatus != "revoked" && errorText == nil
                            HStack(spacing: 9) {
                                Image(systemName: "desktopcomputer")
                                    .font(.system(size: 13))
                                    .foregroundStyle(Theme.nexAgentMuted)
                                VStack(alignment: .leading, spacing: 1) {
                                    Text(dev.deviceName?.isEmpty == false ? dev.deviceName! : "\(dev.osType) (\(dev.installationId.prefix(6)))")
                                        .font(.footnote.weight(.semibold))
                                        .foregroundStyle(Theme.nexAgentInk)
                                        .lineLimit(1)
                                    if let errorText {
                                        Text(errorText)
                                            .font(.caption)
                                            .foregroundStyle(Theme.nexAgentWarn)
                                            .lineLimit(1)
                                            .help(meta.isEmpty ? errorText : "\(errorText) · \(meta)")
                                    } else {
                                        Text(meta.isEmpty ? "采集设备" : meta)
                                            .font(.caption)
                                            .foregroundStyle(Theme.nexAgentMuted)
                                            .lineLimit(1)
                                    }
                                }
                                Spacer()
                                Text(relativeTime(dev.lastSeenAt))
                                    .font(.caption).monospacedDigit()
                                    .foregroundStyle(Theme.nexAgentMuted)
                                Circle()
                                    .fill(ok ? Theme.nexAgentAccent : Theme.nexAgentWarn)
                                    .frame(width: 7, height: 7)
                            }
                            .padding(.horizontal, 10).padding(.vertical, 7)
                            .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        }
                    }
                }
            }
        }
    }

    private func syncFactBox(label: String, value: String) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(label).font(.caption).foregroundStyle(Theme.nexAgentMuted)
            Text(value)
                .font(.footnote.weight(.semibold)).monospacedDigit()
                .foregroundStyle(Theme.nexAgentInk)
                .lineLimit(1)
                .minimumScaleFactor(0.8)
        }
        .padding(.horizontal, 10).padding(.vertical, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }

    // MARK: - Models

    @ViewBuilder
    private func modelsContent(data: CliStatsModelsResponse, breakdown: AgentStatsPlot) -> some View {
        sectionCard(title: "趋势分析") {
            Picker("趋势分析", selection: $trendView) {
                ForEach(TrendView.allCases) { mode in Text(mode.label).tag(mode) }
            }
            .pickerStyle(.segmented).labelsHidden()
            let plot = switch trendView {
            case .byModel, .byHarness: breakdown
            case .tps, .cache: AgentStatsPlot.efficiency(data.trendPoints, cache: trendView == .cache)
            }
            AgentStatsChart(plot: plot).id(trendView)
        }
        shareSection(items: data.models, models: true)
        efficiencySection(items: data.models, models: true)
        efficiencySection(items: data.agents, models: false)
    }

    private func efficiencySection(items: [CliStatsBreakdownItem], models: Bool) -> some View {
        sectionCard(title: models ? "模型效率明细" : "Agent 分布") {
            if items.isEmpty {
                Text("暂无数据").font(.caption).foregroundStyle(Theme.nexAgentMuted)
            } else {
                ForEach(items) { item in
                    let cost = formatCost(item.estimatedCosts)
                    let speed = item.outputTps.speedDetails
                    let details = ["\(formatTokens(item.totalTokens)) Tokens", formatShare(item.share), "\(item.requestCount) 次", cost == "—" ? nil : cost]
                        .compactMap { $0 }.joined(separator: " · ")
                    VStack(alignment: .leading, spacing: 5) {
                        HStack(spacing: 6) {
                            if !models { harnessBadge(harnessId: item.key) }
                            Text(models || item.name.isEmpty ? item.key : item.name)
                                .font(.subheadline.weight(.medium)).foregroundStyle(Theme.nexAgentInk)
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        Text(details)
                        Text("TPS \(speed.isEmpty ? item.outputTps.speedText : speed) · 缓存 \(item.cacheHitRate.statsRateText)")
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .font(.caption).monospacedDigit().foregroundStyle(Theme.nexAgentMuted)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
    }

    // MARK: - Quotas Tab

    @ViewBuilder
    private func quotasContent(data: CliStatsQuotasResponse) -> some View {
        let groups = data.harnesses
        if groups.isEmpty {
            emptyCard(title: "暂无账号额度", subtitle: nil)
        } else {
            ForEach(groups) { group in
                sectionCard(title: group.title, trailing: { harnessBadge(harnessId: group.id) }) {
                    if group.accounts.isEmpty {
                        Text(agentQuotaStatusLabel(group.unreadStatus ?? "unavailable")).font(.caption).foregroundStyle(Theme.nexAgentMuted)
                    } else {
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 260), spacing: 10, alignment: .top)], spacing: 10) {
                            ForEach(group.accounts) { account in quotaAccountCard(account: account) }
                        }
                    }
                }
            }
        }
    }

    private func quotaAccountCard(account: CliStatsQuotaAccount) -> some View {
        let agent = account.agent
        let status = agent.displayStatus(at: Date())
        let fresh = status == "ready" || status == "ok"
        let showProvider = agent.harnessId == "antigravity" || Set(agent.windows.compactMap(\.provider)).count > 1
        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                if let id = agent.accountId, !id.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                    QuotaAliasButton(accountID: id)
                } else {
                    Text("待识别账号").font(.subheadline.weight(.semibold)).foregroundStyle(Theme.nexAgentInk)
                }
                Spacer(minLength: 0)
                VStack(alignment: .trailing, spacing: 2) {
                    HStack(spacing: 5) {
                        Circle().fill(fresh ? Theme.nexAgentAccent : Theme.nexAgentMuted).frame(width: 6, height: 6)
                        Text(agentQuotaStatusLabel(status))
                    }
                    if let plan = agent.plan, !plan.isEmpty { Text(plan).multilineTextAlignment(.trailing) }
                }
                .font(.caption).foregroundStyle(Theme.nexAgentMuted)
            }
            ForEach(agent.windows) { win in
                quotaWindowRow(window: win, showProvider: showProvider, fresh: fresh)
            }
            let stamp = agent.sampledAt.flatMap { formatQuotaTime($0.timeIntervalSince1970) }
            let sources = account.sources.map(\.name).joined(separator: "、")
            let metadata = [stamp.map { "采样于 \($0)" }, sources.isEmpty ? nil : "来源 \(sources)"]
                .compactMap { $0 }.joined(separator: " · ")
            if !metadata.isEmpty { Text(metadata).font(.caption).monospacedDigit().foregroundStyle(Theme.nexAgentMuted) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.top, 6)
        .overlay(alignment: .top) { Divider() }
    }

    private func quotaWindowRow(window: CliStatsQuotaWindow, showProvider: Bool, fresh: Bool) -> some View {
        let used = max(0, min(100, window.usedPercent))
        let remaining = 100 - used
        let exhausted = fresh && used == 100
        let percent = remaining > 0 && remaining < 0.01 ? "<0.01" : remaining.formatted(.number.precision(.fractionLength(0...2)))
        let remainingText = exhausted ? "已用尽 · 剩余 0%" : "剩余 \(percent)%"
        let provider = showProvider ? window.provider.flatMap { $0 == "Google" || $0.isEmpty ? nil : " · " + $0 } ?? "" : ""
        let label = quotaWindowLabel(window.label, minutes: window.windowMinutes) + provider
        let color = !fresh ? Theme.nexAgentMuted : exhausted ? Theme.nexAgentDanger : used >= 80 ? Theme.nexAgentWarn : Theme.nexAgentAccent
        let paceText: String? = switch window.cyclePace {
        case "ahead": "用量快于时间进度"
        case "behind": "用量慢于时间进度"
        default: nil
        }

        return VStack(alignment: .leading, spacing: 5) {
            HStack(alignment: .firstTextBaseline, spacing: 8) {
                Text(label).font(.footnote).foregroundStyle(Theme.nexAgentInk)
                Spacer(minLength: 0)
                HStack(alignment: .firstTextBaseline, spacing: 4) {
                    Text("剩余").font(.caption).foregroundStyle(Theme.nexAgentMuted)
                    Text("\(percent)%").font(.subheadline.weight(.semibold)).monospacedDigit()
                        .foregroundStyle(!fresh ? Theme.nexAgentMuted : used >= 80 ? color : Theme.nexAgentInk)
                }
                .layoutPriority(1)
            }
            .accessibilityElement(children: .combine)
            GeometryReader { proxy in
                ZStack(alignment: .leading) {
                    Capsule().fill(color.opacity(0.12)).background(Theme.nexAgentSurface, in: Capsule())
                    Capsule().fill(color).frame(width: (remaining / 100.0) * proxy.size.width)
                }
            }
            .frame(height: 7)
            .help("\(label) · \(remainingText)")
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                if exhausted { Text("已用尽").fontWeight(.semibold).foregroundStyle(Theme.nexAgentDanger) }
                else if fresh, let paceText { Text(paceText) }
                if let reset = formatQuotaTime(window.resetsAt) {
                    Spacer(minLength: 0)
                    Text("\(reset) 重置").monospacedDigit().multilineTextAlignment(.trailing)
                }
            }
            .font(.caption).foregroundStyle(Theme.nexAgentMuted)
        }
    }

    // MARK: - Skills Tab

    @ViewBuilder
    private func skillsContent(data: CliStatsSkillsResponse) -> some View {
        if data.items.isEmpty {
            emptyCard(title: "暂无 Skill 调用记录", subtitle: nil)
        } else {
            sectionCard(title: "Skill 使用排行") { skillRows(items: data.items) }
        }
    }

    private func skillRows(items: [CliStatsSkillItem]) -> some View {
        let peak = max(1, items.map(\.useCount).max() ?? 1)
        return LazyVStack(alignment: .leading, spacing: 12) {
            ForEach(items) { item in
                let details = skillDetails(item)
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 8) {
                        Text(item.name).font(.subheadline.weight(.medium)).foregroundStyle(Theme.nexAgentInk)
                            .lineLimit(1).truncationMode(.middle).help(item.name)
                        Spacer(minLength: 0)
                        Text("\(item.useCount) 次").font(.subheadline).foregroundStyle(Theme.nexAgentInk).fixedSize()
                    }
                    HStack(spacing: 8) {
                        GeometryReader { geo in
                            Capsule().fill(Theme.nexAgentAccent).frame(width: geo.size.width * CGFloat(item.useCount) / CGFloat(peak))
                        }
                        .frame(minWidth: 28, maxWidth: 110, minHeight: 4, maxHeight: 4).background(Theme.nexAgentInset, in: Capsule())
                        if !details.isEmpty {
                            Text(details).font(.caption).foregroundStyle(Theme.nexAgentMuted).layoutPriority(1)
                        }
                    }
                }
                .monospacedDigit().accessibilityElement(children: .combine)
            }
        }
    }

    private func skillDetails(_ item: CliStatsSkillItem) -> String {
        var parts: [String] = []
        if let days = item.activeDays { parts.append("使用 \(days) 天") }
        if item.successRate.statsPercent != nil { parts.append("成功 \(item.successRate.statsRateText)") }
        if let ms = item.avgDurationMs.value, let duration = Int(exactly: ms.rounded()) { parts.append(formatDuration(duration)) }
        if let delta = item.previousDeltaPct, delta != 0 { parts.append(String(format: "%+.0f%%", delta)) }
        return parts.joined(separator: " · ")
    }

    // MARK: - Shared views and formatting

    private func sectionCard<Content: View>(
        title: String,
        badge: String? = nil,
        @ViewBuilder content: () -> Content
    ) -> some View {
        sectionCard(title: title, trailing: {
            if let badge { badgePill(text: badge) }
        }, content: content)
    }

    private func sectionCard<Trailing: View, Content: View>(
        title: String,
        @ViewBuilder trailing: () -> Trailing,
        @ViewBuilder content: () -> Content
    ) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack {
                Text(title).font(.subheadline.weight(.semibold)).foregroundStyle(Theme.nexAgentInk)
                Spacer()
                trailing()
            }
            content()
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .cardSurface(RoundedRectangle(cornerRadius: 16, style: .continuous), fill: Theme.nexAgentSurface)
    }

    private func badgePill(text: String) -> some View {
        Text(text)
            .font(.caption)
            .monospacedDigit()
            .foregroundStyle(Theme.nexAgentMuted)
            .padding(.horizontal, 8)
            .padding(.vertical, 3)
            .background(Theme.nexAgentInset, in: Capsule())
            .overlay(Capsule().strokeBorder(Theme.nexAgentBorder))
    }

    private func emptyCard(title: String, subtitle: String?) -> some View {
        VStack(spacing: 8) {
            Text(title).font(.subheadline.weight(.semibold)).foregroundStyle(Theme.nexAgentInk)
            if let subtitle {
                Text(subtitle).font(Theme.font(12)).foregroundStyle(Theme.nexAgentMuted)
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 44)
        .background(Theme.nexAgentSurface, in: RoundedRectangle(cornerRadius: 15, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).strokeBorder(Theme.nexAgentBorder, style: StrokeStyle(lineWidth: 1, dash: [4, 4])))
    }

    private func errorCard(message: String) -> some View {
        VStack(spacing: 10) {
            Text(message).font(Theme.font(13.5, weight: .medium)).foregroundStyle(Theme.nexAgentDanger)
            Button("重试") { refreshTick += 1 }
                .font(Theme.font(12.5, weight: .semibold))
                .padding(.horizontal, 14).padding(.vertical, 6)
                .background(Theme.nexAgentInset, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .buttonStyle(.plain)
                .foregroundStyle(Theme.nexAgentInk)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 38)
        .cardSurface(RoundedRectangle(cornerRadius: 16, style: .continuous), fill: Theme.nexAgentSurface)
    }

    @ViewBuilder
    private func harnessBadge(harnessId: String) -> some View {
        let lower = harnessId.lowercased()
        if lower == "claude" || lower == "claude-code" {
            AgentEngineIcon(engine: .claude, tone: .idle, size: 18)
        } else if lower == "codex" {
            AgentEngineIcon(engine: .codex, tone: .idle, size: 18)
        } else if lower == "agy" || lower == "antigravity" {
            AgentEngineIcon(engine: .agy, tone: .idle, size: 18)
        } else if lower == "pi" || lower == "pi-coding-agent" {
            AgentEngineIcon(engine: .pi, tone: .idle, size: 18)
        } else if lower == "zcode" {
            AgentEngineIcon(engine: .zcode, tone: .idle, size: 18)
        } else {
            Text(String(harnessId.prefix(1)).uppercased())
                .font(Theme.font(10, weight: .semibold))
                .foregroundStyle(Theme.nexAgentAccent)
                .frame(width: 18, height: 18)
                .background(Theme.nexAgentAccent.opacity(0.14), in: RoundedRectangle(cornerRadius: 5, style: .continuous))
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

    private func formatDecimal(_ m: CliStatsMetricDouble?) -> String {
        guard let v = m?.value, v.isFinite else { return "—" }
        return String(format: v >= 100 ? "%.0f" : "%.1f", v)
    }

    private func formatShare(_ share: Double) -> String {
        guard share.isFinite, share > 0 else { return "0%" }
        let pct = share <= 1 ? share * 100 : share
        return pct < 0.1 ? "<0.1%" : String(format: "%.1f%%", pct)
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

    private func formatCost(_ costs: [CliStatsEstimatedCost]?, markPartial: Bool = true) -> String {
        guard let costs, !costs.isEmpty else { return "—" }
        let parts = costs.compactMap { c -> String? in
            guard let v = Double(c.amount), v.isFinite else { return nil }
            let sym = c.currency == "USD" ? "$" : c.currency == "CNY" ? "¥" : "\(c.currency) "
            return String(format: "%@%.\(v >= 100 ? 0 : 2)f", sym, v)
        }
        guard !parts.isEmpty else { return "—" }
        let partial = markPartial && costs.contains { $0.coverage == "partial" }
        return parts.joined(separator: " + ") + (partial ? " · 部分计价" : "")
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

    private func quotaWindowLabel(_ label: String, minutes: Int) -> String {
        let lower = label.lowercased()
        if lower == "five_hour" || lower == "5h" || minutes == 300 { return "5 小时窗口" }
        if lower == "weekly" || lower == "7d" || minutes == 10080 { return "每周窗口" }
        if lower == "daily" || lower == "24h" || minutes == 1440 { return "每日窗口" }
        return label.isEmpty ? "\(minutes)m" : label
    }
}

/// accountId is the owner-scoped identifier supplied by Core. Aliases never enter a request.
private struct QuotaAliasButton: View {
    let shortID: String
    @AppStorage private var alias: String
    @State private var editing = false
    @State private var draft = ""

    init(accountID: String) {
        self.shortID = String(accountID.prefix(8)).uppercased()
        _alias = AppStorage(wrappedValue: "", "stats.quota.alias.\(accountID)")
    }

    var body: some View {
        Button {
            draft = alias
            editing = true
        } label: {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(alias.isEmpty ? "账号 \(shortID)" : alias)
                        .font(.subheadline.weight(.semibold)).lineLimit(1).foregroundStyle(Theme.nexAgentInk)
                    Image(systemName: "pencil").font(.caption).foregroundStyle(Theme.nexAgentMuted).accessibilityHidden(true)
                }
                if !alias.isEmpty { Text(shortID).font(.caption).monospacedDigit().foregroundStyle(Theme.nexAgentMuted) }
            }
            .frame(minHeight: 44).contentShape(Rectangle())
        }
        .buttonStyle(.plain).help("本机账号备注").accessibilityHint("编辑本机账号备注")
        .alert("本机账号备注", isPresented: $editing) {
            TextField("备注", text: $draft)
            Button("取消", role: .cancel) {}
            Button("保存") { alias = String(draft.trimmingCharacters(in: .whitespacesAndNewlines).prefix(32)) }
        } message: {
            Text(shortID)
        }
    }
}
