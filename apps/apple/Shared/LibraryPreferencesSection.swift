import SwiftUI
import NexClientKit
#if os(macOS)
import AppKit
import UserNotifications
#endif

/// Knowledge library preferences and proactive reminders in Settings → 模型 → 记忆与压缩
/// (ported from `src/personal/LibraryPreferences.tsx` & `src/personal/KnowledgeReminders.tsx`):
/// The shelf and reminder messages share the same review sheet and follow the app appearance.
/// Reading font size and width live in `@AppStorage`; background chapter composing and proactive
/// reminders are Core options and never persisted locally.
struct LibraryPreferencesSection: View {
    let workspace: WorkspaceStore
    var active = true

    @AppStorage("nexbot.library.font") private var font = 16
    @AppStorage("nexbot.library.wide") private var wide = false
    @State private var shelfState: ShelfState = .loading
    @State private var saving = false
    @State private var error = ""
    @State private var generation = 0

    private enum ShelfState: Equatable {
        case loading
        case unavailable
        case loaded(enabled: Bool, composeEnabled: Bool)
    }

    private var scope: String {
        "\(active)|\(ObjectIdentifier(workspace))|\(workspace.connection == .connected)|\(workspace.workspaceGeneration)|\(workspace.currentSessionID ?? "")|\(workspace.state?.sync.coreId ?? "")|\(workspace.state?.sync.bootId ?? "")|\(workspace.state?.sync.privacyEpoch ?? 0)"
    }

    private var fontSelection: Binding<Int> {
        Binding(
            get: { [15, 16, 18].contains(font) ? font : 16 },
            set: { font = $0 }
        )
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            VStack(alignment: .leading, spacing: 16) {
                Text("知识库").font(.subheadline.weight(.semibold))
                HStack(spacing: 12) {
                    Text("正文字号").font(.subheadline)
                    Spacer(minLength: 12)
                    Picker("正文字号", selection: fontSelection) {
                        Text("小").tag(15)
                        Text("标准").tag(16)
                        Text("大").tag(18)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .frame(maxWidth: 180)
                }
                Divider()
                HStack(spacing: 12) {
                    Text("正文宽度").font(.subheadline)
                    Spacer(minLength: 12)
                    Picker("正文宽度", selection: $wide) {
                        Text("标准").tag(false)
                        Text("宽版").tag(true)
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .frame(maxWidth: 140)
                }
                if shelfState != .unavailable {
                    Divider()
                    let loaded: (enabled: Bool, composeEnabled: Bool)? = {
                        if case .loaded(let enabled, let composeEnabled) = shelfState {
                            return (enabled, composeEnabled)
                        }
                        return nil
                    }()
                    Toggle(isOn: Binding(
                        get: { loaded?.composeEnabled ?? false },
                        set: { saveComposition($0) }
                    )) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("后台整理章节").font(.subheadline.weight(.semibold))
                            Text("会额外调用记忆模型。").font(.caption).foregroundStyle(Theme.muted)
                        }
                    }
                    .toggleStyle(.switch)
                    .tint(Theme.brand)
                    .disabled(loaded == nil || saving || (loaded?.enabled == false && loaded?.composeEnabled == false))
                }
                if !error.isEmpty {
                    Text(error).font(.caption).foregroundStyle(Theme.danger).textSelection(.enabled)
                }
            }
            KnowledgeRemindersSection(workspace: workspace, active: active)
        }
        .task(id: scope) {
            generation += 1
            shelfState = .loading
            saving = false
            error = ""
            guard active, workspace.connection == .connected else { return }
            let mine = generation
            do {
                let shelf = try await workspace.memoryShelf()
                guard !Task.isCancelled, generation == mine else { return }
                shelfState = .loaded(enabled: shelf.enabled, composeEnabled: shelf.composeEnabled)
            } catch {
                guard !Task.isCancelled, generation == mine else { return }
                shelfState = .unavailable
            }
        }
        .onDisappear {
            generation += 1
            shelfState = .loading
            saving = false
            error = ""
        }
    }

    private func saveComposition(_ composeEnabled: Bool) {
        guard active, workspace.connection == .connected, !saving, case .loaded(let enabled, _) = shelfState else { return }
        let mine = generation
        saving = true
        error = ""
        Task {
            defer { if generation == mine { saving = false } }
            do {
                try await workspace.setLibraryComposition(enabled: composeEnabled)
                guard !Task.isCancelled, generation == mine else { return }
                shelfState = .loaded(enabled: enabled, composeEnabled: composeEnabled)
            } catch {
                guard !Task.isCancelled, generation == mine else { return }
                let msg = CoreError.wrap(error).message
                self.error = msg.isEmpty ? "设置保存失败" : msg
            }
        }
    }
}

/// Proactive reminders settings and pending review items.
/// Hidden on older Core servers (404/405/501); loaded only while settings are active and cleared on scope change or disappear.
struct KnowledgeRemindersSection: View {
    let workspace: WorkspaceStore
    let active: Bool
    var showTopDivider = true

    @State private var loadState: LoadState = .loading
    @State private var busy = false
    @State private var error = ""
    @State private var generation = 0
    @State private var requestTask: Task<Void, Never>?
    @State private var focusDraft = ""
    @State private var mutedDraft = ""
    @State private var focusDirty = false
    @State private var mutedDirty = false
    @State private var showMoreSettings = false
    @State private var showAllItems = false
    @State private var expandedEvidenceKeys: Set<String> = []

    private static let dayOptions = [3, 7, 14]
    private static let hourOptions = Array(8...20)
    private static let defaultVisibleItemLimit = 3
    private static let maxKeywordCount = 12
    private static let maxKeywordPayloadLength = 2048

    private enum LoadState: Equatable {
        case loading
        case unsupported
        case failed
        case loaded(KnowledgeRemindersView)
    }

    private struct KeywordValidation: Equatable {
        let count: Int
        let error: String?
    }

    private struct ItemBadge: Equatable {
        enum Tone: Equatable {
            case connection
            case stale
            case conflict
            case sent
            case eligible
            case muted
        }
        let text: String
        let tone: Tone
    }

    private var scope: String {
        "\(active)|\(ObjectIdentifier(workspace))|\(workspace.connection == .connected)|\(workspace.workspaceGeneration)|\(workspace.currentSessionID ?? "")|\(workspace.state?.sync.coreId ?? "")|\(workspace.state?.sync.bootId ?? "")|\(workspace.state?.sync.privacyEpoch ?? 0)"
    }

    private static var localTimeZone: String? {
        let id = TimeZone.current.identifier.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !id.isEmpty, id.count <= 100, TimeZone(identifier: id) != nil else { return nil }
        return id
    }

    private static func hourText(_ hour: Int) -> String {
        let clamped = min(20, max(8, hour))
        return clamped < 10 ? "0\(clamped):00" : "\(clamped):00"
    }

    private static func hourWindowLabel(_ hour: Int) -> String {
        let clamped = min(20, max(8, hour))
        let start = hourText(clamped)
        let next = clamped + 1
        let end = next < 10 ? "0\(next):00" : "\(next):00"
        return "\(start)–\(end)"
    }

    private static func enabledSummary(for view: KnowledgeRemindersView) -> String {
        if view.bots.isEmpty {
            return "暂无可用助手"
        }
        let botName: String
        if let bot = view.bots.first(where: { $0.id == view.botId }) {
            let trimmed = bot.name.trimmingCharacters(in: .whitespacesAndNewlines)
            botName = trimmed.isEmpty ? "当前助手" : trimmed
        } else {
            botName = "未选助手"
        }
        let mode = view.supportsPreferences ? "只提醒重点" : "每天最多 1 条"
        return "\(botName) · 每天 \(hourText(view.hour)) 检查 · \(mode)"
    }

    private static func isUnsupported(_ error: CoreError) -> Bool {
        error.kind == .http && [404, 405, 501].contains(error.status ?? 0)
    }

    private static func errorText(_ error: CoreError, fallback: String) -> String {
        let trimmed = error.message.trimmingCharacters(in: .whitespacesAndNewlines)
        if error.status == 409 {
            return (trimmed.isEmpty || trimmed == CoreError.statusText(409)) ? "提醒已变化，请刷新后重试" : trimmed
        }
        return trimmed.isEmpty ? fallback : trimmed
    }

    private static func isLetterOrNumber(_ scalar: Unicode.Scalar) -> Bool {
        switch scalar.properties.generalCategory {
        case .uppercaseLetter, .lowercaseLetter, .titlecaseLetter, .modifierLetter, .otherLetter,
             .decimalNumber, .letterNumber, .otherNumber:
            true
        default:
            false
        }
    }

    private static func validateKeywords(_ value: String, label: String) -> KeywordValidation {
        if value.utf16.count > maxKeywordPayloadLength {
            return KeywordValidation(count: 0, error: "\(label)内容过长")
        }
        let separators = CharacterSet(charactersIn: ",，、;；\r\n")
        var unique: Set<String> = []
        var firstTermError: String?
        for raw in value.components(separatedBy: separators) {
            let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !trimmed.isEmpty else { continue }
            let normalized = trimmed
                .precomposedStringWithCompatibilityMapping
                .lowercased()
                .split(whereSeparator: \.isWhitespace)
                .joined(separator: " ")
            unique.insert(normalized)
            if firstTermError == nil {
                let length = normalized.unicodeScalars.count
                let validChars = normalized.unicodeScalars.contains(where: Self.isLetterOrNumber)
                if length < 2 || length > 40 || !validChars {
                    firstTermError = "\(label)每个词需含文字或数字，长度 2–40 字符"
                }
            }
        }
        if let firstTermError {
            return KeywordValidation(count: unique.count, error: firstTermError)
        }
        if unique.count > maxKeywordCount {
            return KeywordValidation(count: unique.count, error: "\(label)最多 \(maxKeywordCount) 个（当前 \(unique.count) 个）")
        }
        return KeywordValidation(count: unique.count, error: nil)
    }

    private static func formatSourceDate(_ updatedAtMs: Double) -> String? {
        guard updatedAtMs.isFinite, updatedAtMs > 0 else { return nil }
        return Date(timeIntervalSince1970: updatedAtMs / 1000)
            .formatted(date: .numeric, time: .omitted)
    }

    private static func itemBadges(for item: KnowledgeReminderItem) -> [ItemBadge] {
        var badges: [ItemBadge] = []
        if let insight = item.insight {
            switch insight.kind {
            case .connection:
                badges.append(ItemBadge(text: "相关资料", tone: .connection))
            case .stale:
                badges.append(ItemBadge(text: "久未更新", tone: .stale))
            case .conflict:
                badges.append(ItemBadge(text: "信息不一致", tone: .conflict))
            }
        }
        if item.notified {
            badges.append(ItemBadge(text: "已提醒", tone: .sent))
        }
        if item.muted {
            badges.append(ItemBadge(text: "已静音 · 仅回顾", tone: .muted))
        } else if item.insight?.isAudit == true {
            badges.append(ItemBadge(text: "仅回顾", tone: .muted))
        } else if let high = item.high {
            if high {
                if !item.notified {
                    badges.append(ItemBadge(text: "可推送", tone: .eligible))
                }
            } else {
                badges.append(ItemBadge(text: "仅回顾", tone: .muted))
            }
        }
        return badges
    }

    var body: some View {
        Group {
            switch loadState {
            case .loading:
                if !showTopDivider {
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text("正在加载主动提醒…")
                            .font(.caption)
                            .foregroundStyle(Theme.muted)
                    }
                    .padding(.vertical, 8)
                }
            case .unsupported:
                if !showTopDivider {
                    Text("当前无法查看主动提醒。")
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .padding(.vertical, 8)
                }
            case .failed:
                VStack(alignment: .leading, spacing: 12) {
                    if showTopDivider { Divider() }
                    errorRow
                }
                .padding(.top, showTopDivider ? 16 : 0)
            case .loaded(let view):
                loadedContent(view)
                    .padding(.top, showTopDivider ? 16 : 0)
            }
        }
        .task(id: scope) {
            resetState()
            guard active, workspace.connection == .connected else { return }
            let mine = generation
            await fetchInitial(mine: mine)
        }
        .onChange(of: workspace.bots.map(\.id)) { _, _ in
            guard active, workspace.connection == .connected, !busy,
                  loadState != .unsupported, loadState != .loading else { return }
            reload()
        }
        .onDisappear {
            resetState()
        }
    }

    @ViewBuilder
    private func loadedContent(_ view: KnowledgeRemindersView) -> some View {
        let validBot = view.bots.contains { $0.id == view.botId }
        let showMissingBotOutside = !view.bots.isEmpty && !validBot
        let showMultiBotOutside = !view.bots.isEmpty && validBot && !view.enabled && view.bots.count > 1
        let showBotOutside = showMissingBotOutside || showMultiBotOutside
        let toggleSubtitle = view.enabled
            ? Self.enabledSummary(for: view)
            : (view.supportsPreferences
                ? "只提醒重要待办、待验收结果和收藏更新。"
                : "每天最多 1 条，汇总待办与收藏更新。")

        VStack(alignment: .leading, spacing: 14) {
            if showTopDivider { Divider() }

            Toggle(isOn: Binding(
                get: { view.enabled },
                set: { next in
                    guard next != view.enabled else { return }
                    saveOptions(from: view, enabled: next)
                }
            )) {
                VStack(alignment: .leading, spacing: 4) {
                    Text("主动提醒").font(.subheadline.weight(.semibold))
                    Text(toggleSubtitle)
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .toggleStyle(.switch)
            .tint(Theme.brand)
            .disabled(busy || (!view.enabled && !validBot))

            if view.bots.isEmpty {
                if view.enabled {
                    HStack(alignment: .top, spacing: 8) {
                        Image(systemName: "exclamationmark.triangle.fill")
                            .font(.caption)
                            .foregroundStyle(Theme.approval)
                            .padding(.top, 2)
                        Text("当前没有活跃助手，请先创建助手或关闭提醒。")
                            .font(.caption)
                            .foregroundStyle(Theme.foreground)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(10)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.approval.opacity(0.28)))
                } else {
                    Text("创建活跃助手后即可开启主动提醒。")
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            if showMissingBotOutside {
                missingBotBanner(view)
            } else if showMultiBotOutside {
                #if os(macOS)
                botSelectionRow(view, validBot: validBot, hint: "开启后提醒发到该助手主会话。")
                #else
                botSelectionRow(view, validBot: validBot, hint: "开启后发给该助手，推送需开启其回复通知。")
                #endif
            }

            if view.enabled {
                #if os(macOS)
                MacReminderNotificationNotice()
                #endif
            }

            if !view.bots.isEmpty {
                VStack(alignment: .leading, spacing: 0) {
                    Button {
                        withAnimation(.easeInOut(duration: 0.18)) {
                            showMoreSettings.toggle()
                        }
                    } label: {
                        HStack(spacing: 8) {
                            Text("更多设置")
                                .font(.subheadline.weight(.medium))
                                .foregroundStyle(Theme.foreground)
                                .lineLimit(1)
                                .fixedSize(horizontal: true, vertical: false)
                            if focusDirty || mutedDirty {
                                Text("未保存")
                                    .font(.caption2.weight(.medium))
                                    .foregroundStyle(Theme.approval)
                                    .lineLimit(1)
                                    .fixedSize(horizontal: true, vertical: false)
                                    .padding(.horizontal, 6)
                                    .padding(.vertical, 2)
                                    .background(Theme.approvalSoft, in: Capsule())
                            }
                            Spacer(minLength: 8)
                            Image(systemName: showMoreSettings ? "chevron.up" : "chevron.down")
                                .font(.caption.weight(.semibold))
                                .foregroundStyle(Theme.muted)
                        }
                        .frame(maxWidth: .infinity, minHeight: 38, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityValue(showMoreSettings ? "已展开" : "已收起")

                    if showMoreSettings {
                        Divider()
                            .padding(.bottom, 12)
                        moreSettingsContent(view, validBot: validBot, showBotRow: !showBotOutside)
                    }
                }
            }

            if view.enabled {
                Divider()
                pendingReviewSection(view)
            }

            if !error.isEmpty {
                errorRow
            }
        }
    }

    private func botPicker(_ view: KnowledgeRemindersView, validBot: Bool) -> some View {
        Picker("提醒助手", selection: Binding(
            get: { view.botId },
            set: { next in
                guard next != view.botId, view.bots.contains(where: { $0.id == next }) else { return }
                saveOptions(from: view, botId: next)
            }
        )) {
            if !validBot {
                Text(view.botId.isEmpty ? "请选择" : "请重新选择").tag(view.botId)
            }
            ForEach(view.bots) { bot in
                Text(bot.name).tag(bot.id)
            }
        }
        .pickerStyle(.menu)
        .labelsHidden()
        .disabled(busy)
    }

    private func missingBotBanner(_ view: KnowledgeRemindersView) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .center, spacing: 8) {
                HStack(spacing: 6) {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .font(.caption)
                        .foregroundStyle(Theme.approval)
                    Text("提醒助手")
                        .font(.subheadline.weight(.medium))
                        .fixedSize(horizontal: true, vertical: false)
                }
                Spacer(minLength: 8)
                botPicker(view, validBot: false)
            }
            Text(view.botId.isEmpty ? "请先选择接收提醒的助手。" : "原提醒助手不可用，请重新选择。")
                .font(.caption)
                .foregroundStyle(Theme.approval)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Theme.approvalSoft, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.approval.opacity(0.28)))
    }

    private func botSelectionRow(_ view: KnowledgeRemindersView, validBot: Bool, hint: String) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .center, spacing: 12) {
                Text("提醒助手")
                    .font(.subheadline)
                    .fixedSize(horizontal: true, vertical: false)
                Spacer(minLength: 8)
                botPicker(view, validBot: validBot)
            }
            Text(hint)
                .font(.caption)
                .foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    @ViewBuilder
    private func moreSettingsContent(_ view: KnowledgeRemindersView, validBot: Bool, showBotRow: Bool) -> some View {
        let localZone = Self.localTimeZone
        let effectiveZone = view.timeZone.isEmpty ? "Asia/Shanghai" : view.timeZone
        #if os(macOS)
        let ruleCaption = view.supportsPreferences
            ? "仅自动提醒高优先级或命中偏好的重点项，发到所选助手主会话。每次最多 2 项，至少间隔 72 小时，上次未读则间隔 7 天。"
            : "每天最多 1 条，汇总待办、待验收与收藏更新，发到所选助手主会话。"
        let botHint = "提醒消息会发到该助手主会话。"
        #else
        let ruleCaption = view.supportsPreferences
            ? "仅推送高优先级或命中偏好的重点项，且需所选助手开启回复通知。每次最多 2 项，至少间隔 72 小时，上次未读则间隔 7 天。"
            : "每天最多 1 条，汇总待办、待验收与收藏更新。推送需所选助手开启回复通知。"
        let botHint = "推送需该助手已开启回复通知。"
        #endif

        VStack(alignment: .leading, spacing: 14) {
            Text(ruleCaption)
                .font(.caption)
                .foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)

            if showBotRow {
                botSelectionRow(view, validBot: validBot, hint: botHint)
            }

            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .center, spacing: 12) {
                    Text("待办未更新")
                        .font(.subheadline)
                        .fixedSize(horizontal: true, vertical: false)
                    Spacer(minLength: 8)
                    Picker("待办未更新", selection: Binding(
                        get: { Self.dayOptions.contains(view.days) ? view.days : 7 },
                        set: { next in
                            guard next != view.days else { return }
                            saveOptions(from: view, days: next)
                        }
                    )) {
                        ForEach(Self.dayOptions, id: \.self) { days in
                            Text("\(days) 天").tag(days)
                        }
                    }
                    .pickerStyle(.segmented)
                    .labelsHidden()
                    .frame(maxWidth: 180)
                    .disabled(busy || !validBot)
                }
                Text("未到期的待办暂不提醒。")
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }

            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .center, spacing: 12) {
                    Text("每日检查时段")
                        .font(.subheadline)
                        .fixedSize(horizontal: true, vertical: false)
                    Spacer(minLength: 8)
                    Picker("每日检查时段", selection: Binding(
                        get: { min(20, max(8, view.hour)) },
                        set: { next in
                            guard next != view.hour else { return }
                            saveOptions(from: view, hour: next)
                        }
                    )) {
                        ForEach(Self.hourOptions, id: \.self) { hour in
                            Text(Self.hourWindowLabel(hour)).tag(hour)
                        }
                    }
                    .pickerStyle(.menu)
                    .labelsHidden()
                    .fixedSize(horizontal: true, vertical: false)
                    .disabled(busy || !validBot)
                }
                Text(effectiveZone)
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
                if let localZone, effectiveZone != localZone {
                    Button {
                        saveOptions(from: view, timeZone: localZone)
                    } label: {
                        Text("使用本机时区（\(localZone)）")
                            .font(.caption.weight(.medium))
                            .fixedSize(horizontal: false, vertical: true)
                            .padding(.vertical, 4)
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(Theme.brand)
                    .disabled(busy || !validBot)
                }
            }

            if view.discover != nil || view.audit != nil {
                Divider()
                VStack(alignment: .leading, spacing: 12) {
                    if let discover = view.discover {
                        Toggle(isOn: Binding(
                            get: { discover },
                            set: { next in
                                guard next != discover else { return }
                                saveOptions(from: view, discover: next)
                            }
                        )) {
                            VStack(alignment: .leading, spacing: 4) {
                                Text("发现相关资料").font(.subheadline)
                                Text("从近期未读资料中发现和常驻主题或收藏相关的内容。只推送强关联。")
                                    .font(.caption)
                                    .foregroundStyle(Theme.muted)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                        .toggleStyle(.switch)
                        .tint(Theme.brand)
                        .disabled(busy || !validBot)
                    }

                    if let audit = view.audit {
                        Toggle(isOn: Binding(
                            get: { audit },
                            set: { next in
                                guard next != audit else { return }
                                saveOptions(from: view, audit: next)
                            }
                        )) {
                            VStack(alignment: .leading, spacing: 4) {
                                Text("知识复核").font(.subheadline)
                                Text("检查 90 天未更新的收藏和同一本书中的信息差异。仅供回顾。")
                                    .font(.caption)
                                    .foregroundStyle(Theme.muted)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                        .toggleStyle(.switch)
                        .tint(Theme.brand)
                        .disabled(busy || !validBot)
                    }
                }
            }

            if view.supportsPreferences {
                Divider()
                VStack(alignment: .leading, spacing: 10) {
                    Text("偏好与静音")
                        .font(.caption.weight(.medium))
                        .foregroundStyle(Theme.muted)
                    preferencesEditor(view, validBot: validBot)
                }
            }
        }
    }

    @ViewBuilder
    private func pendingReviewSection(_ view: KnowledgeRemindersView) -> some View {
        let totalCount = view.items.count
        let hasMoreItems = totalCount > Self.defaultVisibleItemLimit
        let visibleItems = (showAllItems || !hasMoreItems)
            ? view.items
            : Array(view.items.prefix(Self.defaultVisibleItemLimit))
        let hasLaterItems = visibleItems.contains { !$0.muted && $0.insight?.isAudit != true }
        let hasAuditItems = visibleItems.contains { $0.insight?.isAudit == true }
        let footnote: String? = {
            if view.supportsPreferences && hasLaterItems && hasAuditItems {
                return "「3 天后提醒」可单独预约该条，静音始终生效。「已复核」仅标记已查看，不认定内容正确。"
            }
            if hasAuditItems {
                return "「已复核」仅标记当前版本已查看，不认定内容正确。"
            }
            if view.supportsPreferences && hasLaterItems {
                return "「3 天后提醒」可单独预约该条，静音始终生效。"
            }
            return nil
        }()

        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Text("待回顾")
                    .font(.subheadline.weight(.medium))
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                if totalCount > 0 {
                    Text("\(totalCount)")
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(Theme.muted)
                }
                Spacer(minLength: 8)
                if busy {
                    ProgressView().controlSize(.small)
                }
                Button {
                    reload()
                } label: {
                    Text("刷新")
                        .font(.caption.weight(.medium))
                        .lineLimit(1)
                        .fixedSize(horizontal: true, vertical: false)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 4)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(Theme.brand)
                .disabled(busy)
            }

            if view.items.isEmpty {
                Text("暂时没有需要回顾的内容。")
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
            } else {
                VStack(spacing: 0) {
                    ForEach(Array(visibleItems.enumerated()), id: \.element.id) { index, item in
                        if index > 0 { Divider() }
                        reminderItemRow(item, version: view.version)
                    }
                    if hasMoreItems {
                        Divider()
                        Button {
                            withAnimation(.easeInOut(duration: 0.18)) {
                                showAllItems.toggle()
                            }
                        } label: {
                            HStack(spacing: 6) {
                                Text(showAllItems ? "收起" : "查看全部（\(totalCount)）")
                                    .font(.footnote.weight(.medium))
                                    .lineLimit(1)
                                    .fixedSize(horizontal: true, vertical: false)
                                Image(systemName: showAllItems ? "chevron.up" : "chevron.down")
                                    .font(.caption2.weight(.semibold))
                            }
                            .foregroundStyle(Theme.brand)
                            .frame(maxWidth: .infinity, minHeight: 40)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 12)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Theme.border))

                if let footnote {
                    Text(footnote)
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }

    @ViewBuilder
    private func preferencesEditor(_ view: KnowledgeRemindersView, validBot: Bool) -> some View {
        let focusValidation = Self.validateKeywords(focusDraft, label: "重点关键词")
        let mutedValidation = Self.validateKeywords(mutedDraft, label: "静音关键词")
        let hasUnsaved = focusDirty || mutedDirty
        let validationError = (focusDirty ? focusValidation.error : nil) ?? (mutedDirty ? mutedValidation.error : nil)
        let canSave = !busy && validBot && hasUnsaved && validationError == nil

        VStack(alignment: .leading, spacing: 12) {
            Toggle(isOn: Binding(
                get: { view.useTopics },
                set: { next in
                    guard next != view.useTopics else { return }
                    saveOptions(from: view, useTopics: next)
                }
            )) {
                VStack(alignment: .leading, spacing: 4) {
                    Text("参考知识库常驻主题").font(.subheadline)
                    Text("仅用所选助手可读的非敏感主题，命中重点时允许推送。")
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .toggleStyle(.switch)
            .tint(Theme.brand)
            .disabled(busy || !validBot)

            keywordField(
                title: "重点关键词",
                placeholder: "用逗号或换行分隔，例如发版、合同",
                text: Binding(
                    get: { focusDraft },
                    set: { next in
                        focusDraft = next
                        focusDirty = next != view.focus
                    }
                ),
                validation: focusValidation,
                dirty: focusDirty
            )

            keywordField(
                title: "静音关键词",
                placeholder: "命中标题后仅回顾不推送，静音优先",
                text: Binding(
                    get: { mutedDraft },
                    set: { next in
                        mutedDraft = next
                        mutedDirty = next != view.muted
                    }
                ),
                validation: mutedValidation,
                dirty: mutedDirty
            )

            Text("按标题匹配，每词 2–40 字符。静音优先，低优先级待办不自动升级。")
                .font(.caption)
                .foregroundStyle(Theme.muted)
                .fixedSize(horizontal: false, vertical: true)

            if let validationError {
                Text(validationError)
                    .font(.caption)
                    .foregroundStyle(Theme.danger)
                    .fixedSize(horizontal: false, vertical: true)
            }

            VStack(alignment: .leading, spacing: 8) {
                if hasUnsaved {
                    Text("有未保存修改")
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                }
                OutlineFlow(spacing: 8) {
                    if hasUnsaved {
                        actionButton("撤销修改", disabled: busy) {
                            focusDraft = view.focus
                            mutedDraft = view.muted
                            focusDirty = false
                            mutedDirty = false
                            error = ""
                        }
                    }
                    actionButton("保存关键词", prominent: true, disabled: !canSave) {
                        saveKeywords(from: view)
                    }
                }
            }
        }
    }

    private func keywordField(
        title: String,
        placeholder: String,
        text: Binding<String>,
        validation: KeywordValidation,
        dirty: Bool
    ) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Text(title).font(.subheadline)
                Spacer(minLength: 8)
                Text(validation.error != nil && validation.count == 0 ? "超长" : "\(validation.count) / \(Self.maxKeywordCount)")
                    .font(.caption.monospacedDigit())
                    .foregroundStyle(dirty && validation.error != nil ? Theme.danger : Theme.muted)
            }
            TextField(placeholder, text: text, axis: .vertical)
                .textFieldStyle(.plain)
                .font(.subheadline)
                .lineLimit(2...4)
                .autocorrectionDisabled()
                #if os(iOS)
                .textInputAutocapitalization(.never)
                #endif
                .padding(.horizontal, 10)
                .padding(.vertical, 8)
                .background(Theme.secondary, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 8, style: .continuous)
                        .strokeBorder(dirty && validation.error != nil ? Theme.danger.opacity(0.6) : Theme.border)
                )
                .disabled(busy)
                .accessibilityLabel(title)
        }
    }

    private var errorRow: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(error)
                .font(.caption)
                .foregroundStyle(Theme.danger)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
            Spacer(minLength: 8)
            Button {
                reload()
            } label: {
                Text("刷新")
                    .font(.caption.weight(.medium))
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                    .padding(.horizontal, 6)
                    .padding(.vertical, 4)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .foregroundStyle(Theme.brand)
            .disabled(busy)
        }
    }

    @ViewBuilder
    private func actionButton(
        _ title: String,
        prominent: Bool = false,
        disabled: Bool,
        accessibilityHint: String = "",
        action: @escaping () -> Void
    ) -> some View {
        let button = Button(action: action) {
            Text(title)
                #if os(iOS)
                .font(.footnote.weight(.medium))
                .padding(.vertical, 3)
                .padding(.horizontal, 2)
                #endif
                .lineLimit(1)
                .fixedSize(horizontal: true, vertical: false)
        }
        if prominent {
            button
                .buttonStyle(.borderedProminent)
                .tint(Theme.brand)
                .controlSize(.small)
                .disabled(disabled)
                .accessibilityHint(accessibilityHint)
        } else {
            button
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(disabled)
                .accessibilityHint(accessibilityHint)
        }
    }

    @ViewBuilder
    private func badgeView(_ badge: ItemBadge) -> some View {
        let label = Text(verbatim: badge.text)
            .font(.caption2.weight(.medium))
            .lineLimit(1)
            .fixedSize(horizontal: true, vertical: false)
        switch badge.tone {
        case .connection:
            label
                .foregroundStyle(Theme.nexAgentCache)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.nexAgentCache.opacity(0.12), in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.nexAgentCache.opacity(0.24)))
        case .stale:
            label
                .foregroundStyle(Theme.approval)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.approvalSoft, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.approval.opacity(0.24)))
        case .conflict:
            label
                .foregroundStyle(Theme.danger)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.danger.opacity(0.10), in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.danger.opacity(0.24)))
        case .sent:
            label
                .foregroundStyle(Theme.success)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.successSoft, in: Capsule())
        case .eligible:
            label
                .foregroundStyle(Theme.brandInk)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.brand.opacity(0.10), in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.brand.opacity(0.18)))
        case .muted:
            label
                .foregroundStyle(Theme.muted)
                .padding(.horizontal, 6)
                .padding(.vertical, 2)
                .background(Theme.card, in: Capsule())
                .overlay(Capsule().strokeBorder(Theme.border))
        }
    }

    @ViewBuilder
    private func reminderItemActions(item: KnowledgeReminderItem, version: Int) -> some View {
        if item.insight?.isAudit == true {
            actionButton(
                "已复核",
                disabled: busy,
                accessibilityHint: "仅标记当前版本已查看，不认定内容正确"
            ) {
                performItemAction(version: version, key: item.key, action: .reviewed)
            }
            actionButton("忽略此版本", disabled: busy) {
                performItemAction(version: version, key: item.key, action: .dismiss)
            }
        } else {
            if !item.muted {
                actionButton("3 天后提醒", disabled: busy) {
                    performItemAction(version: version, key: item.key, action: .later)
                }
            }
            actionButton("忽略此版本", disabled: busy) {
                performItemAction(version: version, key: item.key, action: .dismiss)
            }
        }
    }

    private func sourceLabelChip(_ label: String) -> some View {
        Text(verbatim: label)
            .font(.caption2.weight(.medium))
            .foregroundStyle(Theme.muted)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(Theme.secondary, in: Capsule())
            .overlay(Capsule().strokeBorder(Theme.border))
            .fixedSize(horizontal: false, vertical: true)
    }

    private func insightSourceCard(_ source: KnowledgeReminderInsight.Source) -> some View {
        let label = source.label.trimmingCharacters(in: .whitespacesAndNewlines)
        let title = source.title.trimmingCharacters(in: .whitespacesAndNewlines)
        let excerpt = source.excerpt.trimmingCharacters(in: .whitespacesAndNewlines)
        let dateText = Self.formatSourceDate(source.updatedAt)

        return VStack(alignment: .leading, spacing: 4) {
            if !label.isEmpty || dateText != nil {
                ViewThatFits(in: .horizontal) {
                    HStack(alignment: .center, spacing: 6) {
                        if !label.isEmpty {
                            sourceLabelChip(label)
                        }
                        Spacer(minLength: 4)
                        if let dateText {
                            Text(verbatim: dateText)
                                .font(.caption2.monospacedDigit())
                                .foregroundStyle(Theme.muted)
                                .fixedSize()
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    VStack(alignment: .leading, spacing: 4) {
                        if !label.isEmpty {
                            sourceLabelChip(label)
                        }
                        if let dateText {
                            Text(verbatim: dateText)
                                .font(.caption2.monospacedDigit())
                                .foregroundStyle(Theme.muted)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            if !title.isEmpty {
                Text(verbatim: title)
                    .font(.caption.weight(.medium))
                    .foregroundStyle(Theme.foreground)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if !excerpt.isEmpty {
                Text(verbatim: excerpt)
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(Theme.card, in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 8, style: .continuous).strokeBorder(Theme.border))
    }

    @ViewBuilder
    private func insightDetails(_ insight: KnowledgeReminderInsight, itemKey: String) -> some View {
        let advice = insight.advice.trimmingCharacters(in: .whitespacesAndNewlines)
        let isExpanded = expandedEvidenceKeys.contains(itemKey)

        if !advice.isEmpty || !insight.sources.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                if !advice.isEmpty {
                    Text(verbatim: "建议：\(advice)")
                        .font(.caption)
                        .foregroundStyle(Theme.foreground)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 6)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(Theme.card.opacity(0.7), in: RoundedRectangle(cornerRadius: 6, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 6, style: .continuous).strokeBorder(Theme.border))
                }

                if !insight.sources.isEmpty {
                    Button {
                        if isExpanded {
                            expandedEvidenceKeys.remove(itemKey)
                        } else {
                            expandedEvidenceKeys.insert(itemKey)
                        }
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: isExpanded ? "chevron.down" : "chevron.right")
                                .font(.caption2.weight(.semibold))
                            Text(isExpanded ? "收起证据（\(insight.sources.count)）" : "查看证据（\(insight.sources.count)）")
                                .font(.caption.weight(.medium))
                                .lineLimit(1)
                                .fixedSize(horizontal: true, vertical: false)
                        }
                        .foregroundStyle(Theme.brand)
                        .padding(.vertical, 6)
                        .padding(.horizontal, 2)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)

                    if isExpanded {
                        VStack(alignment: .leading, spacing: 6) {
                            ForEach(Array(insight.sources.enumerated()), id: \.offset) { _, source in
                                insightSourceCard(source)
                            }
                        }
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private func reminderItemRow(_ item: KnowledgeReminderItem, version: Int) -> some View {
        let badges = Self.itemBadges(for: item)
        return VStack(alignment: .leading, spacing: 8) {
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: item.title)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(item.muted ? Theme.muted : Theme.foreground)
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
                if !badges.isEmpty {
                    OutlineFlow(spacing: 6) {
                        ForEach(badges, id: \.text) { badge in
                            badgeView(badge)
                        }
                    }
                }
                if !item.reason.isEmpty {
                    Text(verbatim: item.reason)
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            if let insight = item.insight {
                insightDetails(insight, itemKey: item.key)
            }
            OutlineFlow(spacing: 8) {
                reminderItemActions(item: item, version: version)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.vertical, 10)
    }

    private func resetState() {
        requestTask?.cancel()
        requestTask = nil
        generation += 1
        loadState = .loading
        busy = false
        error = ""
        focusDraft = ""
        mutedDraft = ""
        focusDirty = false
        mutedDirty = false
        showMoreSettings = false
        showAllItems = false
        expandedEvidenceKeys = []
    }

    private func applyLoaded(_ next: KnowledgeRemindersView, syncFocus: Bool = false, syncMuted: Bool = false) {
        loadState = .loaded(next)
        if !next.enabled || next.items.count <= Self.defaultVisibleItemLimit {
            showAllItems = false
        }
        expandedEvidenceKeys = expandedEvidenceKeys.intersection(Set(next.items.map(\.key)))
        if syncFocus || !focusDirty {
            focusDraft = next.focus
            focusDirty = false
        } else {
            focusDirty = focusDraft != next.focus
        }
        if syncMuted || !mutedDirty {
            mutedDraft = next.muted
            mutedDirty = false
        } else {
            mutedDirty = mutedDraft != next.muted
        }
    }

    private func fetchInitial(mine: Int) async {
        busy = true
        defer { if generation == mine { busy = false } }
        do {
            let next = try await workspace.knowledgeReminders()
            guard !Task.isCancelled, generation == mine else { return }
            applyLoaded(next, syncFocus: true, syncMuted: true)
        } catch {
            guard !Task.isCancelled, generation == mine else { return }
            let coreError = CoreError.wrap(error)
            if coreError.isCancellation { return }
            if Self.isUnsupported(coreError) || coreError.status == 401 || coreError.status == 403 {
                loadState = .unsupported
                return
            }
            loadState = .failed
            self.error = Self.errorText(coreError, fallback: "暂时无法加载主动提醒")
        }
    }

    private func reload() {
        let workspace = self.workspace
        runRequest(fallbackError: "暂时无法刷新主动提醒") {
            try await workspace.knowledgeReminders()
        }
    }

    private func saveKeywords(from view: KnowledgeRemindersView) {
        guard focusDirty || mutedDirty else { return }
        if focusDirty, Self.validateKeywords(focusDraft, label: "重点关键词").error != nil { return }
        if mutedDirty, Self.validateKeywords(mutedDraft, label: "静音关键词").error != nil { return }
        saveOptions(
            from: view,
            focus: focusDirty ? focusDraft : nil,
            muted: mutedDirty ? mutedDraft : nil,
            syncFocus: focusDirty,
            syncMuted: mutedDirty
        )
    }

    private func saveOptions(
        from view: KnowledgeRemindersView,
        enabled: Bool? = nil,
        botId: String? = nil,
        hour: Int? = nil,
        timeZone: String? = nil,
        days: Int? = nil,
        focus: String? = nil,
        muted: String? = nil,
        useTopics: Bool? = nil,
        discover: Bool? = nil,
        audit: Bool? = nil,
        syncFocus: Bool = false,
        syncMuted: Bool = false
    ) {
        let workspace = self.workspace
        let resolvedDays = days ?? view.days
        let options = KnowledgeReminderOptions(
            version: view.version,
            enabled: enabled ?? view.enabled,
            botId: botId ?? view.botId,
            hour: min(20, max(8, hour ?? view.hour)),
            timeZone: timeZone ?? (view.timeZone.isEmpty ? (Self.localTimeZone ?? "Asia/Shanghai") : view.timeZone),
            days: Self.dayOptions.contains(resolvedDays) ? resolvedDays : 7,
            focus: focus,
            muted: muted,
            useTopics: useTopics,
            discover: discover,
            audit: audit
        )
        runRequest(fallbackError: "暂时无法更新主动提醒", syncFocus: syncFocus, syncMuted: syncMuted) {
            try await workspace.saveKnowledgeReminders(options)
        }
    }

    private func performItemAction(version: Int, key: String, action: KnowledgeReminderAction) {
        let workspace = self.workspace
        runRequest(fallbackError: "暂时无法更新提醒条目") {
            try await workspace.actOnKnowledgeReminder(version: version, key: key, action: action)
        }
    }

    private func runRequest(
        fallbackError: String,
        syncFocus: Bool = false,
        syncMuted: Bool = false,
        work: @escaping @MainActor () async throws -> KnowledgeRemindersView
    ) {
        guard active, workspace.connection == .connected else { return }
        requestTask?.cancel()
        generation += 1
        let mine = generation
        busy = true
        error = ""
        requestTask = Task {
            defer {
                if generation == mine {
                    busy = false
                    requestTask = nil
                }
            }
            do {
                let next = try await work()
                guard !Task.isCancelled, generation == mine else { return }
                applyLoaded(next, syncFocus: syncFocus, syncMuted: syncMuted)
            } catch {
                guard !Task.isCancelled, generation == mine else { return }
                let coreError = CoreError.wrap(error)
                if coreError.isCancellation { return }
                if Self.isUnsupported(coreError) || coreError.status == 401 || coreError.status == 403 {
                    loadState = .unsupported
                    self.error = ""
                    return
                }
                if case .loaded = loadState {
                    if coreError.status == 409 {
                        let latest = try? await workspace.knowledgeReminders()
                        guard !Task.isCancelled, generation == mine else { return }
                        if let latest {
                            applyLoaded(latest)
                            self.error = ""
                            return
                        }
                    }
                    self.error = Self.errorText(coreError, fallback: fallbackError)
                } else {
                    self.error = Self.errorText(coreError, fallback: fallbackError)
                    loadState = .failed
                }
            }
        }
    }
}

#if os(macOS)
private struct MacReminderNotificationNotice: View {
    @State private var status: UNAuthorizationStatus?
    @State private var requesting = false

    var body: some View {
        Group {
            if status == .notDetermined {
                HStack(alignment: .center, spacing: 8) {
                    Text("尚未开启本机通知权限，后台不会收到 Mac 提醒。")
                        .font(.caption)
                        .foregroundStyle(Theme.muted)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer(minLength: 8)
                    Button {
                        guard !requesting else { return }
                        requesting = true
                        Task {
                            _ = await AgentNotifier.requestAuthorization()
                            status = await Self.readStatus()
                            requesting = false
                        }
                    } label: {
                        Text(requesting ? "请求中…" : "允许本机通知")
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(requesting)
                }
            } else if status == .denied {
                Text("本机通知权限已关闭，请前往「系统设置 → 通知 → NexBot」开启。")
                    .font(.caption)
                    .foregroundStyle(Theme.muted)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .task { status = await Self.readStatus() }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            Task { status = await Self.readStatus() }
        }
    }

    private static func readStatus() async -> UNAuthorizationStatus {
        await withCheckedContinuation { continuation in
            UNUserNotificationCenter.current().getNotificationSettings { settings in
                continuation.resume(returning: settings.authorizationStatus)
            }
        }
    }
}
#endif
